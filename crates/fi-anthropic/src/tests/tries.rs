// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What is recorded of each request. The clock of tokio is paused, so waits take no time.

use std::{
    convert::Infallible,
    fmt::Write as _,
    pin::Pin,
    task::{Context, Poll, ready},
    time::Duration,
};

use anthropic::transport::{
    Body, Bytes, TransportError,
    http_body::{self, Frame},
};
use fi_core::{CacheMiss, ErrorName, Failure, Quota, Tokens, Try};
use tokio::time::Sleep;

use super::*;

/// A marker that stands for the text of a request, which an error of the API may quote.
const MARKER: &str = "MARKER_of_the_request";

/// Events of a stream.
pub(super) type Sent = Vec<(&'static str, Value)>;

/// The start of a response that used these, then says one word.
fn started(usage: &Value, miss: &Value) -> Sent {
    vec![
        (
            "message_start",
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "model": "the-answering",
                "content": [], "stop_reason": null, "stop_sequence": null,
                "diagnostics": {"cache_miss_reason": miss},
                "usage": usage,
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
                "delta": {"type": "text_delta", "text": "done"}}),
        ),
    ]
}

/// A whole response that ends with `stop`.
fn whole(stop: &str) -> Sent {
    let usage = json!({
        "input_tokens": 11_i32, "output_tokens": 1_i32,
        "cache_read_input_tokens": 13_i32, "cache_creation_input_tokens": 15_i32,
        "cache_creation": {"ephemeral_5m_input_tokens": 7_i32, "ephemeral_1h_input_tokens": 8_i32},
    });
    let miss = json!({"type": "system_changed", "cache_missed_input_tokens": 99_i32});
    let mut events = started(&usage, &miss);
    events.extend([
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0_i32}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta",
                "delta": {"stop_reason": stop, "stop_sequence": null},
                "usage": {"output_tokens": 42_i32,
                    "output_tokens_details": {"thinking_tokens": 5_i32}}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]);
    events
}

/// The tokens `whole` uses.
const USED: Tokens = Tokens {
    input: 11,
    output: 42,
    thinking: Some(5),
    cache_read: 13,
    cache_write_5m: 7,
    cache_write_1h: 8,
};

/// The events as a stream sends them.
pub(super) fn text_of(events: &[(&'static str, Value)]) -> String {
    let mut text = String::new();
    for &(name, ref data) in events {
        write!(text, "event: {name}\ndata: {data}\n\n").unwrap();
    }
    text
}

pub(super) fn answer(mock: &MockHttpClient, body: impl Into<Body>) {
    let response = hyper::Response::builder()
        .header("content-type", "text/event-stream")
        .header("request-id", "req_1")
        .body(body.into())
        .unwrap();
    mock.push_response(response);
}

fn error(mock: &MockHttpClient, status: u16, kind: &str) {
    mock.push_json(
        status,
        json!({"type": "error", "error": {"type": kind, "message": MARKER}}),
    );
}

/// A body that sends one part, and the other after a silence.
struct Pauses {
    first: Option<Bytes>,
    silence: Pin<Box<Sleep>>,
    rest: Option<Bytes>,
}

fn pauses(first: String, silence: Duration, rest: String) -> Body {
    Body::new(Pauses {
        first: Some(first.into()),
        silence: Box::pin(tokio::time::sleep(silence)),
        rest: Some(rest.into()),
    })
}

impl http_body::Body for Pauses {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if let Some(first) = self.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(first))));
        }
        ready!(self.silence.as_mut().poll(context));
        Poll::Ready(self.rest.take().map(|rest| Ok(Frame::data(rest))))
    }
}

/// A provider whose timeouts take their time, unlike those of `mock.client()`.
fn patient(mock: &MockHttpClient) -> Anthropic {
    let client = anthropic::Client::builder()
        .api_key("test")
        .http_client(mock.clone())
        .build()
        .unwrap();
    Anthropic::new(client, DEFAULT_MODEL)
}

/// One turn of `provider` on a conversation that asked for two efforts, given up after
/// `patience`. Returns its tries.
pub(super) async fn ask(provider: &Anthropic, patience: Duration) -> Vec<Try> {
    let preamble = Preamble {
        session: SESSION,
        system: "",
        tools: &[],
    };
    let entries = [
        Entry::Effort(Effort::Low),
        Entry::User(vec![Content::Text("go".to_owned())]),
        Entry::Effort(Effort::Max),
        Entry::User(vec![Content::Text("go on".to_owned())]),
    ];
    let (events, _shown) = mpsc::unbounded_channel::<Event>();
    let tries = Tries::default();
    let request = Request {
        preamble,
        entries: &entries,
        tries: &tries,
    };
    drop(tokio::time::timeout(patience, provider.turn(request, &events)).await);
    tries.into_vec()
}

async fn tried(mock: &MockHttpClient) -> Vec<Try> {
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    ask(&provider, Duration::from_hours(1)).await
}

fn named(name: &str) -> Failure {
    Failure::Named(ErrorName::parse(name).unwrap())
}

/// How each try ended.
fn ends(tries: &[Try]) -> Vec<Result<Stop, Failure>> {
    tries.iter().map(|made| made.ended.clone()).collect()
}

#[tokio::test(start_paused = true)]
async fn an_answer_is_recorded_with_all_it_says() {
    let mock = MockHttpClient::new();
    answer(&mock, text_of(&whole("end_turn")));
    let tries = tried(&mock).await;
    let [ref made] = tries[..] else {
        panic!("{tries:?}")
    };
    assert_eq!(made.provider, ProviderId::new(ID));
    assert!(!made.subscription);
    assert_eq!(made.model, DEFAULT_MODEL);
    assert_eq!(made.effort, Some(Effort::Max));
    assert!(made.first_token.is_some());
    assert_eq!(made.ended, Ok(Stop::Done));
    assert_eq!(made.answered_by.as_deref(), Some("the-answering"));
    assert_eq!(made.request_id.as_deref(), Some("req_1"));
    assert_eq!(made.tokens, Some(USED));
    assert_eq!(
        made.cache_miss,
        Some(CacheMiss {
            reason: "system_changed".to_owned(),
            tokens: Some(99),
        })
    );
}

#[tokio::test(start_paused = true)]
async fn the_quota_comes_from_the_headers() {
    let used = |five_hours, seven_days| {
        Some(Quota {
            five_hours,
            seven_days,
        })
    };
    for (five_hours, seven_days, expected) in [
        (Some("0.02"), Some("0.91"), used(20, 910)),
        (Some("0"), Some("1.0"), used(0, 1000)),
        (Some("0.12345"), Some("1.5"), used(123, 1500)),
        (Some("0.02"), None, None),
        (Some("0.02"), Some("much"), None),
        (Some("0.02"), Some("0.x"), None),
        (None, None, None),
    ] {
        let mock = MockHttpClient::new();
        let mut response = hyper::Response::builder().header("content-type", "text/event-stream");
        for (window, share) in [("5h", five_hours), ("7d", seven_days)] {
            if let Some(share) = share {
                let name = format!("anthropic-ratelimit-unified-{window}-utilization");
                response = response.header(name, share);
            }
        }
        let body: Body = text_of(&whole("end_turn")).into();
        mock.push_response(response.body(body).unwrap());
        let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
        let tries = ask(&provider, Duration::from_hours(1)).await;
        assert_eq!(tries[0].quota, expected, "{five_hours:?} {seven_days:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_login_is_the_same_provider_with_a_subscription() {
    let mock = MockHttpClient::new();
    answer(&mock, text_of(&whole("tool_use")));
    let provider = Anthropic {
        credential: Credential::Login,
        ..Anthropic::new(mock.client(), DEFAULT_MODEL)
    };
    let tries = ask(&provider, Duration::from_hours(1)).await;
    assert_eq!(tries[0].provider, ProviderId::new(ID));
    assert!(tries[0].subscription);
    assert_eq!(ends(&tries), [Ok(Stop::Tools)]);
}

#[tokio::test(start_paused = true)]
async fn without_the_two_kinds_of_cache_the_written_one_is_the_one_asked_for() {
    for (lifetime, short, long) in [
        (CacheLifetime::FiveMinutes, 15, 0),
        (CacheLifetime::OneHour, 0, 15),
    ] {
        let mock = MockHttpClient::new();
        let usage = json!({"input_tokens": 1_i32, "output_tokens": 2_i32,
            "cache_creation_input_tokens": 15_i32});
        let mut events = started(&usage, &Value::Null);
        events.extend(whole("end_turn").split_off(3));
        answer(&mock, text_of(&events));
        let provider = Anthropic::new(mock.client(), DEFAULT_MODEL).with_cache(lifetime);
        let tries = ask(&provider, Duration::from_hours(1)).await;
        let tokens = tries[0].tokens.unwrap();
        assert_eq!(
            (tokens.cache_write_5m, tokens.cache_write_1h),
            (short, long)
        );
        assert_eq!(tries[0].cache_miss, None);
    }
}

/// Refreshes the cache of a conversation, and returns whether that worked and its tries.
async fn refresh(provider: &Anthropic, entries: &[Entry]) -> (bool, Vec<Try>) {
    let tools = echo();
    let tries = Tries::default();
    let request = Request {
        preamble: Preamble {
            session: SESSION,
            system: "Be brief.",
            tools: tools.specs(),
        },
        entries,
        tries: &tries,
    };
    let refreshed = provider.refresh(request).await.is_ok();
    (refreshed, tries.into_vec())
}

#[tokio::test(start_paused = true)]
async fn a_refresh_sends_the_same_prompt_and_asks_for_no_response() {
    let mock = MockHttpClient::new();
    let mut provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    provider.credential = Credential::Login;
    let provider = provider.with_cache(CacheLifetime::FiveMinutes);
    answer(&mock, text_of(&whole("end_turn")));
    let mut journal = session();
    converse(&provider, "Be brief.", &echo(), &mut journal, "go").await;
    let mut entries = journal.context().unwrap();
    entries.pop();

    let mut empty = serde_json::to_value(reply("msg_2", &json!([]), "max_tokens")).unwrap();
    empty["usage"] = json!({"input_tokens": 4_i32, "output_tokens": 0_i32,
        "cache_read_input_tokens": 28_i32, "cache_creation_input_tokens": 0_i32});
    let response = hyper::Response::builder()
        .header("content-type", "application/json")
        .header("request-id", "req_2")
        .header("anthropic-ratelimit-unified-5h-utilization", "0.02")
        .header("anthropic-ratelimit-unified-7d-utilization", "0.91")
        .body(Body::from(empty.to_string()))
        .unwrap();
    mock.push_response(response);
    let (refreshed, tries) = refresh(&provider, &entries).await;

    let [ref turn, ref again] = mock.requests()[..] else {
        panic!("not two requests");
    };
    let mut expected = turn.json();
    expected["max_tokens"] = 0_i32.into();
    expected.as_object_mut().unwrap().remove("stream");
    assert_eq!(again.json(), expected);
    for name in ["anthropic-beta", "x-claude-code-session-id"] {
        assert!(turn.header(name).is_some(), "{name}");
        assert_eq!(turn.header(name), again.header(name), "{name}");
    }
    assert!(refreshed);
    assert_eq!(ends(&tries), [Ok(Stop::Length)]);
    assert_eq!(tries[0].request_id.as_deref(), Some("req_2"));
    let tokens = tries[0].tokens.unwrap();
    assert_eq!((tokens.input, tokens.output, tokens.cache_read), (4, 0, 28));
    let quota = Quota {
        five_hours: 20,
        seven_days: 910,
    };
    assert_eq!(tries[0].quota, Some(quota));
}

#[tokio::test(start_paused = true)]
async fn the_speed_is_the_one_the_api_says() {
    for (said, fast) in [
        (Some("fast"), true),
        (Some("standard"), false),
        (None, false),
    ] {
        let mock = MockHttpClient::new();
        let mut events = whole("end_turn");
        if let Some(said) = said {
            events[0].1["message"]["usage"]["speed"] = said.into();
        }
        answer(&mock, text_of(&events));
        let mut provider = Anthropic::new(mock.client(), "claude-opus-5-5");
        provider.set_fast(true);
        let tries = ask(&provider, Duration::from_hours(1)).await;
        assert_eq!(
            tries.iter().map(|made| made.fast).collect::<Vec<_>>(),
            [fast]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_refresh_in_fast_mode_keeps_that_cache_or_none() {
    let mock = MockHttpClient::new();
    error(&mock, 429, "rate_limit_error");
    let mut provider = Anthropic::new(mock.client(), "claude-opus-5-5");
    provider.set_fast(true);
    let entries = [Entry::User(vec![Content::Text("go".to_owned())])];
    let (refreshed, tries) = refresh(&provider, &entries).await;
    assert!(!refreshed);
    assert!(tries[0].fast);
    // At standard speed it would write another cache.
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(mock.last_request().json()["speed"], "fast");
}

#[tokio::test(start_paused = true)]
async fn a_refresh_that_fails_is_not_tried_again() {
    let mock = MockHttpClient::new();
    error(&mock, 529, "overloaded_error");
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    let entries = [Entry::User(vec![Content::Text("go".to_owned())])];
    let (refreshed, tries) = refresh(&provider, &entries).await;
    assert!(!refreshed);
    assert_eq!(ends(&tries), [Err(named("overloaded_error"))]);
    assert_eq!(mock.requests().len(), 1);
    assert!(!format!("{tries:?}").contains(MARKER));
}

#[tokio::test(start_paused = true)]
async fn each_failed_request_says_why_and_never_with_its_text() {
    let mock = MockHttpClient::new();
    error(&mock, 529, "overloaded_error");
    mock.push_json(500_u16, format!("<html>{MARKER}"));
    mock.push_error(TransportError::connect(std::io::Error::other(MARKER)));
    mock.push_error(TransportError::timeout(std::io::Error::other(MARKER)));
    answer(&mock, text_of(&whole("end_turn")));
    let tries = tried(&mock).await;
    assert_eq!(
        ends(&tries),
        [
            Err(named("overloaded_error")),
            Err(Failure::Status(500)),
            Err(Failure::Connection),
            Err(Failure::Timeout),
            Ok(Stop::Done),
        ]
    );
    assert!(tries[..4].iter().all(|made| made.tokens.is_none()));
    assert!(!format!("{tries:?}").contains(MARKER));
}

#[tokio::test(start_paused = true)]
async fn a_refused_request_is_not_sent_again() {
    for (kind, ended) in [
        ("invalid_request_error", named("invalid_request_error")),
        ("Not a word", Failure::Status(400)),
    ] {
        let mock = MockHttpClient::new();
        error(&mock, 400, kind);
        let tries = tried(&mock).await;
        assert_eq!(ends(&tries), [Err(ended)]);
        assert!(!format!("{tries:?}").contains(MARKER));
    }
}

#[tokio::test(start_paused = true)]
async fn the_code_of_an_error_says_more_than_its_type() {
    for (code, ended) in [
        (
            "enforced_spend_limit_reached",
            "enforced_spend_limit_reached",
        ),
        ("a_new_code", "a_new_code"),
        ("Not a word", "invalid_request_error"),
    ] {
        let body = json!({"type": "error", "error": {
            "type": "invalid_request_error",
            "message": MARKER,
            "details": {"error_code": code},
        }});
        let refused = MockHttpClient::new();
        refused.push_json(400_u16, body.clone());
        let in_stream = MockHttpClient::new();
        in_stream.push_events([("error", body)]);
        for mock in [refused, in_stream] {
            let tries = tried(&mock).await;
            assert_eq!(ends(&tries), [Err(named(ended))]);
            assert!(!format!("{tries:?}").contains(MARKER));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_breaks_off_keeps_the_tokens_it_announced() {
    let usage = json!({"input_tokens": 11_i32, "output_tokens": 1_i32});
    let begun = started(&usage, &Value::Null);
    let mock = MockHttpClient::new();
    let mut in_error = begun.clone();
    in_error.push((
        "error",
        json!({"type": "error", "error": {"type": "overloaded_error", "message": MARKER}}),
    ));
    answer(&mock, text_of(&in_error));
    mock.push_events_then_error(
        begun.clone(),
        TransportError::io(std::io::Error::other(MARKER)),
    );
    mock.push_events_then_error(
        begun,
        TransportError::timeout(std::io::Error::other(MARKER)),
    );
    answer(&mock, text_of(&whole("end_turn")));
    let tries = tried(&mock).await;
    assert_eq!(
        ends(&tries),
        [
            Err(named("overloaded_error")),
            Err(Failure::Broken),
            Err(Failure::Timeout),
            Ok(Stop::Done),
        ]
    );
    for made in &tries[..3] {
        let tokens = made.tokens.unwrap();
        assert_eq!((tokens.input, tokens.output), (11, 1));
        assert!(made.first_token.is_some());
    }
    assert!(!format!("{tries:?}").contains(MARKER));
}

#[tokio::test(start_paused = true)]
async fn a_response_that_ends_for_no_known_reason_is_broken() {
    let mock = MockHttpClient::new();
    answer(&mock, text_of(&whole("a_new_reason")));
    let tries = tried(&mock).await;
    assert_eq!(ends(&tries), [Err(Failure::Broken)]);
    assert_eq!(tries[0].tokens, Some(USED));
}

#[tokio::test(start_paused = true)]
async fn a_request_given_up_is_cancelled_with_what_it_had() {
    let mock = MockHttpClient::new();
    mock.push_stall();
    let before = ask(&patient(&mock), Duration::from_secs(1)).await;
    assert_eq!(ends(&before), [Err(Failure::Cancelled)]);
    assert_eq!((before[0].tokens, before[0].first_token), (None, None));

    let usage = json!({"input_tokens": 11_i32, "output_tokens": 1_i32});
    let begun = text_of(&started(&usage, &Value::Null));
    answer(&mock, pauses(begun, Duration::MAX, String::new()));
    let after = ask(&patient(&mock), Duration::from_secs(1)).await;
    assert_eq!(ends(&after), [Err(Failure::Cancelled)]);
    assert_eq!(after[0].tokens.unwrap().input, 11);
    assert!(after[0].first_token.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_stream_silent_for_too_long_is_asked_again() {
    let usage = json!({"input_tokens": 11_i32, "output_tokens": 1_i32});
    let begun = || text_of(&started(&usage, &Value::Null));
    let rest = || text_of(&whole("end_turn").split_off(3));
    for (silence, ended) in [
        (89, vec![Ok(Stop::Done)]),
        (91, vec![Err(Failure::Timeout), Ok(Stop::Done)]),
    ] {
        let mock = MockHttpClient::new();
        answer(&mock, pauses(begun(), Duration::from_secs(silence), rest()));
        answer(&mock, text_of(&whole("end_turn")));
        let tries = ask(&patient(&mock), Duration::from_hours(1)).await;
        assert_eq!(ends(&tries), ended, "{silence} s");
    }
}
