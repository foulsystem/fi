// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A failed request is sent again. The clock of tokio is paused, so waits take no time.

use std::time::Duration;

use anthropic::transport::TransportError;
use tokio::{sync::mpsc::UnboundedReceiver, time::Instant};

use super::*;

/// The events of a response that starts and then says `text`, without its end.
fn started(text: &str) -> [(&'static str, Value); 3] {
    [
        (
            "message_start",
            json!({"type": "message_start", "message": {
                "id": "msg_broken",
                "type": "message",
                "role": "assistant",
                "model": DEFAULT_MODEL,
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {"input_tokens": 1_i32, "output_tokens": 1_i32},
            }}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0_i32,
                "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0_i32,
                "delta": {"type": "text_delta", "text": text}}),
        ),
    ]
}

/// A 429 that asks to wait `seconds`.
fn asks_to_wait(mock: &MockHttpClient, seconds: &str) {
    let response = hyper::Response::builder()
        .status(429_u16)
        .header("content-type", "application/json")
        .header("retry-after", seconds)
        .body(
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#
                .to_owned(),
        )
        .unwrap();
    mock.push_response(response);
}

/// The body of a rate limit with this code.
fn limit(code: &str) -> Value {
    json!({"type": "error", "error": {
        "type": "rate_limit_error",
        "message": "access returns on the first",
        "details": {"error_code": code},
    }})
}

/// One turn of the mock. Returns it with where it puts its events.
async fn turn(mock: &MockHttpClient) -> (Result<Turn, AnthropicError>, UnboundedReceiver<Event>) {
    turn_of(&Anthropic::new(mock.client(), DEFAULT_MODEL)).await
}

async fn turn_of(provider: &Anthropic) -> (Result<Turn, AnthropicError>, UnboundedReceiver<Event>) {
    let preamble = Preamble {
        session: SESSION,
        system: "",
        tools: &[],
    };
    let entries = [Entry::User(vec![Content::Text("go".to_owned())])];
    let (events, shown) = mpsc::unbounded_channel::<Event>();
    let request = Request {
        preamble,
        entries: &entries,
        tries: &Tries::default(),
    };
    (provider.turn(request, &events).await, shown)
}

/// The texts shown and the waits announced, in order.
fn told(mut shown: UnboundedReceiver<Event>) -> (Vec<String>, Vec<Duration>) {
    let (mut texts, mut waits): (Vec<String>, Vec<Duration>) = (Vec::new(), Vec::new());
    while let Ok(event) = shown.try_recv() {
        match event {
            Event::Text(text) => texts.push(text),
            Event::Retry { wait, .. } => waits.push(wait),
            Event::Call(_)
            | Event::Sent(_)
            | Event::Report(_)
            | Event::Thinking(_)
            | Event::Ran(_)
            | Event::Usage(_)
            | Event::CacheMiss { .. }
            | Event::Slowed { .. }
            | Event::Fallback { .. }
            | Event::Refused { .. }
            | Event::Compacted { .. } => {}
        }
    }
    (texts, waits)
}

/// Checks that each of the `waits` is as many seconds as expected, or up to half as long again.
fn assert_waits(waits: &[Duration], expected: &[u64]) {
    assert_eq!(waits.len(), expected.len(), "{waits:?}");
    for (wait, seconds) in waits.iter().zip(expected) {
        let least = Duration::from_secs(*seconds);
        assert!((least..=least * 3 / 2).contains(wait), "{waits:?}");
    }
}

fn done(turn: &Turn) {
    assert_eq!(
        serde_json::to_value(&turn.parts).unwrap(),
        json!([{"text": "done"}])
    );
}

fn chain(error: &AnthropicError) -> String {
    let chain: Vec<String> = iter::successors(Some::<&dyn Error>(error), |error| (*error).source())
        .map(ToString::to_string)
        .collect();
    chain.join(": ")
}

fn assert_same_requests(mock: &MockHttpClient) {
    for pair in mock.requests().windows(2) {
        assert_eq!(pair[0].body, pair[1].body);
        assert_eq!(pair[0].headers, pair[1].headers);
    }
}

#[tokio::test(start_paused = true)]
async fn a_rate_limit_is_waited_out() {
    let mock = MockHttpClient::new();
    mock.push_api_error(429, ErrorType::RateLimit, "slow down");
    mock.push_message_stream(text("msg_1"));
    let before = Instant::now();
    let (turn, mut shown) = turn(&mock).await;

    done(&turn.unwrap());
    assert_eq!(before.elapsed().as_secs(), 1);
    let Some(Event::Retry { reason, wait }) = shown.try_recv().ok() else {
        panic!("no retry first");
    };
    assert_eq!(wait.as_secs(), 1);
    assert!(reason.contains("slow down"), "{reason}");
    assert_eq!(mock.requests().len(), 2);
    assert_same_requests(&mock);
}

#[tokio::test(start_paused = true)]
async fn a_broken_response_is_asked_again_and_left_out() {
    let overloaded = (
        "error",
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}}),
    );
    let mock = MockHttpClient::new();
    // The connection is lost, the API sends an error, and the response ends too early.
    mock.push_events_then_error(
        started("Hal"),
        TransportError::io(std::io::Error::other("lost")),
    );
    mock.push_events(started("Ha").into_iter().chain([overloaded]));
    mock.push_events(started("H"));
    mock.push_message_stream(text("msg_1"));
    let (turn, shown) = turn(&mock).await;

    done(&turn.unwrap());
    let (texts, waits) = told(shown);
    assert_eq!(texts, ["Hal", "Ha", "H", "done"]);
    assert_waits(&waits, &[1, 2, 4]);
    assert_eq!(mock.requests().len(), 4);
    assert_same_requests(&mock);
}

#[tokio::test(start_paused = true)]
async fn the_wait_the_api_asks_for_is_kept() {
    let mock = MockHttpClient::new();
    asks_to_wait(&mock, "5");
    asks_to_wait(&mock, "60");
    mock.push_message_stream(text("msg_1"));
    let before = Instant::now();
    let (turn, shown) = turn(&mock).await;

    done(&turn.unwrap());
    let waits = told(shown).1;
    assert_waits(&waits, &[5, 60]);
    assert!(before.elapsed() >= waits.iter().sum());
}

#[tokio::test(start_paused = true)]
async fn two_refused_at_once_come_back_at_different_times() {
    let refused = async || {
        let mock = MockHttpClient::new();
        mock.push_api_error(429, ErrorType::RateLimit, "slow down");
        mock.push_message_stream(text("msg_1"));
        told(turn(&mock).await.1).1
    };
    let (one, other) = tokio::join!(refused(), refused());
    assert_waits(&one, &[1]);
    assert_waits(&other, &[1]);
    assert_ne!(one, other);
}

#[tokio::test(start_paused = true)]
async fn a_wait_of_hours_is_said_and_not_sat_through() {
    for (seconds, said) in [("10800", "3 h"), ("11520", "3 h 12 min"), ("61", "2 min")] {
        let mock = MockHttpClient::new();
        asks_to_wait(&mock, seconds);
        let before = Instant::now();
        let (turn, shown) = turn(&mock).await;

        let error = turn.unwrap_err();
        assert_eq!(before.elapsed().as_secs(), 0);
        assert_waits(&told(shown).1, &[]);
        assert_eq!(mock.requests().len(), 1);
        let chain = chain(&error);
        assert!(
            chain.starts_with(&format!("the API asks to wait {said} before another try: ")),
            "{chain}"
        );
        assert!(chain.contains("slow down"), "{chain}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_ninth_failure_is_the_last() {
    let mock = MockHttpClient::new();
    for number in 1..=9_u8 {
        mock.push_api_error(529, ErrorType::Overloaded, &format!("busy {number}"));
    }
    let before = Instant::now();
    let (turn, shown) = turn(&mock).await;

    let error = turn.unwrap_err();
    let waits = told(shown).1;
    assert_waits(&waits, &[1, 2, 4, 8, 16, 30, 30, 30]);
    assert!(before.elapsed() >= waits.iter().sum());
    assert_eq!(mock.requests().len(), 9);
    assert_same_requests(&mock);
    assert!(matches!(error, AnthropicError::Request(_)));
    assert!(chain(&error).contains("busy 9"), "{error:?}");
}

#[tokio::test(start_paused = true)]
async fn a_wrong_request_is_not_sent_again() {
    let mock = MockHttpClient::new();
    mock.push_api_error(400, ErrorType::InvalidRequest, "no");
    let (turn, shown) = turn(&mock).await;

    assert!(matches!(turn.unwrap_err(), AnthropicError::Request(_)));
    assert_waits(&told(shown).1, &[]);
    assert_eq!(mock.requests().len(), 1);
}

/// The speeds the requests asked for.
fn speeds(mock: &MockHttpClient) -> Vec<Value> {
    let bodies = bodies(mock).into_iter();
    bodies.map(|mut body| body["speed"].take()).collect()
}

#[tokio::test(start_paused = true)]
async fn a_refusal_of_fast_mode_is_told_and_the_rest_is_at_standard_speed() {
    for status in [400, 402, 403, 429, 529] {
        let mock = MockHttpClient::new();
        mock.push_api_error(status, ErrorType::InvalidRequest, "not enabled");
        // Without fast mode it is an error as any other.
        mock.push_api_error(529, ErrorType::Overloaded, "busy");
        mock.push_message_stream(text("msg_1"));
        mock.push_message_stream(text("msg_2"));
        let mut provider = Anthropic::new(mock.client(), "claude-opus-5-5");
        provider.set_fast(true);
        let before = Instant::now();
        let (turn, mut shown) = turn_of(&provider).await;
        turn.unwrap();
        // Only the second error is waited for.
        assert_eq!(before.elapsed().as_secs(), 1, "{status}");
        let slowed = iter::from_fn(|| shown.try_recv().ok()).find_map(|event| {
            if let Event::Slowed { reason } = event {
                Some(reason)
            } else {
                None
            }
        });
        let slowed = slowed.unwrap();
        assert!(slowed.contains("not enabled"), "{slowed}");
        assert!(!provider.fast());
        turn_of(&provider).await.0.unwrap();
        let standard = Value::Null;
        let expected = [json!("fast"), standard.clone(), standard.clone(), standard];
        assert_eq!(speeds(&mock), expected, "{status}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_failure_that_is_not_of_fast_mode_keeps_it() {
    let mock = MockHttpClient::new();
    mock.push_api_error(500, ErrorType::Api, "broken");
    mock.push_message_stream(text("msg_1"));
    let mut provider = Anthropic::new(mock.client(), "claude-opus-5-5");
    provider.set_fast(true);
    let (turn, shown) = turn_of(&provider).await;
    turn.unwrap();
    assert_waits(&told(shown).1, &[1]);
    assert_eq!(speeds(&mock), ["fast", "fast"]);
}

#[tokio::test(start_paused = true)]
async fn a_spend_limit_is_said_at_once() {
    for code in [
        "enforced_spend_limit_reached",
        "contract_spend_limit_reached",
    ] {
        let refused = MockHttpClient::new();
        refused.push_json(429_u16, limit(code));
        let in_stream = MockHttpClient::new();
        in_stream.push_events(started("Ha").into_iter().chain([("error", limit(code))]));
        for mock in [refused, in_stream] {
            let (turn, shown) = turn(&mock).await;

            let chain = chain(&turn.unwrap_err());
            assert!(chain.contains("access returns on the first"), "{chain}");
            assert_waits(&told(shown).1, &[]);
            assert_eq!(mock.requests().len(), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_ramp_limit_is_waited_out() {
    let mock = MockHttpClient::new();
    let response = hyper::Response::builder()
        .status(429_u16)
        .header("content-type", "application/json")
        .header("retry-after", "5")
        .body(limit("ramp_limit_exceeded").to_string())
        .unwrap();
    mock.push_response(response);
    mock.push_message_stream(text("msg_1"));
    let (turn, shown) = turn(&mock).await;

    done(&turn.unwrap());
    assert_waits(&told(shown).1, &[5]);
}

#[tokio::test(start_paused = true)]
async fn a_cancel_ends_a_wait_at_once() {
    let mock = MockHttpClient::new();
    asks_to_wait(&mock, "30");
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    let tools = echo();
    let preamble = Preamble {
        session: SESSION,
        system: "",
        tools: tools.specs(),
    };
    let mut journal = session();
    journal
        .append(&Entry::User(vec![Content::Text("go".to_owned())]))
        .unwrap();
    let (events, mut shown) = mpsc::unbounded_channel::<Event>();
    let (cancel, cancelled) = watch::channel(false);
    let mut limits = Limits {
        turns: 9,
        context: u64::MAX,
    };
    let before = Instant::now();
    let shared = UserSide {
        events: &events,
        cancel: &cancelled,
        waiting: || false,
    };
    let run = fi_core::run(
        &provider,
        &tools,
        &mut journal,
        preamble,
        &mut limits,
        &shared,
    );
    let user = async {
        assert!(matches!(shown.recv().await, Some(Event::Retry { .. })));
        cancel.send(true).unwrap();
    };
    let (outcome, ()) = tokio::join!(run, user);

    assert_eq!(outcome.unwrap(), Outcome::Cancelled);
    assert_eq!(before.elapsed().as_secs(), 0);
    assert_eq!(mock.requests().len(), 1);
}
