// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Another model that goes on after a refusal. The responses are those of
//! <https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback/server-side-fallback/responses>.

use std::time::Duration;

use fi_core::{Tokens, Try};

use super::{
    tries::{Sent, answer, ask, text_of},
    *,
};

const OTHER: &str = "claude-opus-5-5";
const THIRD: &str = "claude-opus-4-8";

/// The block where `from` declined and `to` takes over.
fn handover(from: &str, to: &str, category: &Value) -> Value {
    json!({"type": "fallback", "from": {"model": from}, "to": {"model": to},
        "trigger": {"type": "refusal", "category": category}})
}

/// What an attempt of `model` used: a different number of each kind of token, from `base`.
fn attempt(kind: &str, model: &str, base: i32, output: i32) -> Value {
    json!({"type": kind, "model": model, "input_tokens": base, "output_tokens": output,
        "cache_read_input_tokens": base + 1, "cache_creation_input_tokens": 2 * base + 5,
        "cache_creation": {
            "ephemeral_5m_input_tokens": base + 2, "ephemeral_1h_input_tokens": base + 3}})
}

/// The tokens of the attempt with the same numbers.
fn used(base: u64, output: u64) -> Tokens {
    Tokens {
        input: base,
        output,
        thinking: None,
        cache_read: base + 1,
        cache_write_5m: base + 2,
        cache_write_1h: base + 3,
    }
}

/// A stream opened by `model`, with these whole blocks. Its usage is that of the first attempt at
/// the start and of the last at the end, as the API sends it.
fn stream(model: &str, blocks: &[Value], stop: &Value, attempts: &[Value]) -> String {
    let (first, last) = (&attempts[0], attempts.last().unwrap());
    let mut events: Sent = vec![(
        "message_start",
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": model,
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {
                "input_tokens": first["input_tokens"], "output_tokens": 0_i32,
                "cache_read_input_tokens": first["cache_read_input_tokens"],
                "cache_creation_input_tokens": first["cache_creation_input_tokens"],
                "cache_creation": first["cache_creation"], "speed": first["speed"]},
        }}),
    )];
    for (index, block) in blocks.iter().enumerate() {
        let mut start = block.clone();
        let deltas = match block["type"].as_str().unwrap() {
            "text" => {
                start["text"] = "".into();
                vec![json!({"type": "text_delta", "text": block["text"]})]
            }
            "thinking" => {
                start["thinking"] = "".into();
                start["signature"] = "".into();
                vec![
                    json!({"type": "thinking_delta", "thinking": block["thinking"]}),
                    json!({"type": "signature_delta", "signature": block["signature"]}),
                ]
            }
            "tool_use" => {
                start["input"] = json!({});
                let input = block["input"].to_string();
                vec![json!({"type": "input_json_delta", "partial_json": input})]
            }
            _ => Vec::new(),
        };
        events.push((
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": start}),
        ));
        for delta in deltas {
            events.push((
                "content_block_delta",
                json!({"type": "content_block_delta", "index": index, "delta": delta}),
            ));
        }
        events.push((
            "content_block_stop",
            json!({"type": "content_block_stop", "index": index}),
        ));
    }
    events.push((
        "message_delta",
        json!({"type": "message_delta", "delta": stop, "usage": {
            "input_tokens": last["input_tokens"], "output_tokens": last["output_tokens"],
            "cache_read_input_tokens": last["cache_read_input_tokens"],
            "cache_creation_input_tokens": last["cache_creation_input_tokens"],
            "iterations": attempts}}),
    ));
    events.push(("message_stop", json!({"type": "message_stop"})));
    text_of(&events)
}

fn said(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn stopped(reason: &str) -> Value {
    json!({"stop_reason": reason, "stop_sequence": null})
}

fn declined(category: &Value) -> Value {
    json!({"stop_reason": "refusal", "stop_sequence": null, "stop_details": {
        "type": "refusal", "category": category, "explanation": null,
        "fallback_credit_token": null}})
}

/// One turn, with what it showed and its tries.
async fn turn(body: String) -> (Turn, Vec<Event>, Vec<Try>) {
    let mock = MockHttpClient::new();
    answer(&mock, body);
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    let (events, mut shown) = mpsc::unbounded_channel::<Event>();
    let tries = Tries::default();
    let request = Request {
        preamble: Preamble {
            session: SESSION,
            system: "",
            tools: &[],
        },
        entries: &[Entry::User(vec![Content::Text("go".to_owned())])],
        tries: &tries,
    };
    let turn = provider.turn(request, &events).await.unwrap();
    let shown = iter::from_fn(|| shown.try_recv().ok()).collect();
    (turn, shown, tries.into_vec())
}

/// Who answered each try, how it ended and what it used.
fn rows(tries: &[Try]) -> Vec<(&str, Stop, Option<Tokens>)> {
    tries
        .iter()
        .map(|made| {
            assert_eq!(made.model, DEFAULT_MODEL);
            assert_eq!(made.request_id.as_deref(), Some("req_1"));
            let by = made.answered_by.as_deref().unwrap();
            (by, *made.ended.as_ref().unwrap(), made.tokens)
        })
        .collect()
}

/// The texts, and who went on after whom, in the order they were shown.
fn told(shown: &[Event]) -> Vec<String> {
    shown
        .iter()
        .filter_map(|event| {
            if let Event::Text(ref text) = *event {
                Some(text.clone())
            } else if let Event::Fallback {
                ref from,
                ref to,
                ref category,
            } = *event
            {
                Some(format!("{from} > {to}: {category:?}"))
            } else {
                None
            }
        })
        .collect()
}

#[tokio::test]
async fn every_request_asks_for_a_fallback() {
    for (credential, model) in [
        (Credential::Key, DEFAULT_MODEL),
        (Credential::Login, DEFAULT_MODEL),
        // One that takes no change of effort in the middle, and has no fallback.
        (Credential::Key, THIRD),
    ] {
        let mock = MockHttpClient::new();
        mock.push_message_stream(text("msg_1"));
        let mut provider = Anthropic::new(mock.client(), model);
        provider.credential = credential;
        converse(&provider, "Be brief.", &echo(), &mut session(), "go").await;
        let sent = mock.last_request();
        assert_eq!(sent.json()["fallbacks"], "default", "{model}");
        let betas = sent.header("anthropic-beta").unwrap();
        let asked = |beta: &str| beta == "server-side-fallback-2026-07-01";
        assert_eq!(betas.split(',').filter(|beta| asked(beta)).count(), 1);
    }
}

#[tokio::test]
async fn a_fallback_before_any_output_is_free_or_not_by_its_category() {
    for (category, billed) in [
        (json!("cyber"), false),
        (json!("cryptanalysis"), false),
        (json!("general_harms"), false),
        (Value::Null, false),
        (json!("bio"), true),
        (json!("frontier_llm"), true),
        (json!("reasoning_extraction"), true),
    ] {
        let blocks = [handover(DEFAULT_MODEL, OTHER, &category), said("done")];
        let attempts = [
            attempt("message", DEFAULT_MODEL, 100, 0),
            attempt("fallback_message", OTHER, 200, 7),
        ];
        let (turn, shown, tries) =
            turn(stream(OTHER, &blocks, &stopped("end_turn"), &attempts)).await;
        assert_eq!(turn.stop, Stop::Done);
        assert!(matches!(turn.parts[..], [Part::Text(ref text)] if text == "done"));
        let category = category.as_str();
        assert_eq!(
            told(&shown),
            [
                format!("{DEFAULT_MODEL} > {OTHER}: {category:?}"),
                "done".to_owned()
            ]
        );
        assert_eq!(
            rows(&tries),
            [
                (DEFAULT_MODEL, Stop::Refusal, billed.then_some(used(100, 0))),
                (OTHER, Stop::Done, Some(used(200, 7))),
            ],
            "{category:?}"
        );
        assert_eq!(tries[0].first_token, None);
    }
}

#[tokio::test]
async fn a_fallback_in_the_middle_goes_on_with_the_text() {
    // The stream names the model that opened it.
    let blocks = [
        said("Start with "),
        handover(DEFAULT_MODEL, OTHER, &json!("cyber")),
        said("bounds checks."),
    ];
    let attempts = [
        attempt("message", DEFAULT_MODEL, 100, 3),
        attempt("fallback_message", OTHER, 200, 7),
    ];
    let body = stream(DEFAULT_MODEL, &blocks, &stopped("end_turn"), &attempts);
    let (turn, shown, tries) = turn(body).await;
    assert_eq!(turn.parts.len(), 2);
    assert_eq!((turn.usage.input, turn.usage.output), (200, 7));
    assert_eq!(
        told(&shown),
        [
            "Start with ".to_owned(),
            format!("{DEFAULT_MODEL} > {OTHER}: Some(\"cyber\")"),
            "bounds checks.".to_owned(),
        ]
    );
    assert_eq!(
        rows(&tries),
        [
            (DEFAULT_MODEL, Stop::Refusal, Some(used(100, 3))),
            (OTHER, Stop::Done, Some(used(200, 7))),
        ]
    );
}

#[tokio::test]
async fn a_fallback_is_in_fast_mode_only_when_its_model_has_it() {
    for (asked, to, fast) in [
        (true, "claude-fable-5-2", true),
        (true, THIRD, false),
        (false, THIRD, false),
    ] {
        let blocks = [handover(OTHER, to, &json!("bio")), said("done")];
        let mut attempts = [
            attempt("message", OTHER, 100, 0),
            attempt("fallback_message", to, 200, 7),
        ];
        attempts[0]["speed"] = if asked { "fast" } else { "standard" }.into();
        let mock = MockHttpClient::new();
        answer(&mock, stream(to, &blocks, &stopped("end_turn"), &attempts));
        let mut provider = Anthropic::new(mock.client(), OTHER);
        provider.set_fast(asked);
        let tries = ask(&provider, Duration::from_hours(1)).await;
        let speeds: Vec<(Option<&str>, bool)> = tries
            .iter()
            .map(|made| (made.answered_by.as_deref(), made.fast))
            .collect();
        assert_eq!(speeds, [(Some(OTHER), asked), (Some(to), fast)]);
    }
}

#[tokio::test]
async fn when_every_model_declines_the_turn_is_refused() {
    let cyber = json!("cyber");
    let blocks = [
        handover(DEFAULT_MODEL, OTHER, &cyber),
        handover(OTHER, THIRD, &json!("bio")),
    ];
    let attempts = [
        attempt("message", DEFAULT_MODEL, 100, 0),
        attempt("message", OTHER, 200, 0),
        attempt("fallback_message", THIRD, 300, 0),
    ];
    let (turn, shown, tries) = turn(stream(THIRD, &blocks, &declined(&cyber), &attempts)).await;
    assert_eq!(turn.stop, Stop::Refusal);
    let refused = |event: &&Event| matches!(**event, Event::Refused { .. });
    assert_eq!(shown.iter().filter(refused).count(), 1);
    assert_eq!(
        rows(&tries),
        [
            (DEFAULT_MODEL, Stop::Refusal, None),
            (OTHER, Stop::Refusal, Some(used(200, 0))),
            (THIRD, Stop::Refusal, None),
        ]
    );
}

#[tokio::test]
async fn a_refusal_names_the_model_that_was_too_busy_to_go_on() {
    let attempts = [attempt("message", DEFAULT_MODEL, 100, 0)];
    let mut stop = declined(&json!("cyber"));
    stop["stop_details"]["recommended_model"] = OTHER.into();
    let (_, shown, _) = turn(stream(DEFAULT_MODEL, &[], &stop, &attempts)).await;
    assert!(
        matches!(shown[..], [Event::Refused { busy: Some(ref model), .. }] if model == OTHER),
        "{shown:?}"
    );
}

#[tokio::test]
async fn a_refusal_without_a_fallback_is_free_unless_it_said_something() {
    for (category, output, billed) in [
        ("cyber", 0_i32, false),
        ("cyber", 3_i32, true),
        ("bio", 0_i32, true),
    ] {
        let attempts = [attempt("message", DEFAULT_MODEL, 100, output)];
        let stop = declined(&json!(category));
        let (_, _, tries) = turn(stream(DEFAULT_MODEL, &[], &stop, &attempts)).await;
        let output = u64::try_from(output).unwrap();
        assert_eq!(
            rows(&tries),
            [(
                DEFAULT_MODEL,
                Stop::Refusal,
                billed.then_some(used(100, output))
            )],
            "{category} {output}"
        );
    }
}

#[tokio::test]
async fn a_later_turn_may_go_straight_to_the_other_model() {
    let attempts = [attempt("fallback_message", OTHER, 200, 7)];
    let body = stream(OTHER, &[said("done")], &stopped("end_turn"), &attempts);
    let (_, shown, tries) = turn(body).await;
    assert_eq!(told(&shown), ["done"]);
    assert_eq!(rows(&tries), [(OTHER, Stop::Done, Some(used(200, 7)))]);
}

#[tokio::test]
async fn what_the_declining_model_thought_and_called_is_neither_run_nor_sent_back() {
    let thought = |text: &str| json!({"type": "thinking", "thinking": text, "signature": "s"});
    let call =
        |id: &str| json!({"type": "tool_use", "id": id, "name": "echo", "input": {"n": 1_i32}});
    let taken = handover(DEFAULT_MODEL, OTHER, &json!("cyber"));
    let blocks = [
        thought("before"),
        said("Let me "),
        call("t1"),
        taken.clone(),
        thought("after"),
        said("look."),
        call("t2"),
    ];
    let attempts = [
        attempt("message", DEFAULT_MODEL, 100, 3),
        attempt("fallback_message", OTHER, 200, 7),
    ];
    let mock = MockHttpClient::new();
    answer(
        &mock,
        stream(DEFAULT_MODEL, &blocks, &stopped("tool_use"), &attempts),
    );
    mock.push_message_stream(text("msg_2"));
    say(&mock, &echo(), &mut session(), "go").await;

    let sent = &bodies(&mock)[1]["messages"];
    let [ref asked, ref replied, ref results] = sent.as_array().unwrap()[..] else {
        panic!("{sent}");
    };
    assert_eq!(asked["role"], "user");
    assert_eq!(
        replied["content"],
        json!([
            said("Let me "),
            taken,
            thought("after"),
            said("look."),
            call("t2")
        ])
    );
    let answered: Vec<&Value> = results["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| &result["tool_use_id"])
        .collect();
    assert_eq!(answered, ["t2"]);
}
