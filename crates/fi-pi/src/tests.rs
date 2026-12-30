// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Invented sessions, read.

use std::{
    collections::BTreeMap,
    convert::Infallible,
    io::{self, BufRead, Cursor, Read, Seek, SeekFrom},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use fi_core::{Effort, ErrorName, Failure, Foreign, Money, Reported, Stop, Tokens};
use serde_json::{Value, json};

use crate::{Header, PiError, ReadError, Session, Summary};

/// 2026-01-02T03:04:00Z, in seconds after 1970.
const START: u64 = 1_767_323_040;

fn at(second: u64) -> String {
    format!("2026-01-02T03:04:{second:02}.000Z")
}

fn time(second: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(START + second)
}

fn head() -> Value {
    json!({"type": "session", "version": 3, "id": "s1", "timestamp": at(0), "cwd": "/w"})
}

fn file(lines: &[Value]) -> Vec<u8> {
    std::iter::once(&head())
        .chain(lines)
        .flat_map(|line| format!("{line}\n").into_bytes())
        .collect()
}

fn read_bytes(bytes: Vec<u8>) -> (Vec<Foreign>, Summary) {
    let mut session = Session::open(Cursor::new(bytes)).unwrap();
    let mut rows: Vec<Foreign> = Vec::new();
    let summary = session
        .read(|row| {
            rows.push(row);
            Ok::<(), Infallible>(())
        })
        .unwrap();
    (rows, summary)
}

fn read(lines: &[Value]) -> (Vec<Foreign>, Summary) {
    read_bytes(file(lines))
}

/// Each entry: the number of its parent, its second and its JSON.
fn entries(rows: &[Foreign]) -> Vec<(Option<usize>, u64, Value)> {
    rows.iter()
        .filter_map(|row| match *row {
            Foreign::Entry {
                parent,
                at,
                ref entry,
            } => {
                let second = at.duration_since(time(0)).unwrap().as_secs();
                Some((parent, second, serde_json::to_value(entry).unwrap()))
            }
            Foreign::Request { .. } => None,
        })
        .collect()
}

/// The entry a request answered, and how it ended.
type End = (Option<usize>, Option<Result<Stop, Failure>>);

fn requests(rows: &[Foreign]) -> Vec<(Option<usize>, Reported)> {
    rows.iter()
        .filter_map(|row| match *row {
            Foreign::Request { entry, ref request } => Some((entry, request.clone())),
            Foreign::Entry { .. } => None,
        })
        .collect()
}

fn line(kind: &str, id: &str, parent: Option<&str>, second: u64, fields: Value) -> Value {
    let mut line = json!({"type": kind, "id": id, "parentId": parent, "timestamp": at(second)});
    let Value::Object(fields) = fields else {
        panic!("the fields of a line are an object")
    };
    line.as_object_mut().unwrap().extend(fields);
    line
}

fn message(id: &str, parent: Option<&str>, second: u64, message: Value) -> Value {
    let mut fields = json!({});
    fields["message"] = message;
    line("message", id, parent, second, fields)
}

fn user(id: &str, parent: Option<&str>, second: u64, text: &str) -> Value {
    message(id, parent, second, json!({"role": "user", "content": text}))
}

fn assistant(content: Value, stop: &str) -> Value {
    let mut message = json!({
        "role": "assistant", "provider": "p", "model": "m", "stopReason": stop,
    });
    message["content"] = content;
    message
}

fn reply(id: &str, parent: Option<&str>, second: u64, text: &str) -> Value {
    let content = json!([{"type": "text", "text": text}]);
    message(id, parent, second, assistant(content, "stop"))
}

fn calling(id: &str, parent: Option<&str>, second: u64, calls: &[&str]) -> Value {
    let content: Vec<Value> = calls
        .iter()
        .map(|call| json!({"type": "toolCall", "id": call, "name": "bash", "arguments": {}}))
        .collect();
    message(id, parent, second, assistant(content.into(), "toolUse"))
}

fn result(id: &str, parent: Option<&str>, second: u64, call: &str, text: &str) -> Value {
    let content = json!([{"type": "text", "text": text}]);
    message(
        id,
        parent,
        second,
        json!({"role": "toolResult", "toolCallId": call, "content": content}),
    )
}

fn said(text: &str) -> Value {
    json!({"user": [{"text": text}]})
}

fn answer(call: &str, text: &str) -> Value {
    json!({"call": call, "content": [{"text": text}], "failed": false})
}

fn interrupted(call: &str) -> Value {
    let text = "interrupted, outcome unknown";
    json!({"call": call, "content": [{"text": text}], "failed": true})
}

fn left_out(kinds: &[(&str, usize)]) -> BTreeMap<String, usize> {
    kinds
        .iter()
        .map(|&(kind, count)| (kind.to_owned(), count))
        .collect()
}

/// The kind of an entry and, for a reply, the text of its first part.
fn short(entry: &Value) -> String {
    let (kind, body) = entry.as_object().unwrap().iter().next().unwrap();
    match body.pointer("/parts/0/text") {
        Some(text) => format!("{kind} {}", text.as_str().unwrap()),
        None => kind.clone(),
    }
}

/// The number of the parent and the short form of each entry.
fn shape(rows: &[Foreign]) -> Vec<(Option<usize>, String)> {
    entries(rows)
        .into_iter()
        .map(|(parent, _, entry)| (parent, short(&entry)))
        .collect()
}

#[test]
fn the_header_says_what_the_session_is() {
    let mut first = head();
    first["parentSession"] = json!("/sessions/parent.jsonl");
    let session = Session::open(Cursor::new(format!("{first}\n"))).unwrap();
    assert_eq!(
        *session.header(),
        Header {
            id: "s1".to_owned(),
            cwd: "/w".to_owned(),
            created_at: time(0),
            parent_session: Some("/sessions/parent.jsonl".to_owned()),
        }
    );
}

#[test]
fn a_file_without_a_header_is_refused() {
    let mut without_id = head();
    without_id.as_object_mut().unwrap().remove("id");
    let mut odd_time = head();
    odd_time["timestamp"] = json!("yesterday");
    let mut odd_version = head();
    odd_version["version"] = json!("three");
    let user = user("a", None, 1, "hi");
    for first in [
        String::new(),
        "not JSON".to_owned(),
        "{}".to_owned(),
        user.to_string(),
        without_id.to_string(),
        odd_time.to_string(),
        odd_version.to_string(),
    ] {
        let error = Session::open(Cursor::new(first.clone())).unwrap_err();
        assert!(matches!(error, PiError::NoHeader), "{first}: {error}");
    }
}

#[test]
fn another_version_is_refused_by_name() {
    let mut first = head();
    first["version"] = json!(2_i32);
    let error = Session::open(Cursor::new(first.to_string())).unwrap_err();
    assert_eq!(
        error.to_string(),
        "a session of pi of version 2: fi reads version 3"
    );
    // Version 1 does not say one.
    first.as_object_mut().unwrap().remove("version");
    let error = Session::open(Cursor::new(first.to_string())).unwrap_err();
    assert!(matches!(error, PiError::Version(1)), "{error}");
}

#[test]
fn what_is_said_is_one_text() {
    let blocks = json!([
        {"type": "text", "text": "look"},
        {"type": "text", "text": "  "},
        {"type": "image", "mimeType": "image/png", "data": "AAAA"},
        {"type": "later"},
    ]);
    let (rows, summary) = read(&[
        message("a", None, 1, json!({"role": "user", "content": blocks})),
        line(
            "custom_message",
            "b",
            Some("a"),
            2,
            json!({"content": "from an extension"}),
        ),
        message(
            "c",
            Some("b"),
            3,
            json!({"role": "custom", "content": "a note"}),
        ),
        message("d", Some("c"), 4, json!({"role": "user", "content": " "})),
        user("e", Some("d"), 5, "last"),
    ]);
    assert_eq!(
        entries(&rows),
        [
            (None, 1, said("look\n[image/png]")),
            (Some(0), 2, said("from an extension")),
            (Some(1), 3, said("a note")),
            (Some(2), 5, said("last")),
        ]
    );
    assert_eq!(summary.left_out, left_out(&[("empty message", 1)]));
    assert_eq!(summary.head, Some(3));
    assert_eq!(summary.latest, Some(time(5)));
}

#[test]
fn a_reply_keeps_its_parts_and_what_pi_alone_says_of_it() {
    let content = json!([
        {"type": "thinking", "thinking": "hm", "thinkingSignature": "sig"},
        {"type": "text", "text": "Look.", "textSignature": "sig"},
        {"type": "text", "text": " "},
        {"type": "toolCall", "id": "c|1", "name": "bash", "arguments": {"command": "ls"},
         "thoughtSignature": "sig"},
        {"type": "later", "thoughtSignature": "sig", "kept": 1_i32},
    ]);
    let mut pi = assistant(content, "toolUse");
    let fields = pi.as_object_mut().unwrap();
    fields.extend(
        json!({
            "usage": {"input": 1_i32, "output": 2_i32, "cacheRead": 3_i32, "cacheWrite": 4_i32},
            "diagnostics": [{"secret": 1_i32}],
            "errorMessage": "quotes the request",
            "responseModel": "m-2026",
            "api": "messages",
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let (rows, _) = read(&[message("a", None, 1, pi)]);
    let native = json!({
        "role": "assistant", "provider": "p", "model": "m", "stopReason": "toolUse",
        "responseModel": "m-2026", "api": "messages",
        "content": [
            {"type": "thinking", "thinking": "hm"},
            {"type": "text", "text": " "},
            {"type": "later", "kept": 1_i32},
        ],
    });
    assert_eq!(
        entries(&rows),
        [(
            None,
            1,
            json!({"assistant": {
                "origin": {"provider": "pi", "model": "m-2026"},
                "parts": [
                    {"text": "Look."},
                    {"call": {"id": "c_1", "name": "bash", "input": {"command": "ls"}}},
                ],
                "native": native,
                "usage": {"input": 1_i32, "output": 2_i32, "cache_read": 3_i32, "cache_write": 4_i32},
            }})
        )]
    );
    assert_eq!(requests(&rows)[0].1.ended, Some(Ok(Stop::Tools)));
}

#[test]
fn a_reply_tells_its_request() {
    let mut pi = assistant(json!([{"type": "text", "text": "ok"}]), "stop");
    let fields = pi.as_object_mut().unwrap();
    fields.extend(
        json!({
            "responseModel": "m-2026",
            "responseId": "r1",
            "thinkingLevel": "xhigh",
            "timestamp": (START + 7) * 1000,
            "durationMs": 1_500.0_f64,
            "usage": {
                "input": 10.4_f64, "output": 20_i32, "cacheRead": 30_i32, "cacheWrite": 40_i32,
                "cacheWrite1h": 15_i32, "reasoning": 50_i32, "cost": {"total": 0.25_f64},
            },
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let (rows, summary) = read(&[message("a", None, 1, pi)]);
    assert_eq!(
        requests(&rows),
        [(
            Some(0),
            Reported {
                purpose: "turn".to_owned(),
                provider: "p".to_owned(),
                model: "m".to_owned(),
                answered_by: Some("m-2026".to_owned()),
                effort: Some(Effort::Xhigh),
                started_at: time(7),
                duration: Some(Duration::from_millis(1500)),
                ended: Some(Ok(Stop::Done)),
                request_id: Some("r1".to_owned()),
                tokens: Some(Tokens {
                    input: 10,
                    output: 20,
                    // No more than the output.
                    thinking: Some(20),
                    cache_read: 30,
                    cache_write_5m: 25,
                    cache_write_1h: 15,
                }),
                cost: Some(Money(250_000)),
            }
        )]
    );
    // The request is later than its entry.
    assert_eq!(summary.latest, Some(time(7)));
}

#[test]
fn a_request_says_only_what_pi_wrote() {
    let mut pi = assistant(json!([{"type": "text", "text": "ok"}]), "later");
    pi["responseModel"] = json!("");
    pi["usage"] = json!({"input": 0_i32, "cacheWrite1h": 5_i32, "cost": {"total": 0_i32}});
    let (rows, _) = read(&[message("a", None, 1, pi)]);
    let request = requests(&rows).remove(0).1;
    assert_eq!(
        request,
        Reported {
            purpose: "turn".to_owned(),
            provider: "p".to_owned(),
            model: "m".to_owned(),
            answered_by: None,
            effort: None,
            started_at: time(1),
            duration: None,
            ended: None,
            request_id: None,
            tokens: None,
            cost: None,
        }
    );
}

#[test]
fn any_count_alone_makes_tokens() {
    for field in ["input", "output", "cacheRead", "cacheWrite"] {
        let mut pi = assistant(json!([{"type": "text", "text": "ok"}]), "length");
        pi["usage"] = json!({field: 1_i32});
        let (rows, _) = read(&[message("a", None, 1, pi)]);
        let request = requests(&rows).remove(0).1;
        assert!(request.tokens.is_some(), "{field}");
        assert_eq!(request.ended, Some(Ok(Stop::Length)));
    }
}

#[test]
fn a_failed_or_empty_reply_is_only_a_request() {
    let text = json!([{"type": "text", "text": "partial"}]);
    let call = json!([{"type": "toolCall", "id": "c1", "name": "bash", "arguments": {}}]);
    let empty = json!([{"type": "thinking", "thinking": "hm"}]);
    let (rows, summary) = read(&[
        user("a", None, 1, "one"),
        message("b", Some("a"), 2, assistant(text, "error")),
        message("c", Some("b"), 3, assistant(call, "aborted")),
        message("d", Some("c"), 4, assistant(empty, "stop")),
        user("e", Some("d"), 5, "two"),
    ]);
    assert_eq!(
        entries(&rows),
        [(None, 1, said("one")), (Some(0), 5, said("two"))]
    );
    let ends: Vec<End> = requests(&rows)
        .into_iter()
        .map(|(entry, request)| (entry, request.ended))
        .collect();
    let error = ErrorName::parse("error").unwrap();
    assert_eq!(
        ends,
        [
            (None, Some(Err(Failure::Named(error)))),
            (None, Some(Err(Failure::Cancelled))),
            (None, Some(Ok(Stop::Done))),
        ]
    );
    assert_eq!(summary.head, Some(1));
    assert_eq!(summary.left_out, BTreeMap::new());
}

#[test]
fn the_results_of_a_reply_are_one_entry_in_the_order_of_its_calls() {
    let (rows, summary) = read(&[
        calling("a", None, 1, &["c1", "c2", "c3"]),
        result("b", Some("a"), 2, "c3", "three"),
        result("c", Some("b"), 3, "c1", "one"),
        // A second result of a call, and one of no call, change nothing.
        result("d", Some("c"), 4, "c1", "again"),
        result("e", Some("d"), 5, "c9", "stray"),
        user("f", Some("e"), 6, "next"),
    ]);
    let results = json!({"results": [
        answer("c1", "one"),
        interrupted("c2"),
        answer("c3", "three"),
    ]});
    assert_eq!(
        entries(&rows)[1..],
        [(Some(0), 3, results), (Some(1), 6, said("next"))]
    );
    assert_eq!(summary.left_out, left_out(&[("toolResult message", 2)]));
    assert_eq!(summary.head, Some(2));
}

#[test]
fn a_failed_result_is_never_empty() {
    let failed = |id: &str, parent: &str, call: &str, content: Value| {
        message(
            id,
            Some(parent),
            2,
            json!({"role": "toolResult", "toolCallId": call, "content": content, "isError": true}),
        )
    };
    let (rows, _) = read(&[
        calling("a", None, 1, &["c1", "c2"]),
        failed("b", "a", "c1", json!([])),
        failed("c", "b", "c2", json!("why")),
    ]);
    let results = json!({"results": [
        {"call": "c1", "content": [{"text": "(no output)"}], "failed": true},
        {"call": "c2", "content": [{"text": "why"}], "failed": true},
    ]});
    assert_eq!(entries(&rows)[1].2, results);
}

#[test]
fn what_nothing_follows_is_left_as_it_is() {
    // A call without a result at the end is for `resume`.
    let (rows, summary) = read(&[calling("a", None, 1, &["c1"])]);
    assert_eq!(entries(&rows).len(), 1);
    assert_eq!(summary.head, Some(0));

    // With one of two, the results are given, and pi goes on from them.
    let (rows, summary) = read(&[
        calling("a", None, 1, &["c1", "c2"]),
        result("b", Some("a"), 2, "c1", "one"),
    ]);
    let results = json!({"results": [answer("c1", "one"), interrupted("c2")]});
    assert_eq!(entries(&rows)[1], (Some(0), 2, results));
    assert_eq!(summary.head, Some(1));
}

#[test]
fn a_branch_between_two_results_gets_its_own() {
    let (rows, summary) = read(&[
        calling("a", None, 1, &["c1", "c2"]),
        result("b", Some("a"), 2, "c1", "one"),
        result("c", Some("b"), 3, "c2", "two"),
        user("d", Some("b"), 4, "instead"),
    ]);
    let first = json!({"results": [answer("c1", "one"), interrupted("c2")]});
    let both = json!({"results": [answer("c1", "one"), answer("c2", "two")]});
    assert_eq!(
        entries(&rows)[1..],
        [
            (Some(0), 2, first),
            (Some(1), 4, said("instead")),
            (Some(0), 3, both),
        ]
    );
    assert_eq!(summary.head, Some(2));
    assert_eq!(summary.latest, Some(time(4)));
}

#[test]
fn a_branch_before_every_result_gets_a_failed_one() {
    let (rows, summary) = read(&[
        calling("a", None, 1, &["c1"]),
        result("b", Some("a"), 2, "c1", "one"),
        user("c", Some("a"), 3, "without it"),
    ]);
    // What follows the reply and what follows its result each have their own.
    assert_eq!(
        entries(&rows)[1..],
        [
            (Some(0), 3, json!({"results": [interrupted("c1")]})),
            (Some(1), 3, said("without it")),
            (Some(0), 2, json!({"results": [answer("c1", "one")]})),
        ]
    );
    // pi goes on from its last line.
    assert_eq!(summary.head, Some(2));
}

#[test]
fn two_lines_after_the_same_results_share_them() {
    let (rows, _) = read(&[
        calling("a", None, 1, &["c1"]),
        result("b", Some("a"), 2, "c1", "one"),
        user("c", Some("b"), 3, "once"),
        user("d", Some("b"), 4, "again"),
    ]);
    assert_eq!(
        shape(&rows)[1..],
        [
            (Some(0), "results".to_owned()),
            (Some(1), "user".to_owned()),
            (Some(1), "user".to_owned()),
        ]
    );
}

#[test]
fn an_effort_changes_after_the_results_it_waits_for() {
    let level = |id: &str, parent: &str, second: u64, level: &str| {
        line(
            "thinking_level_change",
            id,
            Some(parent),
            second,
            json!({ "thinkingLevel": level }),
        )
    };
    let (rows, summary) = read(&[
        user("a", None, 1, "go"),
        level("b", "a", 2, "low"),
        calling("c", Some("b"), 3, &["c1"]),
        level("d", "c", 4, "medium"),
        result("e", Some("d"), 5, "c1", "one"),
        level("f", "e", 6, "max"),
        level("g", "f", 7, "off"),
        user("h", Some("g"), 8, "on"),
    ]);
    assert_eq!(
        entries(&rows)[1..],
        [
            (Some(0), 2, json!({"effort": "low"})),
            (Some(1), 3, entries(&rows)[2].2.clone()),
            (Some(2), 5, json!({"results": [answer("c1", "one")]})),
            (Some(3), 6, json!({"effort": "max"})),
            (Some(4), 8, said("on")),
        ]
    );
    // `max` was said once the result was there, so it replaced `medium`.
    assert_eq!(summary.left_out, left_out(&[("thinking_level_change", 1)]));
}

#[test]
fn an_effort_between_calls_and_the_end_keeps_the_results() {
    let (rows, summary) = read(&[
        calling("a", None, 1, &["c1"]),
        result("b", Some("a"), 2, "c1", "one"),
        line(
            "thinking_level_change",
            "c",
            Some("b"),
            3,
            json!({"thinkingLevel": "high"}),
        ),
    ]);
    assert_eq!(
        entries(&rows)[1..],
        [
            (Some(0), 2, json!({"results": [answer("c1", "one")]})),
            (Some(1), 3, json!({"effort": "high"})),
        ]
    );
    assert_eq!(summary.head, Some(2));
}

#[test]
fn what_stands_for_earlier_entries_is_kept_with_what_it_cost() {
    let usage = json!({"input": 1_i32});
    let (rows, summary) = read(&[
        user("a", None, 1, "go"),
        line(
            "compaction",
            "b",
            Some("a"),
            2,
            json!({"summary": "so far", "usage": usage}),
        ),
        line(
            "branch_summary",
            "c",
            Some("b"),
            3,
            json!({"summary": "tried", "usage": usage}),
        ),
        line("compaction", "d", Some("c"), 4, json!({"summary": " "})),
        line(
            "branch_summary",
            "e",
            Some("d"),
            5,
            json!({"summary": "", "usage": usage}),
        ),
        user("f", Some("e"), 6, "on"),
    ]);
    assert_eq!(
        entries(&rows)[1..],
        [
            (Some(0), 2, json!({"compaction": {"view": "so far"}})),
            (Some(1), 3, said("tried")),
            (Some(2), 6, said("on")),
        ]
    );
    let asked: Vec<(Option<usize>, String, String, String)> = requests(&rows)
        .into_iter()
        .map(|(entry, request)| (entry, request.purpose, request.provider, request.model))
        .collect();
    let unknown = |purpose: &str| {
        let unknown = "unattributed".to_owned();
        (None, purpose.to_owned(), unknown.clone(), unknown)
    };
    assert_eq!(
        asked,
        [
            unknown("compaction"),
            unknown("branch_summary"),
            unknown("branch_summary"),
        ]
    );
    assert_eq!(
        summary.left_out,
        left_out(&[("compaction", 1), ("branch_summary", 1)])
    );
}

#[test]
fn usage_outside_a_turn_is_a_request() {
    let usage = json!({"input": 0_i32, "cost": {"total": 0.000_002_f64}});
    let mut used = result("c", Some("b"), 3, "c1", "one");
    used["message"]["usage"] = json!({"output": 3_i32});
    used["message"]["timestamp"] = json!((START + 2) * 1000);
    let (rows, summary) = read(&[
        line(
            "usage",
            "a",
            None,
            1,
            json!({"kind": "web search", "provider": "p", "model": "w", "usage": usage}),
        ),
        calling("b", Some("a"), 2, &["c1"]),
        used,
        line(
            "usage",
            "d",
            Some("c"),
            4,
            json!({"provider": "p", "model": "w", "usage": {"input": 1_i32}}),
        ),
        line(
            "usage",
            "e",
            Some("d"),
            5,
            json!({"provider": "p", "model": "w", "usage": {}}),
        ),
        user("f", Some("e"), 6, "on"),
    ]);
    let asked: Vec<(String, String, SystemTime, Option<Money>)> = requests(&rows)
        .into_iter()
        .map(|(_, request)| {
            (
                request.purpose,
                request.model,
                request.started_at,
                request.cost,
            )
        })
        .collect();
    let row = |purpose: &str, model: &str, second: u64, cost: Option<Money>| {
        (purpose.to_owned(), model.to_owned(), time(second), cost)
    };
    assert_eq!(
        asked,
        [
            row("web_search", "w", 1, Some(Money(2))),
            row("turn", "m", 2, None),
            row("tool", "unattributed", 2, None),
            row("usage", "w", 4, None),
        ]
    );
    assert_eq!(summary.head, Some(2));
}

#[test]
fn what_fi_has_nothing_for_is_counted_and_not_part_of_the_tree() {
    let (rows, summary) = read(&[
        user("a", None, 1, "go"),
        line("model_change", "b", Some("a"), 2, json!({})),
        line("model_change", "c", Some("b"), 3, json!({})),
        message(
            "d",
            Some("c"),
            4,
            json!({"role": "bashExecution", "command": "ls"}),
        ),
        line("odd kind", "e", Some("d"), 5, json!({})),
        line("", "f", Some("e"), 6, json!({})),
        reply("g", Some("f"), 7, "done"),
    ]);
    assert_eq!(
        shape(&rows),
        [
            (None, "user".to_owned()),
            (Some(0), "assistant done".to_owned()),
        ]
    );
    assert_eq!(
        summary.left_out,
        left_out(&[
            ("model_change", 2),
            ("bashExecution message", 1),
            ("odd_kind", 1),
            ("unknown", 1),
        ])
    );
}

#[test]
fn a_parent_that_is_missing_makes_a_root() {
    let (rows, summary) = read(&[
        user("a", None, 1, "one"),
        user("b", Some("gone"), 2, "two"),
        user("c", Some("a"), 3, "three"),
    ]);
    assert_eq!(
        entries(&rows),
        [
            (None, 1, said("one")),
            (None, 2, said("two")),
            (Some(0), 3, said("three")),
        ]
    );
    assert_eq!(summary.head, Some(2));
}

#[test]
fn a_broken_line_is_skipped_and_numbered() {
    let mut timeless = user("b", Some("a"), 2, "lost");
    timeless.as_object_mut().unwrap().remove("timestamp");
    let mut odd_time = user("c", Some("a"), 2, "lost");
    odd_time["timestamp"] = json!("now");
    let content = json!({"role": "assistant", "provider": "p", "model": "m"});
    let mut bytes = file(&[user("a", None, 1, "one")]);
    bytes.extend(b"{broken\n\n  \n");
    for line in [
        timeless,
        odd_time,
        message("d", Some("a"), 2, content),
        message("e", Some("a"), 2, json!({"role": "user"})),
        message("f", Some("a"), 2, json!({})),
        user("g", Some("a"), 3, "two"),
    ] {
        bytes.extend(format!("{line}\n").into_bytes());
    }
    // A last line that is cut off.
    bytes.extend(br#"{"type":"mess"#);
    let (rows, summary) = read_bytes(bytes);
    assert_eq!(
        entries(&rows),
        [(None, 1, said("one")), (Some(0), 3, said("two"))]
    );
    assert_eq!(summary.broken, [3, 6, 7, 8, 9, 10, 12]);
}

#[test]
fn the_ids_of_calls_are_words_that_no_other_call_has() {
    let long = "x".repeat(70);
    let calls = json!([
        {"type": "toolCall", "id": "c.1", "name": "", "arguments": "text"},
        {"type": "toolCall", "id": "c?1", "name": "a b"},
        {"type": "toolCall", "id": "", "name": "n", "arguments": {}},
        {"type": "toolCall", "id": long, "name": long, "arguments": {}},
        {"type": "toolCall", "id": long, "name": "n", "arguments": {}},
    ]);
    let (rows, _) = read(&[
        message("a", None, 1, assistant(calls, "toolUse")),
        result("b", Some("a"), 2, "c?1", "second"),
        calling("c", Some("b"), 3, &["c.1"]),
    ]);
    let all = entries(&rows);
    let parts = |entry: &Value| -> Vec<(String, String, Value)> {
        entry
            .pointer("/assistant/parts")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|part| {
                let text = |key: &str| part["call"][key].as_str().unwrap().to_owned();
                (text("id"), text("name"), part["call"]["input"].clone())
            })
            .collect()
    };
    let call = |id: &str, name: &str| (id.to_owned(), name.to_owned(), json!({}));
    let cut = "x".repeat(64);
    let again = format!("{}_2", "x".repeat(62));
    assert_eq!(
        parts(&all[0].2),
        [
            call("c_1", "tool"),
            call("c_1_2", "a_b"),
            call("call", "n"),
            call(&cut, &cut),
            call(&again, "n"),
        ]
    );
    assert_eq!(all[1].2["results"][1], answer("c_1_2", "second"));
    assert_eq!(parts(&all[2].2), [call("c_1_3", "bash")]);
}

#[test]
fn a_row_that_is_not_taken_ends_the_reading() {
    let used = json!({"provider": "p", "model": "m", "usage": {"input": 1_i32}});
    let bytes = file(&[
        calling("a", None, 1, &["c1"]),
        result("b", Some("a"), 2, "c1", "one"),
        user("c", Some("b"), 3, "on"),
        line("usage", "d", Some("c"), 4, used),
    ]);
    let (rows, _) = read_bytes(bytes.clone());
    for refused in 0..rows.len() {
        let mut session = Session::open(Cursor::new(bytes.clone())).unwrap();
        let mut taken = 0;
        let error = session
            .read(|_| {
                if taken == refused {
                    return Err("no");
                }
                taken += 1;
                Ok(())
            })
            .unwrap_err();
        assert!(matches!(error, ReadError::Emit("no")), "{error:?}");
        assert_eq!(taken, refused);
    }
}

#[test]
fn a_session_is_read_again_from_its_start() {
    let bytes = file(&[user("a", None, 1, "one"), reply("b", Some("a"), 2, "two")]);
    let mut session = Session::open(Cursor::new(bytes)).unwrap();
    let mut twice: Vec<Summary> = Vec::new();
    for _ in 0_i32..2_i32 {
        twice.push(session.read(|_| Ok::<(), Infallible>(())).unwrap());
    }
    assert_eq!(twice[0], twice[1]);
    assert_eq!(twice[0].head, Some(1));
}

/// A file that fails once `good` bytes were read.
#[derive(Debug)]
struct Failing {
    bytes: Cursor<Vec<u8>>,
    good: u64,
}

impl Read for Failing {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("lines are read through the buffer"))
    }
}

impl BufRead for Failing {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.bytes.position() >= self.good {
            return Err(io::Error::other("gone"));
        }
        self.bytes.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.bytes.consume(amount);
    }
}

impl Seek for Failing {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(to)
    }
}

#[test]
fn a_file_that_cannot_be_read_is_an_error() {
    let bytes = file(&[user("a", None, 1, "one")]);
    let first = u64::try_from(head().to_string().len()).unwrap() + 1;
    let gone = Failing {
        bytes: Cursor::new(bytes.clone()),
        good: 0,
    };
    let error = Session::open(gone).unwrap_err();
    assert!(matches!(error, PiError::Read(_)), "{error}");

    let cut = Failing {
        bytes: Cursor::new(bytes),
        good: first,
    };
    let mut session = Session::open(cut).unwrap();
    let error = session.read(|_| Ok::<(), Infallible>(())).unwrap_err();
    assert!(matches!(error, ReadError::Read(_)), "{error}");
}
