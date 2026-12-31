// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    collections::VecDeque,
    convert::Infallible,
    env, fs,
    fs::File,
    future,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{self, Command},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use fi_core::{
    Call, CallId, Cancel, Content, Effect, Effort, Entry, Events, Journal, Outcome, Part, Provider,
    ProviderId, Request, Stop, ToolResult, Tools, Turn, Usage,
};
use fi_extension::{Extension, Extensions, hook};
use fi_store::{Places, Session, Store};
use serde_json::{Value, json, value::RawValue};
use tokio::{
    sync::{mpsc, watch},
    time,
};

use super::{Toolbox, overflows};
use crate::{Extended, Limits, NewSession, Queue, User, Workspace};

mod commits;
mod provided;
mod review;
mod shown;
mod user;

/// Where the tools of these tests look for programs.
const PATH: &str = "/usr/bin:/bin";

/// A directory with a working directory, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("fi-runtime-{}-{name}", process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(path.join("cwd")).unwrap();
        Self(path)
    }

    /// A toolbox without extensions.
    fn tools(&self) -> Toolbox {
        self.extended(Extension::default())
    }

    fn extended(&self, extension: Extension) -> Toolbox {
        let env = [("PATH".to_owned(), PATH.to_owned())];
        let extensions = Arc::new(Extensions(vec![extension]));
        let (session, fi, cwd) = (self.session(), Path::new("fi"), self.0.join("cwd"));
        let workspace = Workspace::new(&cwd, env);
        Toolbox::new(&session, fi, workspace, extensions, false, true).unwrap()
    }

    /// A new session in it.
    fn session(&self) -> Session {
        let store = Store::open(&self.0.join("data")).unwrap();
        let places = Places::default();
        store
            .create(&self.0.join("cwd"), "system", &[], &places)
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn call(id: &str, name: &str, input: &str) -> Call {
    Call {
        id: CallId::new(id),
        name: name.to_owned(),
        input: RawValue::from_string(input.to_owned()).unwrap(),
    }
}

/// The text of a call, and whether it failed.
async fn answer(tools: &Toolbox, call: &Call, cancel: &Cancel) -> (bool, String) {
    let output = tools.run(call, cancel).await;
    let [Content::Text(ref text)] = output.content[..] else {
        panic!("not one text: {:?}", output.content);
    };
    (output.failed, text.clone())
}

/// What `command` gives when nobody cancels.
async fn nu(tools: &Toolbox, command: &str) -> (bool, String) {
    let (_sender, cancel) = watch::channel(false);
    let input = json!({ "command": command }).to_string();
    answer(tools, &call("c", "nu", &input), &cancel).await
}

fn running(what: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", what])
        .output()
        .unwrap()
        .status
        .success()
}

/// Gives its turns in order.
struct Script(Mutex<VecDeque<Turn>>);

impl Provider for Script {
    type Error = Infallible;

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
    ) -> impl Future<Output = Result<Turn, Infallible>> + Send {
        future::ready(Ok(self.0.lock().unwrap().pop_front().unwrap()))
    }
}

fn turn(stop: Stop, parts: Vec<Part>) -> Turn {
    Turn {
        parts,
        native: RawValue::from_string("{}".to_owned()).unwrap(),
        stop,
        usage: Usage::default(),
    }
}

#[tokio::test]
async fn a_prompt_runs_nu_and_keeps_its_variables() {
    let scratch = Scratch::new("prompt");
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
    };
    let extensions = Arc::new(Extensions::default());
    let (mut session, _) = crate::start(store, new, &extensions).await.unwrap();
    let tools = Toolbox::new(
        &session,
        Path::new("fi"),
        workspace.clone(),
        Arc::clone(&extensions),
        false,
        true,
    )
    .unwrap();
    let names: Vec<&str> = tools
        .specs()
        .iter()
        .map(|spec| spec.name.as_str())
        .collect();
    assert_eq!(names, ["nu", "read", "edit", "write"]);
    assert_eq!(
        session.preamble().tools[0].input.get(),
        specs[0].input.get()
    );
    let nu = |id: &str, command: &str| {
        let input = json!({ "command": command }).to_string();
        turn(Stop::Tools, vec![Part::Call(call(id, "nu", &input))])
    };
    let provider = Script(Mutex::new(
        [
            nu("a", "let x = 41; 'set'"),
            nu("b", "$x + 1"),
            turn(Stop::Done, vec![Part::Text("done".to_owned())]),
        ]
        .into(),
    ));
    let (events, _shown) = mpsc::unbounded_channel();
    let (_sender, cancel) = watch::channel(false);
    let limits = Limits {
        turns: 9,
        limit: u64::MAX,
        idle_limit: u64::MAX,
        cache_lifetime: Duration::ZERO,
    };
    let outcome = crate::prompt(
        &provider,
        &Extended {
            tools: &tools,
            extensions: &extensions,
        },
        &mut session,
        Some("hi".to_owned().into()),
        limits,
        User {
            events: &events,
            cancel: &cancel,
            queue: &Queue::default(),
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Done);
    let entries = session.context().unwrap();
    let [
        Entry::Effort(Effort::High),
        Entry::User(_),
        Entry::Assistant { .. },
        Entry::Results(ref first),
        Entry::Assistant { .. },
        Entry::Results(ref second),
        Entry::Assistant { .. },
    ] = entries[..]
    else {
        panic!("unexpected entries: {entries:?}");
    };
    let line = |result: &ToolResult| {
        let [Content::Text(ref text)] = result.content[..] else {
            panic!("not one text: {:?}", result.content);
        };
        format!("{} {} {text:?}", result.call.as_str(), result.failed)
    };
    assert_eq!(
        first.iter().map(line).collect::<Vec<_>>(),
        [r#"a false "set\n""#]
    );
    assert_eq!(
        second.iter().map(line).collect::<Vec<_>>(),
        [r#"b false "42\n""#]
    );
}

#[tokio::test]
async fn a_resumed_session_says_once_that_its_shell_is_new() {
    let scratch = Scratch::new("new-shell");
    let (session, cwd) = (scratch.session(), scratch.0.join("cwd"));
    let env = [("PATH".to_owned(), PATH.to_owned())];
    let fi = Path::new("fi");
    let workspace = Workspace::new(&cwd, env);
    let tools = Toolbox::new(&session, fi, workspace, Arc::default(), true, true).unwrap();
    // A call cancelled before it ran leaves the line for the next one.
    let (_sender, cancel) = watch::channel(true);
    let cancelled = answer(&tools, &call("c", "nu", r#"{"command":"1"}"#), &cancel).await;
    assert_eq!(cancelled, (true, "cancelled by user".to_owned()));
    let refused = tools
        .run(&call("c", "nu", r#"{"command":"1"}"#), &cancel)
        .await;
    assert_eq!(refused.effect, Effect::Refused);
    let (failed, text) = nu(&tools, "^false").await;
    assert!(failed);
    let line = format!(
        "new shell in {}: earlier variables, definitions and cd are gone\n",
        cwd.display()
    );
    assert!(text.starts_with(&line), "{text}");
    let saved = fs::read_to_string(session.directory().join("1.txt")).unwrap();
    assert_eq!(text, line + &saved);
    assert_eq!(nu(&tools, "1").await, (false, "1\n".to_owned()));
}

#[tokio::test]
async fn recall_asks_the_fi_it_is_given_for_its_session() {
    let scratch = Scratch::new("recall");
    // Its path ends a raw string of Nushell too early, if that has one `#`.
    let fi = scratch.0.join("it's '# fi");
    let script = r#"#!/bin/sh
echo '{}'
echo "{\"id\":1,\"user\":[{\"text\":\"$*\"}]}"
echo '{"id":2,"report":{"session":7,"entry":9,"task":"Look","ended":"done","text":"Found."}}'
echo '{"id":3,"report":{"session":8,"entry":10,"task":"Try","ended":{"failed":"no quota"},"text":""}}'
"#;
    fs::write(&fi, script).unwrap();
    fs::set_permissions(&fi, fs::Permissions::from_mode(0o700)).unwrap();
    let (session, cwd) = (scratch.session(), scratch.0.join("cwd"));
    let env = [("PATH".to_owned(), PATH.to_owned())];
    let workspace = Workspace::new(&cwd, env);
    let tools = Toolbox::new(&session, &fi, workspace, Arc::default(), false, true).unwrap();
    let (failed, said) = nu(&tools, "recall 1").await;
    assert_eq!(
        (failed, said.trim_end().to_owned()),
        (false, format!("#1 user\nentries {}", session.id()))
    );
    let (failed, said) = nu(&tools, "recall 2").await;
    assert_eq!(
        (failed, said.trim_end()),
        (false, "#2 report\nsession 7, done: Look\nFound.")
    );
    let (failed, said) = nu(&tools, "recall 3").await;
    assert_eq!(
        (failed, said.trim_end()),
        (false, "#3 report\nsession 8, failed (no quota): Try")
    );
    let (failed, said) = nu(&tools, "recall found | get entry | to json --raw").await;
    assert_eq!((failed, said.trim_end()), (false, "[2]"));
}

#[tokio::test]
async fn recall_all_searches_every_session_and_shows_an_entry_of_any() {
    let scratch = Scratch::new("recall-all");
    let fi = scratch.0.join("fi");
    // What it is asked for is in the title of the hit, or in the text of the entry.
    let script = r#"#!/bin/sh
case "$*" in
  "search --json -- nothing") ;;
  "search"*) echo "{\"session\":3,\"entry\":7,\"excerpt\":\"$*\"}" ;;
  *) echo '{}'
     echo "{\"id\":7,\"user\":[{\"text\":\"$*\"}]}" ;;
esac
"#;
    fs::write(&fi, script).unwrap();
    fs::set_permissions(&fi, fs::Permissions::from_mode(0o700)).unwrap();
    let (session, cwd) = (scratch.session(), scratch.0.join("cwd"));
    let env = [("PATH".to_owned(), PATH.to_owned())];
    let workspace = Workspace::new(&cwd, env);
    let tools = Toolbox::new(&session, &fi, workspace, Arc::default(), false, true).unwrap();
    let (failed, said) = nu(&tools, "recall --all '-two words'").await;
    assert!(!failed, "{said}");
    assert!(said.contains("search --json -- -two words"), "{said}");
    assert_eq!(
        nu(&tools, "recall --all nothing").await,
        (false, "no entry matches nothing\n".to_owned())
    );
    let (failed, said) = nu(&tools, "recall --all 7").await;
    assert_eq!(
        (failed, said.trim_end()),
        (false, "#7 user\nentries --entry 7")
    );
}

#[tokio::test]
async fn a_failed_command_says_what_it_printed_and_its_code() {
    let scratch = Scratch::new("exit");
    let (failed, text) = nu(&scratch.tools(), "^sh -c 'echo out; echo err >&2; exit 3'").await;
    assert!(failed);
    assert!(text.starts_with("out\nerr\n"), "{text}");
    assert!(text.contains("exited with code 3"), "{text}");
}

#[tokio::test]
async fn a_cancel_stops_the_command_and_its_processes() {
    let scratch = Scratch::new("cancel");
    let tools = scratch.tools();
    let (sender, cancel) = watch::channel(false);
    let input = r#"{"command":"^sh -c 'sleep 60.721 & sleep 60.721'"}"#;
    let start = Instant::now();
    let slow = call("c", "nu", input);
    let ((failed, text), ()) = tokio::join!(answer(&tools, &slow, &cancel), async {
        time::sleep(Duration::from_millis(400)).await;
        sender.send_replace(true);
    });
    assert!(start.elapsed() < Duration::from_millis(1500));
    assert!(failed);
    assert!(text.ends_with("\ncancelled by user"), "{text}");
    time::sleep(Duration::from_millis(50)).await;
    assert!(!running("sleep 60.721"));
}

#[tokio::test]
async fn a_command_stops_at_its_timeout() {
    let scratch = Scratch::new("timeout");
    let (_sender, cancel) = watch::channel(false);
    let input = r#"{"command":"^sleep 60","timeout_secs":1}"#;
    let start = Instant::now();
    let (failed, text) = answer(&scratch.tools(), &call("c", "nu", input), &cancel).await;
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(failed);
    assert!(text.ends_with("\ntimed out after 1 s"), "{text}");
}

#[tokio::test]
async fn the_reason_of_a_stop_shows_after_a_long_output() {
    let scratch = Scratch::new("long");
    let (_sender, cancel) = watch::channel(false);
    let input = r#"{"command":"^sh -c 'seq 1 10000; sleep 60'","timeout_secs":1}"#;
    let (_, text) = answer(&scratch.tools(), &call("c", "nu", input), &cancel).await;
    assert!(text.starts_with("1\n2\n"), "{text}");
    assert!(text.contains(" bytes left out, all of it is in "), "{text}");
    assert!(text.contains("\n10000\n"), "{text}");
    assert!(text.ends_with("\ntimed out after 1 s"), "{text}");
}

#[tokio::test]
async fn the_reason_of_a_stop_has_its_own_line() {
    let scratch = Scratch::new("silent");
    let (_sender, cancel) = watch::channel(false);
    let input = r#"{"command":"try { ^sleep 60 }","timeout_secs":1}"#;
    let (_, text) = answer(&scratch.tools(), &call("c", "nu", input), &cancel).await;
    assert_eq!(text, "(no output)\ntimed out after 1 s");
}

#[tokio::test]
async fn a_missing_session_directory_is_an_error() {
    let scratch = Scratch::new("missing");
    let session = scratch.session();
    let (fi, cwd) = (Path::new("fi"), scratch.0.join("cwd"));
    let workspace = Workspace::new(&cwd, []);
    let tools = Toolbox::new(&session, fi, workspace, Arc::default(), false, true).unwrap();
    fs::remove_dir_all(session.directory()).unwrap();
    let (failed, text) = nu(&tools, "1").await;
    assert!(failed);
    assert!(text.starts_with("cannot create the output file"), "{text}");
}

#[tokio::test]
async fn more_than_1_gib_of_output_stops() {
    let scratch = Scratch::new("overflow");
    let log = File::create(scratch.0.join("log")).unwrap();
    let soon = Duration::from_millis(600);
    log.set_len(1_073_741_824).unwrap();
    assert!(time::timeout(soon, overflows(&log)).await.is_err());
    log.set_len(1_073_741_825).unwrap();
    assert!(time::timeout(soon, overflows(&log)).await.is_ok());
}

#[tokio::test]
async fn a_wrong_call_says_what_is_wrong() {
    let scratch = Scratch::new("wrong");
    let tools = scratch.tools();
    let (_sender, cancel) = watch::channel(false);
    for (name, input, said) in [
        ("nu", "{}", "`command`"),
        ("nu", r#"{"command":1}"#, "`command`"),
        (
            "nu",
            r#"{"command":"1","timeout_secs":0}"#,
            "`timeout_secs`",
        ),
        ("nu", r#"{"command":"1","shell":"bash"}"#, "`shell`"),
        ("nu", r#""1""#, "not a JSON object"),
        ("glob", r#"{"command":"1"}"#, "unknown tool glob"),
        (
            "nu",
            r#"{"INVALID_JSON":"{"}"#,
            "not valid JSON: send the call again",
        ),
        (
            "read",
            r#"{"INVALID_JSON":"{"}"#,
            "not valid JSON: send the call again",
        ),
        (
            "edit",
            r#"{"INVALID_JSON":"{"}"#,
            "not valid JSON: send the call again",
        ),
        (
            "write",
            r#"{"INVALID_JSON":"{"}"#,
            "not valid JSON: send the call again",
        ),
        ("write", r#"{"INVALID_JSON":"{","path":"a"}"#, "`content`"),
        ("read", "{}", "`path`"),
        ("read", r#"{"path":"a","offset":0}"#, "`offset`"),
        ("read", r#"{"path":"a","limit":"1"}"#, "`limit`"),
        ("read", r#"{"path":"a","lines":1}"#, "`lines`"),
        ("edit", r#"{"path":"a"}"#, "`edits`"),
        ("edit", r#"{"path":"a","edits":["a"]}"#, "`edits`"),
        ("edit", r#"{"path":"a","edits":[{"old":"a"}]}"#, "`new`"),
        (
            "edit",
            r#"{"path":"a","edits":[{"old":"a","new":"b","all":true}]}"#,
            "`all`",
        ),
        ("edit", r#"{"path":"a","edits":[],"all":true}"#, "`all`"),
        ("write", r#"{"path":"a"}"#, "`content`"),
    ] {
        let (failed, text) = answer(&tools, &call("c", name, input), &cancel).await;
        assert!(failed, "{input}");
        assert!(text.contains(said), "{input}: {text}");
    }
    // No call saved an output.
    let sessions = scratch.0.join("data/sessions/1");
    let saved = fs::read_dir(sessions)
        .unwrap()
        .filter(|file| file.as_ref().unwrap().path().extension() == Some("txt".as_ref()));
    assert_eq!(saved.count(), 0);
}

#[tokio::test]
async fn each_call_saves_its_output_in_its_own_file() {
    let scratch = Scratch::new("files");
    let tools = scratch.tools();
    nu(&tools, "'first'").await;
    nu(&tools, "'second'").await;
    for (file, written) in [("1.txt", "first\n"), ("2.txt", "second\n")] {
        let path = scratch.0.join("data/sessions/1").join(file);
        assert_eq!(fs::read_to_string(&path).unwrap(), written);
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn an_extension_changes_external_commands_and_sees_no_other() {
    let scratch = Scratch::new("command");
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&seen);
    let tools = scratch.extended(Extension {
        command: hook(move |command: String| {
            log.lock().unwrap().push(command.clone());
            // Nushell has its own `ls`, which knows no `-1`.
            future::ready(if command == "echo a" {
                "ls -1 /usr/bin/env".to_owned()
            } else {
                command
            })
        }),
        ..Extension::default()
    });
    for command in ["ls", "find foo", "git log | lines"] {
        nu(&tools, command).await;
    }
    assert!(seen.lock().unwrap().is_empty());
    let printed = "/usr/bin/env\nb\n/usr/bin/env\n".to_owned();
    let answered = nu(&tools, "^echo a; ^echo b; ^echo a").await;
    assert_eq!(answered, (false, printed));
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_cancel_stops_the_wait_for_an_extension() {
    let scratch = Scratch::new("cancel-command");
    let tools = scratch.extended(Extension {
        command: hook(|_: String| future::pending()),
        ..Extension::default()
    });
    let (_sender, cancel) = watch::channel(true);
    let call = call("c", "nu", r#"{"command":"^echo a"}"#);
    let answered = answer(&tools, &call, &cancel).await;
    assert_eq!(answered, (true, "cancelled by user".to_owned()));
}

#[tokio::test]
async fn the_file_tools_take_paths_from_the_directory_of_the_session() {
    let scratch = Scratch::new("file-tools");
    let tools = scratch.tools();
    let cwd = scratch.0.join("cwd");
    // What `cd` did in `nu` does not move the other tools.
    assert!(!nu(&tools, "mkdir elsewhere; cd elsewhere").await.0);
    let (_sender, cancel) = watch::channel(false);
    let absolute = cwd.join("dir/b").display().to_string();
    for (file, path) in [("a", "a".to_owned()), ("dir/b", absolute)] {
        let run = async |name: &str, input: Value| {
            let call = call("c", name, &input.to_string());
            let output = tools.run(&call, &cancel).await;
            assert!(!output.failed, "{name}: {:?}", output.content);
            output.content
        };
        let text = |text: &str| Content::Text(text.to_owned());
        let written = run("write", json!({"path": path, "content": "one\ntwo\n"})).await;
        assert_eq!(written, [text("wrote 2 lines")]);
        let edits = json!([{"old": "two", "new": "2"}]);
        let edited = run("edit", json!({"path": path, "edits": edits})).await;
        assert_eq!(edited, [text("edited lines 2-2")]);
        let read = run(
            "read",
            json!({"path": path, "offset": 2_u64, "limit": 1_u64}),
        )
        .await;
        assert_eq!(read, [text("lines 2-2 of 2"), text("2\n")]);
        assert_eq!(fs::read_to_string(cwd.join(file)).unwrap(), "one\n2\n");
    }
    fs::write(cwd.join("image"), "GIF89a\x01\0\x01\0\0\0\0").unwrap();
    let image = tools
        .run(&call("c", "read", r#"{"path":"image"}"#), &cancel)
        .await;
    assert_eq!(
        image.content,
        [Content::Media {
            mime: "image/gif".to_owned(),
            data: "R0lGODlhAQABAAAAAA==".to_owned()
        }]
    );
    let (failed, said) = answer(&tools, &call("c", "read", r#"{"path":"none"}"#), &cancel).await;
    assert!(failed);
    let expected = format!("cannot read {}: ", cwd.join("none").display());
    assert!(said.starts_with(&expected), "{said}");
}
