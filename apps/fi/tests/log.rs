// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the log says of prompts answered with a real toolbox, and what it leaves out. It is a
//! test binary of its own, and one test, since a process has one log.
#![expect(
    clippy::unwrap_used,
    reason = "the helpers of a test fail by a panic, as its body does"
)]

use std::{
    collections::VecDeque,
    env, fs, future,
    path::Path,
    process,
    sync::{Arc, Mutex},
    time::Duration,
};

use fi::log::{Level, Log};
use fi_core::{
    Call, CallId, Effort, Events, Outcome, Part, Provider, ProviderId, Request, Stop, Turn, Usage,
};
use fi_extension::Extensions;
use fi_runtime::{Extended, Limits, NewSession, Queue, Toolbox, Trust, User, Workspace};
use fi_store::Store;
use serde_json::{Value, json, value::RawValue};
use tokio::sync::{mpsc, watch};

/// What must never be logged.
const MARKER: &str = "zebra-4711";

/// An error that quotes the request, as one of an API may.
#[derive(Debug, thiserror::Error)]
#[error("{MARKER}")]
struct Quoting;

/// Gives its turns in order, then fails.
struct Script(Mutex<VecDeque<Turn>>);

impl Provider for Script {
    type Error = Quoting;

    fn id(&self) -> ProviderId {
        ProviderId::new("script")
    }

    fn model(&self) -> &'static str {
        "m"
    }

    fn turn(
        &self,
        _: Request<'_>,
        _: &Events,
    ) -> impl Future<Output = Result<Turn, Quoting>> + Send {
        future::ready(self.0.lock().unwrap().pop_front().ok_or(Quoting))
    }
}

fn raw(json: &str) -> Box<RawValue> {
    RawValue::from_string(json.to_owned()).unwrap()
}

/// A turn that uses `scale` times 1, 2, 3 and 4 tokens.
fn turn(scale: u64, stop: Stop, part: Part) -> Turn {
    Turn {
        parts: vec![part],
        native: raw("{}"),
        stop,
        usage: Usage {
            input: scale,
            output: 2 * scale,
            cache_read: 3 * scale,
            cache_write: 4 * scale,
            fast: false,
        },
    }
}

fn call(name: &str, input: &str) -> Part {
    Part::Call(Call {
        id: CallId::new("c"),
        name: name.to_owned(),
        input: raw(input),
    })
}

/// The lines of spans that ended, as `span` with its fields.
fn closed<'a>(lines: &'a [Value], name: &str) -> Vec<&'a Value> {
    lines
        .iter()
        .filter(|line| {
            line.get("message")
                .is_some_and(|message| message == "close")
                && line.pointer("/span/name").is_some_and(|span| span == name)
        })
        .collect()
}

/// The lines of a metric with these labels.
fn measured<'a>(lines: &'a [Value], metric: &str, labels: &str) -> Vec<&'a Value> {
    lines
        .iter()
        .filter(|line| {
            line["message"] == "metric" && line["metric"] == metric && line["labels"] == labels
        })
        .collect()
}

/// Answers two prompts, the second by a failing provider, and gives their sessions.
async fn answer_two_prompts(log: &Log, scratch: &Path, cwd: &Path) -> Vec<i64> {
    let command = json!({ "command": format!("'{MARKER}'") }).to_string();
    let prompts = [
        vec![
            turn(1, Stop::Tools, call("nu", &command)),
            turn(10, Stop::Done, Part::Text(MARKER.to_owned())),
        ],
        vec![turn(100, Stop::Tools, call(MARKER, "{}"))],
    ];
    let mut sessions: Vec<i64> = Vec::new();
    for turns in prompts {
        let store = Store::open(&scratch.join("data")).unwrap();
        let specs = fi_runtime::tools(&Extensions::default()).unwrap().specs;
        let user = scratch.join("config");
        let path = [("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
        let workspace = Workspace::new(cwd, path);
        let new = NewSession {
            workspace: &workspace,
            user: &user,
            skills: &[],
            trust: &Trust::default(),
            specs: &specs,
            effort: Effort::High,
            call: None,
        };
        let extensions = Arc::new(Extensions::default());
        let (mut session, _) = fi_runtime::start(store, new, &extensions).await.unwrap();
        sessions.push(session.id());
        let shared = Arc::clone(&extensions);
        let tools =
            Toolbox::new(&session, Path::new("fi"), workspace, shared, false, true).unwrap();
        let (events, _shown) = mpsc::unbounded_channel();
        let (_cancel, cancelled) = watch::channel(false);
        // Below the first turn of each prompt, so that each compacts.
        let limits = Limits {
            turns: 9,
            limit: 5,
            idle_limit: 5,
            cache_lifetime: Duration::ZERO,
        };
        let ended = fi_runtime::prompt(
            &Script(Mutex::new(turns.into())),
            &Extended {
                tools: &tools,
                extensions: &extensions,
            },
            &mut session,
            Some(MARKER.to_owned().into()),
            limits,
            User {
                events: &events,
                cancel: &cancelled,
                queue: &Queue::default(),
            },
        )
        .await;
        log.write_metrics();
        assert_eq!(matches!(ended, Ok(Outcome::Done)), sessions.len() == 1);
    }
    sessions
}

/// Each prompt has its own metrics, and none that did not change.
fn check_metrics(lines: &[Value], tool_bytes: &Value) {
    for (kind, values) in [
        ("input", [11, 100]),
        ("output", [22, 200]),
        ("cache_read", [33, 300]),
        ("cache_write", [44, 400]),
    ] {
        let labels = format!("model=m kind={kind} purpose=turn");
        let counted: Vec<Option<u64>> = measured(lines, "fi_tokens_total", &labels)
            .iter()
            .map(|line| line["value"].as_u64())
            .collect();
        assert_eq!(counted, values.map(Some), "{kind}");
    }
    for (metric, labels, field, values) in [
        ("fi_turn_seconds", "model=m", "count", &[2, 2][..]),
        ("fi_tool_calls_total", "tool=nu failed=false", "value", &[1]),
        (
            "fi_tool_calls_total",
            "tool=unknown failed=true",
            "value",
            &[1],
        ),
        ("fi_tool_seconds", "tool=nu", "count", &[1]),
        ("fi_tool_output_bytes", "tool=nu", "count", &[1]),
        ("fi_compactions_total", "method=vcc", "value", &[1, 1]),
    ] {
        let counted: Vec<u64> = measured(lines, metric, labels)
            .iter()
            .filter_map(|line| line[field].as_u64())
            .collect();
        assert_eq!(counted, values, "{metric} {labels}");
    }
    let bytes: Vec<Option<f64>> = measured(lines, "fi_tool_output_bytes", "tool=nu")
        .iter()
        .map(|line| line["sum"].as_f64())
        .collect();
    assert_eq!(bytes, [tool_bytes.as_f64()]);
}

#[tokio::test]
async fn the_log_says_what_a_prompt_did_and_none_of_its_text() {
    let scratch = env::temp_dir().join(format!("fi-log-{}", process::id()));
    drop(fs::remove_dir_all(&scratch));
    let cwd = scratch.join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    let logs = scratch.join("state/log");
    let log = fi::log::start(&logs, Level::Trace).unwrap();

    let sessions = answer_two_prompts(&log, &scratch, &cwd).await;

    let files: Vec<String> = fs::read_dir(&logs)
        .unwrap()
        .map(|file| fs::read_to_string(file.unwrap().path()).unwrap())
        .collect();
    let text = files.concat();
    assert!(!text.contains(MARKER), "{text}");
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    // Each span ends once, inside the prompt that names its session.
    for (name, count) in [("prompt", 2), ("turn", 4), ("tool", 2)] {
        assert_eq!(closed(&lines, name).len(), count, "{name}: {text}");
    }
    let [first, second] = sessions[..] else {
        panic!("not two sessions");
    };
    let of = |line: &Value| line["spans"][0]["session"].clone();
    let turns = closed(&lines, "turn");
    assert_eq!(
        turns.iter().map(|line| of(line)).collect::<Vec<_>>(),
        [first, first, second, second]
    );
    let tools = closed(&lines, "tool");
    assert_eq!(
        tools.iter().map(|line| of(line)).collect::<Vec<_>>(),
        [first, second]
    );
    let prompts = closed(&lines, "prompt");
    assert_eq!(prompts[0]["span"]["session"], first);
    assert_eq!(prompts[0]["span"]["outcome"], "Done");
    assert_eq!(prompts[1]["span"]["session"], second);
    assert_eq!(prompts[1]["span"]["outcome"], "Failed");

    for (field, sum) in [
        ("input", 111),
        ("output", 222),
        ("cache_read", 333),
        ("cache_write", 444),
    ] {
        let logged: u64 = turns
            .iter()
            .filter_map(|line| line["span"][field].as_u64())
            .sum();
        assert_eq!(logged, sum, "{field}");
    }
    assert_eq!(turns[0]["span"]["model"], "m");
    assert_eq!(turns[0]["span"]["stop"], "Tools");
    assert_eq!(turns[0]["span"]["failed"], false);
    assert_eq!(turns[3]["span"]["failed"], true);

    assert_eq!(tools[0]["span"]["tool"], "nu");
    assert_eq!(tools[0]["span"]["failed"], false);
    // The output of the command is the marker.
    assert!(tools[0]["span"]["bytes"].as_u64() >= u64::try_from(MARKER.len()).ok());
    assert_eq!(tools[1]["span"]["tool"], "unknown");
    assert_eq!(tools[1]["span"]["failed"], true);

    check_metrics(&lines, &tools[0]["span"]["bytes"]);

    let compactions = closed(&lines, "compaction");
    assert_eq!(
        compactions.iter().map(|line| of(line)).collect::<Vec<_>>(),
        [first, second]
    );
    assert_eq!(compactions[0]["span"]["method"], "vcc");
    assert_eq!(compactions[0]["span"]["tokens"], 10_u64);
    // The effort, the message, the response and its result.
    assert_eq!(compactions[0]["span"]["entries"], 4_u64);
    assert!(compactions[0]["span"]["bytes"].as_u64() > Some(0));

    let stored: Vec<&Value> = lines
        .iter()
        .filter(|line| line["message"] == "stored" && of(line) == first)
        .collect();
    let kinds: Vec<&str> = stored
        .iter()
        .filter_map(|line| line["kind"].as_str())
        .collect();
    assert_eq!(
        kinds,
        [
            "user",
            "assistant",
            "results",
            "compaction",
            "effort",
            "assistant"
        ]
    );
    assert!(stored.iter().all(|line| line["entry"].is_i64()));

    fs::remove_dir_all(&scratch).unwrap();
}
