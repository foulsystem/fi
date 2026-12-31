// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the tools learn of files, live and from the entries, and what they say of it.

use std::{fs, future, path::Path, sync::Arc, time::Duration};

use fi_core::{
    Call, CallId, Compaction, Content, Effect, Effort, Entry, Journal as _, Lines, Part, Stop,
    ToolOutput, ToolResult, Tools,
};
use fi_extension::{Extension, Extensions, hook};
use fi_store::{Session, Store};
use fi_tools::Shown;
use proptest::prelude::*;
use serde_json::{Value, json};
use tokio::{
    runtime,
    sync::{mpsc, watch},
};

use super::{PATH, Scratch, Script, call, turn};
use crate::{Extended, Limits, NewSession, Queue, User, Workspace, toolbox::Toolbox};

/// What the model has seen, as `tools` hold it.
pub(super) fn shown(tools: &Toolbox) -> Shown {
    tools.files().shown.clone()
}

pub(super) fn texts(content: &[Content]) -> Vec<&str> {
    content
        .iter()
        .map(|content| match *content {
            Content::Text(ref text) => text.as_str(),
            Content::Media { .. } => panic!("not a text"),
        })
        .collect()
}

/// Runs a call as the loop does.
async fn run(tools: &Toolbox, name: &str, input: Value) -> ToolOutput {
    let call = call("c", name, &input.to_string());
    let (_sender, cancel) = watch::channel(false);
    let output = tools.run(&call, &cancel).await;
    tools.seen(&call, &output);
    output
}

/// `count` lines that are all different.
fn numbered(count: usize) -> String {
    let lines: Vec<String> = (1..=count)
        .map(|number| format!("line number {number}\n"))
        .collect();
    lines.concat()
}

#[tokio::test]
async fn a_command_says_once_which_files_it_changed() {
    let scratch = Scratch::new("notes");
    let tools = scratch.tools();
    run(&tools, "write", json!({"path": "a", "content": "one\n"})).await;
    let appended = run(&tools, "nu", json!({"command": "'two' | save --append a"})).await;
    assert_eq!(
        texts(&appended.content),
        ["(no output)", "a changed: lines 1-2 of 2", "one\ntwo"]
    );
    // The same content, written again: the file is touched and has not changed.
    let rewrite = json!({"command": "\"one\\ntwo\" | save -f a"});
    for _ in 0..2_u8 {
        let again = run(&tools, "nu", rewrite.clone()).await;
        assert_eq!(texts(&again.content), ["(no output)"]);
    }
    let edits = json!([{"old": "two", "new": "2"}]);
    run(&tools, "edit", json!({"path": "a", "edits": edits})).await;
    let after = run(&tools, "nu", json!({"command": "1"})).await;
    assert_eq!(texts(&after.content), ["1\n"]);

    // An append too long to be told: only the name, and the file has to be read.
    let command = json!({"command": "('' | fill -c x -w 3000) | save --append a"});
    let long = run(&tools, "nu", command).await;
    assert_eq!(texts(&long.content), ["(no output)", "a changed"]);
    let write = json!({"path": "a", "content": "mine\n"});
    assert!(run(&tools, "write", write).await.failed);
}

#[tokio::test]
async fn an_edit_and_a_write_say_the_lines_they_changed() {
    let scratch = Scratch::new("lines");
    let tools = scratch.tools();
    let changed = |added, removed| Effect::Changed(Lines { added, removed });
    let write = json!({"path": "a", "content": "one\ntwo\n"});
    assert_eq!(run(&tools, "write", write).await.effect, changed(2, 0));
    let edits = json!([{"old": "two", "new": "2\n3"}]);
    let edit = json!({"path": "a", "edits": edits});
    assert_eq!(run(&tools, "edit", edit).await.effect, changed(2, 1));
    let read = run(&tools, "read", json!({"path": "a"})).await;
    assert_eq!(read.effect, Effect::Ran);
    // A tool that failed ran all the same.
    let missing = run(&tools, "read", json!({"path": "b"})).await;
    assert_eq!((missing.failed, missing.effect), (true, Effect::Ran));
}

#[tokio::test]
async fn a_write_over_a_change_the_model_has_not_seen_is_refused() {
    let scratch = Scratch::new("refused");
    let tools = scratch.tools();
    let path = scratch.0.join("cwd/a");
    let write = json!({"path": "a", "content": "mine\n"});
    run(&tools, "write", json!({"path": "a", "content": "one\n"})).await;

    // A short change comes with its text: the same write then passes.
    fs::write(&path, "theirs\n").unwrap();
    let refused = run(&tools, "write", write.clone()).await;
    assert!(refused.failed);
    assert_eq!(
        texts(&refused.content),
        [
            "not written: the file changed since it was last seen. \
             The change is below: the same call now replaces the file.",
            "a changed: lines 1-1 of 1",
            "theirs\n"
        ]
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "theirs\n");
    assert!(!run(&tools, "write", write.clone()).await.failed);

    // A long one is only named: the file has to be read.
    let long = format!("mine\n{}\n", "x".repeat(3000));
    fs::write(&path, &long).unwrap();
    for _ in 0..2_u8 {
        let refused = run(&tools, "write", write.clone()).await;
        assert_eq!(
            texts(&refused.content),
            [
                "not written: the file changed since it was last seen. Read all of it before you write it.",
                "a changed"
            ]
        );
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), long);
    run(&tools, "read", json!({"path": "a"})).await;
    assert!(!run(&tools, "write", write).await.failed);

    // A file never seen is written.
    fs::write(scratch.0.join("cwd/b"), "old\n").unwrap();
    let written = run(&tools, "write", json!({"path": "b", "content": "new\n"})).await;
    assert!(!written.failed);
}

#[tokio::test]
async fn a_known_file_that_became_an_image_is_written_once_read() {
    let scratch = Scratch::new("image");
    let tools = scratch.tools();
    let write = json!({"path": "a", "content": "mine\n"});
    run(&tools, "write", write.clone()).await;
    fs::write(scratch.0.join("cwd/a"), b"GIF89a\x01\0\x01\0\0\0\0").unwrap();
    assert!(run(&tools, "write", write.clone()).await.failed);
    assert!(!run(&tools, "read", json!({"path": "a"})).await.failed);
    assert!(!run(&tools, "write", write).await.failed);
}

#[tokio::test]
async fn without_skip_shown_a_read_gives_everything_and_the_rest_stays() {
    let scratch = Scratch::new("skip-off");
    let cwd = scratch.0.join("cwd");
    let env = [("PATH".to_owned(), PATH.to_owned())];
    let (session, fi) = (scratch.session(), Path::new("fi"));
    let workspace = Workspace::new(&cwd, env);
    let tools = Toolbox::new(&session, fi, workspace, Arc::default(), false, false).unwrap();
    fs::write(cwd.join("a"), numbered(20)).unwrap();
    for _ in 0..3_u8 {
        let read = run(&tools, "read", json!({"path": "a"})).await;
        assert_eq!(
            texts(&read.content),
            ["lines 1-20 of 20", numbered(20).as_str()]
        );
    }
    let command = json!({"command": "'last' | save --append a"});
    let appended = run(&tools, "nu", command).await;
    assert_eq!(
        texts(&appended.content),
        [
            "(no output)",
            "a changed: lines 1-21 of 21",
            format!("{}last", numbered(20)).as_str()
        ]
    );
    fs::write(cwd.join("a"), "theirs\n").unwrap();
    let written = run(&tools, "write", json!({"path": "a", "content": "mine\n"})).await;
    assert!(written.failed);
}

pub(super) fn answered(call: &Call, content: &[&str], failed: bool) -> [Entry; 2] {
    let content = content
        .iter()
        .map(|&text| Content::Text(text.to_owned()))
        .collect();
    let result = ToolResult {
        call: CallId::new(call.id.as_str()),
        content,
        failed,
    };
    let turn = turn(Stop::Tools, vec![Part::Call(call.clone())]);
    [
        Entry::Assistant {
            parts: turn.parts,
            origin: fi_core::Origin {
                provider: fi_core::ProviderId::new("script"),
                model: "m".to_owned(),
            },
            native: turn.native,
            usage: turn.usage,
        },
        Entry::Results(vec![result]),
    ]
}

#[tokio::test]
async fn failed_calls_count_only_for_notes_and_a_compaction_forgets_all() {
    let scratch = Scratch::new("restore");
    let tools = scratch.tools();
    let path = scratch.0.join("cwd/a");
    let read = call("r", "read", r#"{"path":"a"}"#);
    let command = call("n", "nu", r#"{"command":"^false"}"#);
    let mut entries: Vec<Entry> = answered(&read, &["lines 1-1 of 1", "one\n"], true).into();
    tools.restore(&entries);
    assert_eq!(shown(&tools), Shown::default());

    entries.extend(answered(&read, &["lines 1-1 of 1", "one\n"], false));
    entries.extend(answered(
        &command,
        &["failed", "a changed: lines 1-1 of 1", "two\n"],
        true,
    ));
    tools.restore(&entries);
    let mut expected = Shown::default();
    expected.saw(&path, None, None, "lines 1-1 of 1", "two\n");
    assert_eq!(shown(&tools), expected);

    entries.push(Entry::Compaction(Compaction::View("view".to_owned())));
    tools.restore(&entries);
    assert_eq!(shown(&tools), Shown::default());
}

/// A session in `scratch`, and tools for it whose calls go through `extensions`.
pub(super) async fn session(scratch: &Scratch, extensions: &Arc<Extensions>) -> (Session, Toolbox) {
    let cwd = scratch.0.join("cwd");
    let specs = crate::tools(&Extensions::default()).unwrap().specs;
    let store = Store::open(&scratch.0.join("data")).unwrap();
    let user = scratch.0.join("user");
    let workspace = Workspace::new(&cwd, [("PATH".to_owned(), PATH.to_owned())]);
    let new = NewSession {
        workspace: &workspace,
        user: &user,
        skills: &[],
        trust: &crate::Trust::default(),
        specs: &specs,
        effort: Effort::High,
        call: None,
    };
    let (session, _) = crate::start(store, new, extensions).await.unwrap();
    let (fi, shared) = (Path::new("fi"), Arc::clone(extensions));
    let tools = Toolbox::new(&session, fi, workspace, shared, false, true).unwrap();
    (session, tools)
}

/// Prompts, and the model makes `calls`, two a turn.
async fn prompt(session: &mut Session, tools: &Extended<'_, Toolbox>, calls: Vec<Call>) {
    let mut turns = Vec::new();
    let mut calls = calls.into_iter().map(Part::Call).peekable();
    while calls.peek().is_some() {
        turns.push(turn(Stop::Tools, calls.by_ref().take(2).collect()));
    }
    turns.push(turn(Stop::Done, vec![Part::Text("done".to_owned())]));
    let provider = Script(std::sync::Mutex::new(turns.into()));
    let (events, _shown) = mpsc::unbounded_channel();
    let (_sender, cancel) = watch::channel(false);
    let limits = Limits {
        turns: 99,
        limit: u64::MAX,
        idle_limit: u64::MAX,
        cache_lifetime: Duration::ZERO,
    };
    crate::prompt(
        &provider,
        tools,
        session,
        Some("go".to_owned().into()),
        limits,
        User {
            events: &events,
            cancel: &cancel,
            queue: &Queue::default(),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_prompt_carries_the_notes_after_the_text_which_alone_goes_to_the_hook() {
    let scratch = Scratch::new("prompt-notes");
    let extensions = Arc::new(Extensions(vec![Extension {
        input: hook(|text: String| future::ready(format!("{text}!"))),
        ..Extension::default()
    }]));
    let (mut session, tools) = session(&scratch, &extensions).await;
    let extended = Extended {
        tools: &tools,
        extensions: &extensions,
    };
    let write = call("w", "write", r#"{"path":"a","content":"one\n"}"#);
    prompt(&mut session, &extended, vec![write]).await;
    fs::write(scratch.0.join("cwd/a"), "two\n").unwrap();
    prompt(&mut session, &extended, Vec::new()).await;
    let entries = session.context().unwrap();
    let prompts: Vec<Vec<&str>> = entries
        .iter()
        .filter_map(|entry| match *entry {
            Entry::User(ref content) => Some(texts(content)),
            Entry::Assistant { .. }
            | Entry::Results(_)
            | Entry::Effort(_)
            | Entry::Compaction(_)
            | Entry::Report(_) => None,
        })
        .collect();
    assert_eq!(
        prompts,
        [
            vec!["go!"],
            vec!["go!", "a changed: lines 1-1 of 1", "two\n"]
        ]
    );
}

/// What happens in a session, to files `a` and `b`. A call of `c` is changed into one of `b`.
#[derive(Clone, Debug)]
enum Step {
    Read {
        path: &'static str,
        offset: Option<u8>,
        limit: Option<u8>,
    },
    Write {
        path: &'static str,
        content: String,
    },
    Edit {
        path: &'static str,
        old: String,
        new: String,
    },
    /// A command that changes the file.
    Save {
        path: &'static str,
        content: String,
    },
}

impl Step {
    fn call(&self, id: usize) -> Call {
        let (name, input) = match *self {
            Self::Read {
                path,
                offset,
                limit,
            } => {
                let mut input = json!({ "path": path });
                for (key, value) in [("offset", offset), ("limit", limit)] {
                    if let (Some(value), Some(input)) = (value, input.as_object_mut()) {
                        input.insert(key.to_owned(), value.into());
                    }
                }
                ("read", input)
            }
            Self::Write { path, ref content } => {
                ("write", json!({"path": path, "content": content}))
            }
            Self::Edit {
                path,
                ref old,
                ref new,
            } => (
                "edit",
                json!({"path": path, "edits": [{"old": old, "new": new}]}),
            ),
            // A JSON string is a Nushell string, for text like this.
            Self::Save { path, ref content } => {
                let content = Value::from(content.as_str());
                (
                    "nu",
                    json!({ "command": format!("{content} | save -f {path}") }),
                )
            }
        };
        call(&id.to_string(), name, &input.to_string())
    }
}

fn content() -> impl Strategy<Value = String> {
    let line = prop_oneof![
        4 => (0..20_u8).prop_map(|number| format!("line number {number}\n")),
        1 => Just("}\r\n".to_owned()),
        1 => Just("a changed: lines 1-1 of 1\n".to_owned()),
    ];
    prop::collection::vec(line, 0..15).prop_map(|lines| lines.concat())
}

fn step() -> impl Strategy<Value = Step> {
    let path = prop_oneof![Just("a"), Just("b"), Just("c")];
    let range = (prop::option::of(1..12_u8), prop::option::of(1..12_u8));
    prop_oneof![
        5 => (path.clone(), range).prop_map(|(path, (offset, limit))| Step::Read {
            path,
            offset,
            limit,
        }),
        1 => (path.clone(), content()).prop_map(|(path, content)| Step::Write { path, content }),
        2 => (path.clone(), 0..20_u8, content()).prop_map(|(path, number, new)| Step::Edit {
            path,
            old: format!("number {number}\n"),
            new,
        }),
        2 => (path, content()).prop_map(|(path, content)| Step::Save { path, content }),
    ]
}

/// Changes the path of a call of `c`, and the text some reads give.
fn changing() -> Extension {
    Extension {
        tool_call: hook(|mut call: Call| async move {
            let input = call.input.get().replace(r#""path":"c""#, r#""path":"b""#);
            call.input = serde_json::value::RawValue::from_string(input).unwrap();
            Ok(call)
        }),
        tool_result: hook(|(call, mut output): (Call, ToolOutput)| async move {
            if call.name == "read"
                && let [_, Content::Text(ref mut text)] = output.content[..]
            {
                // As many lines, or one too many.
                *text = text.replace("number 3\n", "number three\n");
                if text.ends_with("number 7\n") {
                    text.push_str("more\n");
                }
            }
            output
        }),
        ..Extension::default()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn the_state_from_the_entries_is_the_live_one(
        prompts in prop::collection::vec(
            (prop::option::of((prop_oneof![Just("a"), Just("b")], content())),
             prop::collection::vec(step(), 0..8)),
            1..4,
        ),
    ) {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let scratch = Scratch::new("live-restored");
            let extensions = Arc::new(Extensions(vec![changing()]));
            let (mut session, tools) = session(&scratch, &extensions).await;
            let extended = Extended {
                tools: &tools,
                extensions: &extensions,
            };
            let restored = scratch.tools();
            let mut id = 0_usize;
            for (outside, steps) in prompts {
                if let Some((path, content)) = outside {
                    fs::write(scratch.0.join("cwd").join(path), content).unwrap();
                }
                let calls = steps
                    .iter()
                    .map(|step| {
                        id += 1;
                        step.call(id)
                    })
                    .collect();
                prompt(&mut session, &extended, calls).await;
                restored.restore(&session.context().unwrap());
                prop_assert_eq!(shown(&restored), shown(&tools));
            }
            Ok(())
        })?;
    }
}
