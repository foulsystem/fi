// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod claude_code;
mod deferred;
mod fallbacks;
mod models;
mod retries;
mod tries;

use std::{env, error::Error, future, iter, path::Path};

use anthropic::{
    Client, ClientBuilder, ErrorType,
    transport::mock::{MockHttpClient, RecordedRequest},
    types::beta::messages::BetaMessage,
};
use fi_core::{
    Call, CallId, Cancel, Compaction, Content, Effect, Effort, Ended, Entry, Event, Journal,
    Limits, Origin, Outcome, Part, Preamble, Provider, ProviderId, Report, Request, Stop,
    ToolOutput, ToolResult, ToolSpec, Tools, Tries, Turn, Usage, UserSide,
};
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use serde_json::{Value, json, value::RawValue};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::{
    Anthropic, AnthropicError, CacheLifetime, Credential, DEFAULT_MODEL, ID, LOGIN_ID, Login,
    last_model,
    messages::{request, response},
};

const SESSION: Uuid = Uuid::from_u128(0x6f1c_2b3a_0d4e_4f5a_8b6c_7d8e_9fa0_b1c2);

/// The SDK chooses the version, so an update may change it. Before accepting a new one, read its
/// migration guide, linked from <https://platform.claude.com/docs/en/api/versioning>, and continue
/// an old session: its responses are sent back as the old version gave them.
#[test]
fn the_api_version_is_the_one_fi_was_written_for() {
    assert_eq!(Client::API_VERSION, "2026-10-21");
}

/// Keeps the entries as JSON, as the store does, so that what is lost on the way shows.
#[derive(Default)]
struct Memory(Vec<String>);

impl Journal for Memory {
    type Error = serde_json::Error;

    fn context(&self) -> Result<Vec<Entry>, serde_json::Error> {
        self.0
            .iter()
            .map(|line| serde_json::from_str(line))
            .collect()
    }

    fn append(&mut self, entry: &Entry) -> Result<(), serde_json::Error> {
        self.0.push(serde_json::to_string(entry)?);
        Ok(())
    }
}

/// Answers every call with its input.
struct Echo(Vec<ToolSpec>);

impl Tools for Echo {
    fn specs(&self) -> &[ToolSpec] {
        &self.0
    }

    fn run(&self, call: &Call, _: &Cancel) -> impl Future<Output = ToolOutput> + Send {
        future::ready(ToolOutput {
            content: vec![Content::Text(call.input.get().to_owned())],
            failed: false,
            effect: Effect::Ran,
        })
    }
}

fn raw(json: &str) -> Box<RawValue> {
    RawValue::from_string(json.to_owned()).unwrap()
}

fn echo() -> Echo {
    Echo(vec![ToolSpec {
        name: "echo".to_owned(),
        description: "Says it back.".to_owned(),
        input: raw(r#"{"type":"object","properties":{"n":{"type":"integer"}}}"#),
        deferred: false,
    }])
}

fn reply(id: &str, content: &Value, stop_reason: &str) -> BetaMessage {
    serde_json::from_value(json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": DEFAULT_MODEL,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": null,
        "usage": {"input_tokens": 10, "output_tokens": 5},
    }))
    .unwrap()
}

fn text(id: &str) -> BetaMessage {
    reply(id, &json!([{"type": "text", "text": "done"}]), "end_turn")
}

/// Runs the loop on a new user message, which ends with `Done`. Returns what it showed.
async fn converse(
    provider: &Anthropic,
    system: &str,
    tools: &impl Tools,
    journal: &mut Memory,
    message: &str,
) -> Vec<Event> {
    let (outcome, shown) = converse_to_end(provider, system, tools, journal, message).await;
    assert_eq!(outcome, Outcome::Done);
    shown
}

/// `converse`, whatever the outcome.
async fn converse_to_end(
    provider: &Anthropic,
    system: &str,
    tools: &impl Tools,
    journal: &mut Memory,
    message: &str,
) -> (Outcome, Vec<Event>) {
    let preamble = Preamble {
        session: SESSION,
        system,
        tools: tools.specs(),
    };
    let (events, mut shown) = mpsc::unbounded_channel::<Event>();
    let (_cancel, cancelled) = watch::channel(false);
    let mut limits = Limits {
        turns: 9,
        context: u64::MAX,
    };
    journal
        .append(&Entry::User(vec![Content::Text(message.to_owned())]))
        .unwrap();
    let user = UserSide {
        events: &events,
        cancel: &cancelled,
        waiting: || false,
    };
    let outcome = fi_core::run(provider, tools, journal, preamble, &mut limits, &user)
        .await
        .unwrap();
    (outcome, iter::from_fn(|| shown.try_recv().ok()).collect())
}

/// `converse` with the mock.
async fn say(
    mock: &MockHttpClient,
    tools: &Echo,
    journal: &mut Memory,
    message: &str,
) -> Vec<Event> {
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    converse(&provider, "Be brief.", tools, journal, message).await
}

#[tokio::test]
async fn a_request_asks_for_the_model_set_last() {
    let mock = MockHttpClient::new();
    mock.push_message_stream(text("msg_1"));
    let mut provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    provider.set_model("claude-haiku-5-5");
    converse(&provider, "Be brief.", &echo(), &mut session(), "go").await;
    assert_eq!(bodies(&mock)[0]["model"], "claude-haiku-5-5");
}

#[test]
fn the_last_model_is_that_of_the_last_response_of_claude() {
    let by = |provider: &str, model: &str| Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new(provider),
            model: model.to_owned(),
        },
        parts: Vec::new(),
        native: raw("null"),
        usage: Usage::default(),
    };
    let entries = [
        by(ID, "with-key"),
        by(LOGIN_ID, "with-login"),
        by("openai", "other"),
        Entry::Effort(Effort::Low),
    ];
    assert_eq!(last_model(entries.iter()), Some("with-login"));
    assert_eq!(last_model(entries[..1].iter()), Some("with-key"));
    assert_eq!(last_model(entries[2..].iter()), None);
}

/// A journal that starts with its effort.
fn session() -> Memory {
    let mut journal = Memory::default();
    journal.append(&Entry::Effort(Effort::High)).unwrap();
    journal
}

/// Two calls, their results, then an answer.
async fn two_calls(mock: &MockHttpClient, journal: &mut Memory) -> Vec<Event> {
    let calls = json!([
        {"type": "tool_use", "id": "t1", "name": "echo", "input": {"n": 1_i32}},
        {"type": "tool_use", "id": "t2", "name": "echo", "input": {"n": 2_i32}},
    ]);
    mock.push_message_stream(reply("msg_1", &calls, "tool_use"));
    mock.push_message_stream(text("msg_2"));
    say(mock, &echo(), journal, "go").await
}

fn bodies(mock: &MockHttpClient) -> Vec<Value> {
    mock.requests().iter().map(RecordedRequest::json).collect()
}

/// The body of a request made from these entries.
fn body(entries: &[Entry]) -> Result<Value, AnthropicError> {
    let preamble = Preamble {
        session: SESSION,
        system: "",
        tools: &[],
    };
    let params = request::params(
        Credential::Key,
        DEFAULT_MODEL,
        CacheLifetime::OneHour,
        Request {
            preamble,
            entries,
            tries: &Tries::default(),
        },
    )?;
    Ok(serde_json::to_value(params).unwrap())
}

/// The messages of a request made from these entries.
fn messages(entries: &[Entry]) -> Result<Value, AnthropicError> {
    Ok(body(entries)?["messages"].take())
}

fn assistant(provider: &str, parts: Vec<Part>, native: &str) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new(provider),
            model: "m".to_owned(),
        },
        parts,
        native: raw(native),
        usage: Usage::default(),
    }
}

#[tokio::test]
async fn a_conversation_with_two_calls_stores_its_entries() {
    let mock = MockHttpClient::new();
    let mut journal = session();
    let shown = two_calls(&mock, &mut journal).await;
    assert!(
        shown
            .iter()
            .any(|event| matches!(*event, Event::Text(ref text) if text == "done"))
    );
    let entries: Vec<Value> = journal
        .0
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(entries.len(), 5);
    assert_eq!(entries[0], json!({"effort": "high"}));
    assert_eq!(entries[1], json!({"user": [{"text": "go"}]}));
    let first = &entries[2]["assistant"];
    assert_eq!(
        first["origin"],
        json!({"provider": "anthropic", "model": DEFAULT_MODEL})
    );
    assert_eq!(
        first["parts"],
        json!([
            {"call": {"id": "t1", "name": "echo", "input": {"n": 1_i32}}},
            {"call": {"id": "t2", "name": "echo", "input": {"n": 2_i32}}},
        ])
    );
    assert_eq!(first["native"]["id"], "msg_1");
    assert_eq!(
        first["usage"],
        json!({"input": 10_i32, "output": 5_i32, "cache_read": 0_i32, "cache_write": 0_i32})
    );
    assert_eq!(
        entries[3],
        json!({"results": [
            {"call": "t1", "content": [{"text": r#"{"n":1}"#}], "failed": false},
            {"call": "t2", "content": [{"text": r#"{"n":2}"#}], "failed": false},
        ]})
    );
    assert_eq!(entries[4]["assistant"]["parts"], json!([{"text": "done"}]));
}

#[tokio::test]
async fn every_request_starts_with_the_one_before() {
    let mock = MockHttpClient::new();
    let mut journal = session();
    two_calls(&mock, &mut journal).await;
    journal.append(&Entry::Effort(Effort::Low)).unwrap();
    let report = Report {
        session: 7,
        entry: 9,
        task: "Look".to_owned(),
        ended: Ended::Done,
        text: "Found.".to_owned(),
    };
    journal.append(&Entry::Report(report)).unwrap();
    mock.push_message_stream(text("msg_3"));
    say(&mock, &echo(), &mut journal, "again").await;

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    for pair in requests.windows(2) {
        let (mut before, mut after) = (pair[0].json(), pair[1].json());
        let (old, new) = (before["messages"].take(), after["messages"].take());
        let old = old.as_array().unwrap();
        assert_eq!(new.as_array().unwrap()[..old.len()], old[..]);
        before["diagnostics"].take();
        after["diagnostics"].take();
        assert_eq!(before.to_string(), after.to_string());
        assert_eq!(
            pair[0].header("anthropic-beta"),
            pair[1].header("anthropic-beta")
        );
    }
    let last = &requests[2];
    assert_eq!(
        last.header("anthropic-beta"),
        Some("server-side-fallback-2026-07-01,mid-conversation-output-config-2026-07-01")
    );
    let body = last.json();
    assert_eq!(body["model"], DEFAULT_MODEL);
    assert_eq!(body["max_tokens"], 128_000_i64);
    let cached = json!({"type": "ephemeral", "ttl": "1h"});
    assert_eq!(body["cache_control"], cached);
    assert_eq!(
        body["system"],
        json!([{"type": "text", "text": "Be brief.", "cache_control": cached}])
    );
    assert_eq!(body["output_config"], json!({"effort": "high"}));
    let thinking = json!({"type": "adaptive", "display": "summarized"});
    assert_eq!(body["thinking"], thinking);
    assert_eq!(
        body["messages"][4],
        json!({"role": "system", "content": [], "output_config": {"effort": "low"}})
    );
    let read = "report of session 7, done: Look\n\nFound.";
    assert_eq!(
        body["messages"][5],
        json!({"role": "user", "content": [{"type": "text", "text": read}]})
    );
}

#[test]
fn the_cache_of_the_default_model_holds_for_any_effort() {
    let provider = Anthropic::new(MockHttpClient::new().client(), DEFAULT_MODEL);
    assert!(!provider.cache_needs_same_effort());
}

#[tokio::test]
async fn an_older_model_gets_the_last_effort_at_the_top_only() {
    for (model, sent, recorded) in [
        ("claude-opus-4-8", "xhigh", Effort::Xhigh),
        ("claude-sonnet-4-6", "high", Effort::High),
    ] {
        let mock = MockHttpClient::new();
        mock.push_message_stream(text("msg_1"));
        let provider = Anthropic::new(mock.client(), model);
        assert!(provider.cache_needs_same_effort(), "{model}");
        let user = || Entry::User(vec![Content::Text("go".to_owned())]);
        let entries = [
            Entry::Effort(Effort::Low),
            user(),
            assistant("openai", vec![Part::Text("done".to_owned())], "null"),
            Entry::Effort(Effort::Xhigh),
            user(),
        ];
        let tries = Tries::default();
        let request = Request {
            preamble: Preamble {
                session: SESSION,
                system: "",
                tools: &[],
            },
            entries: &entries,
            tries: &tries,
        };
        let (events, _shown) = mpsc::unbounded_channel();
        provider.turn(request, &events).await.unwrap();
        let request = mock.last_request();
        assert_eq!(
            request.header("anthropic-beta"),
            Some("server-side-fallback-2026-07-01"),
            "{model}"
        );
        let body = request.json();
        assert_eq!(body["output_config"], json!({"effort": sent}), "{model}");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3, "{model}");
        assert!(messages.iter().all(|message| message["role"] != "system"));
        let made = tries.into_vec();
        assert_eq!(made[0].effort, Some(recorded), "{model}");
    }
}

#[tokio::test]
async fn a_model_come_back_to_gets_its_last_request_and_what_followed() {
    let mock = MockHttpClient::new();
    let mut journal = session();
    for (id, model, effort) in [
        ("msg_1", DEFAULT_MODEL, Effort::Low),
        ("msg_2", "claude-opus-4-8", Effort::Max),
        ("msg_3", DEFAULT_MODEL, Effort::Low),
    ] {
        journal.append(&Entry::Effort(effort)).unwrap();
        mock.push_message_stream(text(id));
        let provider = Anthropic::new(mock.client(), model);
        converse(&provider, "Be brief.", &echo(), &mut journal, "go").await;
    }
    let [ref first, _, ref last] = *bodies(&mock) else {
        panic!("three requests");
    };
    let before = first["messages"].as_array().unwrap();
    assert_eq!(
        last["messages"].as_array().unwrap()[..before.len()],
        before[..]
    );
    assert_eq!(first["output_config"], last["output_config"]);
}

#[tokio::test]
async fn a_side_question_sends_the_next_request_and_the_question_after_it() {
    let mock = MockHttpClient::new();
    let mut journal = session();
    two_calls(&mock, &mut journal).await;
    let stored = journal.context().unwrap();
    let said = |text: &str| Entry::User(vec![Content::Text(text.to_owned())]);
    // The next request once a prompt has ended, and the one while it waits for the next response,
    // which ends with the results.
    let idle = [
        stored.clone(),
        vec![Entry::Effort(Effort::Low), said("again")],
    ]
    .concat();
    let running = stored[..4].to_vec();
    let asked_idle = [&idle[..idle.len() - 1], &[said("why?")]].concat();
    let asked_running = [running.clone(), vec![said("why?")]].concat();
    for (next, asked) in [(idle, asked_idle), (running, asked_running)] {
        let (mut next, mut asked) = (body(&next).unwrap(), body(&asked).unwrap());
        let (before, after) = (next["messages"].take(), asked["messages"].take());
        assert_eq!(next.to_string(), asked.to_string());
        let (before, after) = (before.as_array().unwrap(), after.as_array().unwrap());
        let (last, before) = before.split_last().unwrap();
        assert_eq!(
            Value::from(after[..before.len()].to_vec()).to_string(),
            Value::from(before.to_vec()).to_string()
        );
        let after = &after[before.len()];
        assert_eq!(after["role"], last["role"]);
        // The question takes the place of the prompt, or follows the results.
        if last["content"][0]["type"] == "tool_result" {
            let results = last["content"].as_array().unwrap();
            assert_eq!(
                after["content"].as_array().unwrap()[..results.len()],
                *results
            );
        }
    }
}

#[tokio::test]
async fn five_minutes_of_cache_change_only_the_lifetime_of_the_conversation() {
    let mut requests: Vec<(Value, Option<String>)> = Vec::new();
    for lifetime in [CacheLifetime::OneHour, CacheLifetime::FiveMinutes] {
        let mock = MockHttpClient::new();
        mock.push_message_stream(text("msg_1"));
        let provider = Anthropic::new(mock.client(), DEFAULT_MODEL).with_cache(lifetime);
        assert_eq!(provider.cache(), lifetime);
        converse(&provider, "Be brief.", &echo(), &mut session(), "go").await;
        let [ref request] = mock.requests()[..] else {
            panic!("not one request");
        };
        let beta: Option<String> = request.header("anthropic-beta").map(str::to_owned);
        requests.push((request.json(), beta));
    }
    let [(hour, hour_beta), (minutes, minutes_beta)] = <[_; 2]>::try_from(requests).unwrap();
    // After the tools, after the system prompt, and at the end.
    assert_eq!(hour.to_string().matches(r#""ttl":"1h""#).count(), 3);
    let mut expected = hour;
    expected["cache_control"]["ttl"] = "5m".into();
    assert_eq!(expected.to_string(), minutes.to_string());
    assert_eq!(hour_beta, minutes_beta);
    assert_eq!(CacheLifetime::OneHour.duration().as_secs(), 3600);
    assert_eq!(CacheLifetime::FiveMinutes.duration().as_secs(), 300);
}

#[test]
fn only_a_short_cache_is_refreshed_and_just_before_it_is_lost() {
    assert_eq!(CacheLifetime::OneHour.refresh_after(), None);
    let short = CacheLifetime::FiveMinutes;
    let after = short.refresh_after().unwrap().as_secs();
    assert!((270..=295).contains(&after), "{after}");
}

#[tokio::test]
async fn a_response_is_replayed_as_it_came() {
    let mock = MockHttpClient::new();
    let start = |index: u8, block: Value| {
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": block}),
        )
    };
    let delta = |index: u8, delta: Value| {
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": delta}),
        )
    };
    let stop = |index: u8| {
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": index}),
        )
    };
    mock.push_events([
        (
            "message_start",
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "model": DEFAULT_MODEL,
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 10_i32, "output_tokens": 1_i32},
            }}),
        ),
        start(
            0,
            json!({"type": "thinking", "thinking": "", "signature": ""}),
        ),
        delta(0, json!({"type": "signature_delta", "signature": "signed"})),
        stop(0),
        start(1, json!({"type": "from_the_future", "x": 1_i32})),
        stop(1),
        start(
            2,
            json!({"type": "tool_use", "id": "t1", "name": "echo", "input": {}}),
        ),
        delta(
            2,
            json!({"type": "input_json_delta", "partial_json": r#"{"z":1.0,"a":1e2}"#}),
        ),
        stop(2),
        (
            "message_delta",
            json!({"type": "message_delta",
                "delta": {"stop_reason": "tool_use", "stop_sequence": null},
                "usage": {"output_tokens": 5_i32}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]);
    mock.push_message_stream(text("msg_2"));
    mock.push_message_stream(text("msg_3"));
    let mut journal = session();
    say(&mock, &echo(), &mut journal, "go").await;
    say(&mock, &echo(), &mut journal, "again").await;

    let replays: Vec<String> = bodies(&mock)
        .iter()
        .skip(1)
        .map(|body| body["messages"][1].to_string())
        .collect();
    assert_eq!(replays.len(), 2);
    assert_eq!(replays[0], replays[1]);
    // The SDK orders the fields of its own types; a value it only holds keeps its order.
    assert_eq!(
        replays[0],
        concat!(
            r#"{"role":"assistant","content":["#,
            r#"{"type":"thinking","signature":"signed","thinking":""},"#,
            r#"{"type":"from_the_future","x":1},"#,
            r#"{"type":"tool_use","id":"t1","input":{"z":1.0,"a":100.0},"name":"echo"}]}"#,
        )
    );
}

#[tokio::test]
async fn thinking_is_shown_as_it_comes_and_no_empty_piece_is() {
    let mock = MockHttpClient::new();
    let start = |index: u8, block: Value| {
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": block}),
        )
    };
    let delta = |index: u8, delta: Value| {
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": delta}),
        )
    };
    let piece = |text: &str| delta(0, json!({"type": "thinking_delta", "thinking": text}));
    let stop = |index: u8| {
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": index}),
        )
    };
    mock.push_events([
        (
            "message_start",
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "model": DEFAULT_MODEL,
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 10_i32, "output_tokens": 1_i32},
            }}),
        ),
        start(
            0,
            json!({"type": "thinking", "thinking": "", "signature": ""}),
        ),
        piece(""),
        piece("Let me "),
        piece(""),
        piece("see."),
        delta(0, json!({"type": "signature_delta", "signature": "signed"})),
        stop(0),
        start(1, json!({"type": "text", "text": ""})),
        delta(1, json!({"type": "text_delta", "text": "done"})),
        stop(1),
        (
            "message_delta",
            json!({"type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                "usage": {"output_tokens": 5_i32}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]);
    let mut journal = session();
    let shown: Vec<String> = say(&mock, &echo(), &mut journal, "go")
        .await
        .into_iter()
        .filter_map(|event| match event {
            Event::Thinking(piece) => Some(format!("thinking {piece}")),
            Event::Text(text) => Some(format!("text {text}")),
            Event::Call(_)
            | Event::Sent(_)
            | Event::Report(_)
            | Event::Ran(_)
            | Event::Retry { .. }
            | Event::Usage(_)
            | Event::Compacted { .. }
            | Event::CacheMiss { .. }
            | Event::Slowed { .. }
            | Event::Fallback { .. }
            | Event::Refused { .. } => None,
        })
        .collect();
    assert_eq!(shown, ["thinking Let me ", "thinking see.", "text done"]);
    // It is no part of the answer.
    let answer: Value = serde_json::from_str(&journal.0[2]).unwrap();
    assert_eq!(answer["assistant"]["parts"], json!([{"text": "done"}]));
}

#[tokio::test]
async fn diagnostics_name_the_previous_response() {
    let mock = MockHttpClient::new();
    let mut lost = text("msg_2");
    lost.diagnostics = serde_json::from_value(json!({
        "cache_miss_reason": {"type": "tools_changed", "cache_missed_input_tokens": 1200_i32}
    }))
    .unwrap();
    lost.usage.cache_creation_input_tokens = Some(590);
    // Most of it was found: in the cache of a model that is asked again.
    let mut found = lost.clone();
    found.usage.cache_creation_input_tokens = Some(589);
    mock.push_message_stream(text("msg_1"));
    mock.push_message_stream(lost);
    mock.push_message_stream(found);
    let mut journal = session();
    say(&mock, &echo(), &mut journal, "go").await;
    let shown = say(&mock, &echo(), &mut journal, "again").await;

    let bodies = bodies(&mock);
    assert_eq!(
        bodies[0]["diagnostics"],
        json!({"previous_message_id": null})
    );
    assert_eq!(
        bodies[1]["diagnostics"],
        json!({"previous_message_id": "msg_1"})
    );
    assert!(shown.iter().any(|event| matches!(
        *event,
        Event::CacheMiss { ref reason, tokens: 1200 } if reason == "tools_changed"
    )));
    let shown = say(&mock, &echo(), &mut journal, "once more").await;
    let missed = |event: &Event| matches!(*event, Event::CacheMiss { .. });
    assert!(!shown.iter().any(missed));
}

#[tokio::test]
async fn a_refusal_is_told_and_left_out_of_later_requests() {
    let mock = MockHttpClient::new();
    let calls = json!([
        {"type": "text", "text": "partial"},
        {"type": "tool_use", "id": "t1", "name": "echo", "input": {"n": 1_i32}},
    ]);
    let mut refused = reply("msg_1", &calls, "refusal");
    refused.stop_details = serde_json::from_value(json!({
        "type": "refusal", "category": "cyber", "explanation": "no", "fallback_credit_token": null
    }))
    .unwrap();
    mock.push_message_stream(refused);
    // Neither text.
    let mut bare = reply("msg_2", &json!([]), "refusal");
    bare.stop_details = serde_json::from_value(json!({
        "type": "refusal", "category": null, "explanation": null, "fallback_credit_token": null
    }))
    .unwrap();
    mock.push_message_stream(bare);
    mock.push_message_stream(text("msg_3"));
    let mut journal = session();
    let told = |shown: &[Event]| -> Vec<(Option<String>, Option<String>)> {
        shown
            .iter()
            .filter_map(|event| {
                if let Event::Refused {
                    ref category,
                    ref explanation,
                    busy: None,
                } = *event
                {
                    Some((category.clone(), explanation.clone()))
                } else {
                    None
                }
            })
            .collect()
    };
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    let (outcome, shown) =
        converse_to_end(&provider, "Be brief.", &echo(), &mut journal, "go").await;
    assert_eq!(outcome, Outcome::Refusal);
    assert_eq!(
        told(&shown),
        [(Some("cyber".to_owned()), Some("no".to_owned()))]
    );
    let (_, shown) = converse_to_end(&provider, "Be brief.", &echo(), &mut journal, "again").await;
    assert_eq!(told(&shown), [(None, None)]);
    say(&mock, &echo(), &mut journal, "last").await;

    let last = &bodies(&mock)[2]["messages"];
    let texts: Vec<&str> = last
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"][0]["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(texts, ["go", "again", "last"]);
}

#[test]
fn every_stop_reason_has_its_stop() {
    let table: [(&str, Stop); 8] = [
        ("end_turn", Stop::Done),
        ("stop_sequence", Stop::Done),
        ("tool_use", Stop::Tools),
        ("pause_turn", Stop::Pause),
        ("max_tokens", Stop::Length),
        ("model_context_window_exceeded", Stop::Length),
        ("server_timeout", Stop::Length),
        ("refusal", Stop::Refusal),
    ];
    for (reason, stop) in table {
        assert_eq!(response::stop(Some(reason)).unwrap(), stop, "{reason}");
    }
    let unknown = response::stop(Some("compaction")).unwrap_err();
    assert!(unknown.to_string().contains("compaction"));
    assert!(matches!(
        response::stop(None),
        Err(AnthropicError::NoStopReason)
    ));
}

#[test]
fn every_media_type_has_its_block() {
    let table: [(&str, Option<&str>); 3] = [
        ("image/png", Some("image")),
        ("application/pdf", Some("document")),
        ("text/html", None),
    ];
    for (mime, block) in table {
        let media = Content::Media {
            mime: mime.to_owned(),
            data: "aGk=".to_owned(),
        };
        let sent = messages(&[Entry::User(vec![media])]);
        match block {
            Some(block) => assert_eq!(
                sent.unwrap()[0]["content"][0],
                json!({
                    "type": block,
                    "source": {"type": "base64", "media_type": mime, "data": "aGk="},
                })
            ),
            None => assert!(sent.unwrap_err().to_string().contains(mime)),
        }
    }
}

#[test]
fn empty_texts_and_messages_are_left_out() {
    let call = Part::Call(Call {
        id: CallId::new("t1"),
        name: "echo".to_owned(),
        input: raw(r#"{"n":1}"#),
    });
    let silent = serde_json::to_string(&reply(
        "msg_1",
        &json!([{"type": "text", "text": ""}]),
        "end_turn",
    ))
    .unwrap();
    let entries = [
        Entry::User(vec![Content::Text("go".to_owned())]),
        assistant(ID, Vec::new(), &silent),
        assistant("other", vec![Part::Text(String::new()), call], "{}"),
        Entry::Results(vec![ToolResult {
            call: CallId::new("t1"),
            content: vec![Content::Text(String::new())],
            failed: false,
        }]),
    ];
    assert_eq!(
        messages(&entries).unwrap(),
        json!([
            {"role": "user", "content": [{"type": "text", "text": "go"}]},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "echo", "input": {"n": 1_i32}},
            ]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1"}]},
        ])
    );
}

/// The provider of the login in the directory `FI_DATA`, when there is one, else that of the
/// environment.
fn live_provider(model: &str) -> Anthropic {
    let login = env::var_os("FI_DATA")
        .map(|data| Login::at(Path::new(&data)))
        .filter(|login| login.is_stored().unwrap());
    match login {
        Some(login) => Anthropic::from_login(login, model),
        None => Anthropic::from_env(model),
    }
    .unwrap()
}

#[tokio::test]
#[ignore = "calls the real API, which costs money: `just live`"]
async fn live_a_change_of_effort_keeps_the_cache() {
    let provider = live_provider("claude-haiku-5-5");
    // Well over 1,000 tokens: a shorter prompt may not be cached.
    let system = "Answer every question with one short sentence. ".repeat(200);
    let tools = Echo(Vec::new());
    let mut journal = session();
    converse(&provider, &system, &tools, &mut journal, "What is 2+2?").await;
    journal.append(&Entry::Effort(Effort::Low)).unwrap();
    let shown = converse(&provider, &system, &tools, &mut journal, "And 3+3?").await;

    assert!(
        !shown
            .iter()
            .any(|event| matches!(*event, Event::CacheMiss { .. })),
        "{shown:?}"
    );
    let second = journal.context().unwrap().pop();
    assert!(
        matches!(second, Some(Entry::Assistant { usage, .. }) if usage.cache_read > 0),
        "{:?}",
        journal.0.last()
    );
}

#[tokio::test]
#[ignore = "calls the real API, which costs money: `just live`"]
async fn live_a_refresh_reads_the_cache_and_writes_nothing() {
    let provider = live_provider(DEFAULT_MODEL).with_cache(CacheLifetime::FiveMinutes);
    // Neither the system prompt nor the conversation is in the cache of an earlier run.
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let long = format!("{now} ") + &"Answer with one short sentence. ".repeat(400);
    let tools = echo();
    let mut journal = session();
    converse(
        &provider,
        &long,
        &tools,
        &mut journal,
        &format!("{long}What is 2+2?"),
    )
    .await;
    let mut entries = journal.context().unwrap();
    let Some(Entry::Assistant { usage, .. }) = entries.pop() else {
        panic!("no response");
    };
    let tries = Tries::default();
    let request = Request {
        preamble: Preamble {
            session: SESSION,
            system: &long,
            tools: tools.specs(),
        },
        entries: &entries,
        tries: &tries,
    };
    provider.refresh(request).await.unwrap();
    let tokens = tries.into_vec()[0].tokens.unwrap();
    assert_eq!(tokens.output, 0);
    assert_eq!((tokens.cache_write_5m, tokens.cache_write_1h), (0, 0));
    assert_eq!(tokens.cache_read, usage.cache_read + usage.cache_write);
}

#[tokio::test]
#[ignore = "calls the real API, which costs money: `just live`"]
async fn live_an_older_model_calls_a_tool_and_takes_a_change_of_effort() {
    for model in ["claude-opus-4-8", "claude-sonnet-4-6"] {
        let provider = live_provider(model);
        let mut journal = session();
        let ask = "Call echo once with n = 1, then say done.";
        converse(&provider, "Be brief.", &echo(), &mut journal, ask).await;
        let entries = journal.context().unwrap();
        let called = |entry: &Entry| matches!(*entry, Entry::Results(_));
        assert!(entries.iter().any(called), "{model}: {entries:?}");
        journal.append(&Entry::Effort(Effort::Xhigh)).unwrap();
        converse(&provider, "Be brief.", &echo(), &mut journal, "And 3+3?").await;
    }
}

/// Refuses every call, as the tools of fi do with an input that is not JSON.
struct Refuse(Echo);

impl Tools for Refuse {
    fn specs(&self) -> &[ToolSpec] {
        self.0.specs()
    }

    async fn run(&self, call: &Call, cancel: &Cancel) -> ToolOutput {
        ToolOutput {
            failed: true,
            ..self.0.run(call, cancel).await
        }
    }
}

#[tokio::test]
async fn a_call_whose_input_is_not_json_is_answered_and_replayed() {
    let mock = MockHttpClient::new();
    let start = json!({"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant", "model": DEFAULT_MODEL,
        "content": [], "stop_reason": null, "stop_sequence": null,
        "usage": {"input_tokens": 1_i32, "output_tokens": 1_i32},
    }});
    mock.push_events([
        ("message_start", start),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0_i32, "content_block":
                {"type": "tool_use", "id": "t1", "name": "echo", "input": {}}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0_i32,
                "delta": {"type": "input_json_delta", "partial_json": "{\"n\": "}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0_i32}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta",
                "delta": {"stop_reason": "tool_use", "stop_sequence": null},
                "usage": {"output_tokens": 5_i32}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]);
    mock.push_message_stream(text("msg_2"));
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    converse(&provider, "", &Refuse(echo()), &mut session(), "go").await;

    let bodies = bodies(&mock);
    let (old, new) = (&bodies[0]["messages"], &bodies[1]["messages"]);
    let old = old.as_array().unwrap();
    assert_eq!(new.as_array().unwrap()[..old.len()], old[..]);
    assert_eq!(
        new[1]["content"][0]["input"],
        json!({"INVALID_JSON": "{\"n\": "})
    );
    assert_eq!(new[2]["content"][0]["tool_use_id"], "t1");
    assert_eq!(new[2]["content"][0]["is_error"], true);
}

#[tokio::test]
async fn an_api_error_shows_the_message_of_the_api() {
    let mock = MockHttpClient::new();
    mock.push_api_error(400, ErrorType::InvalidRequest, "prompt is too long");
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    let preamble = Preamble {
        session: SESSION,
        system: "",
        tools: &[],
    };
    let entries = [Entry::User(vec![Content::Text("go".to_owned())])];
    let (events, _shown) = mpsc::unbounded_channel::<Event>();
    let error = provider
        .turn(
            Request {
                preamble,
                entries: &entries,
                tries: &Tries::default(),
            },
            &events,
        )
        .await
        .unwrap_err();
    let chain: Vec<String> =
        iter::successors(Some::<&dyn Error>(&error), |error| (*error).source())
            .map(ToString::to_string)
            .collect();
    assert!(chain.join("\n").contains("prompt is too long"), "{chain:?}");
}

#[tokio::test]
async fn the_first_text_or_tool_input_of_a_turn_is_timed_once() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let mock = MockHttpClient::new();
    let call = json!([{"type": "tool_use", "id": "c1", "name": "echo", "input": {"n": "1"}}]);
    mock.push_message_stream(reply("msg_1", &call, "tool_use"));
    mock.push_message_stream(text("msg_2"));
    // Without either, there is nothing to time.
    mock.push_message_stream(reply("msg_3", &json!([]), "end_turn"));
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    for _ in 0..2_u8 {
        converse(&provider, "Be brief.", &echo(), &mut session(), "go").await;
    }
    let timed: Vec<usize> = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|metric| metric.0.key().name() == "fi_first_token_seconds")
        .map(|(_, _, _, value)| match value {
            DebugValue::Histogram(values) => values.len(),
            DebugValue::Counter(_) | DebugValue::Gauge(_) => panic!("not a histogram"),
        })
        .collect();
    assert_eq!(timed, [2]);
}

#[tokio::test]
async fn a_compacted_session_sends_its_view_then_the_prompt() {
    let mock = MockHttpClient::new();
    mock.push_message_stream(text("msg_1"));
    let mut journal = Memory::default();
    let view = Compaction::View("what was said".to_owned());
    journal.append(&Entry::Compaction(view)).unwrap();
    journal.append(&Entry::Effort(Effort::Low)).unwrap();
    say(&mock, &echo(), &mut journal, "and now").await;

    let body = mock.requests()[0].json();
    // Two in the request: the API reads messages of the same role in a row as one.
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "what was said"}]},
            {"role": "user", "content": [{"type": "text", "text": "and now"}]},
        ])
    );
    assert_eq!(body["output_config"], json!({"effort": "low"}));
}

#[test]
fn a_profile_of_ant_auth_login_is_found_by_name_or_as_the_active_one() {
    use anthropic::credentials::profiles::ConfigDir;
    let scratch = crate::login::tests::Scratch::new("profiles");
    let dir = ConfigDir::new(&scratch.0);
    assert!(!crate::is_profile(&dir, None));
    std::fs::create_dir_all(scratch.0.join("configs")).unwrap();
    std::fs::write(
        scratch.0.join("configs/work.json"),
        r#"{"authentication":{"type":"user_oauth","client_id":"c"}}"#,
    )
    .unwrap();
    assert!(crate::is_profile(&dir, Some("work".to_owned())));
    assert!(!crate::is_profile(&dir, Some("home".to_owned())));
    // Without a name, the active profile is `default`.
    assert!(!crate::is_profile(&dir, None));
    std::fs::write(
        scratch.0.join("configs/default.json"),
        r#"{"authentication":{"type":"user_oauth","client_id":"c"}}"#,
    )
    .unwrap();
    assert!(crate::is_profile(&dir, None));
    // A blank name is no name.
    assert!(crate::is_profile(&dir, Some(" ".to_owned())));
}

#[test]
fn a_client_needs_a_key_or_a_token() {
    let keyed = |builder: ClientBuilder| Anthropic::keyed(builder.build().unwrap(), "m").is_ok();
    assert!(keyed(Client::builder().api_key("k")));
    assert!(keyed(Client::builder().auth_token("t")));
    assert!(!keyed(Client::builder()));
}
