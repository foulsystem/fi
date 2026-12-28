use std::{
    collections::VecDeque,
    convert::Infallible,
    env, fs,
    fs::File,
    future,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    process::{self, Command},
    sync::Mutex,
    time::{Duration, Instant},
};

use fi_core::{
    Call, CallId, Cancel, Content, Effort, Entry, Events, Journal, Limits, Outcome, Part, Provider,
    ProviderId, Request, Stop, ToolResult, Tools, Turn, Usage,
};
use fi_store::{Format, Store};
use serde_json::{Value, json, value::RawValue};
use tokio::{
    sync::{mpsc, watch},
    time,
};

use super::{Toolbox, overflows};

/// Where the tools of these tests look for programs: not where rtk is installed.
const PATH: &str = "/usr/bin:/bin";

/// A `rtk` that answers `rewrite` as a test needs, notes what it was asked in `asked`, and says
/// so when it runs a command.
const RTK: &str = r#"#!/bin/sh
if [ "$1" != rewrite ]; then
    echo "ran by rtk: $*"
    exit 0
fi
echo "$3" >> "${0%/*}/asked"
case "$3" in
    'echo asked') printf 'rtk %s' "$3"; exit 3 ;;
    'echo allowed') printf 'rtk %s' "$3"; exit 0 ;;
    'echo other') printf 'rtk ls'; exit 0 ;;
    'echo refused') printf 'rtk %s' "$3"; exit 1 ;;
    'echo slow') exec sleep 10 ;;
esac
exit 1
"#;

/// A directory with a working directory and a session directory, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("fi-runtime-{}-{name}", process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(path.join("cwd")).unwrap();
        fs::create_dir_all(path.join("session")).unwrap();
        Self(path)
    }

    /// Puts the fake `rtk` in `bin`, and gives the `PATH` that finds it.
    fn rtk(&self) -> String {
        let bin = self.0.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(self.0.join("rtk.sh"), RTK).unwrap();
        // Another process writes the program: a test that forks while it is open for writing
        // here would make running it fail.
        let installed = Command::new("install")
            .args(["-m", "755"])
            .arg(self.0.join("rtk.sh"))
            .arg(bin.join("rtk"))
            .status()
            .unwrap();
        assert!(installed.success());
        self.path_with_rtk()
    }

    fn path_with_rtk(&self) -> String {
        format!("{}:{PATH}", self.0.join("bin").display())
    }

    /// A toolbox whose commands find programs in `path`.
    fn tools(&self, path: &str) -> Toolbox {
        let env = [("PATH".to_owned(), path.to_owned())];
        Toolbox::new(&self.0.join("session"), &self.0.join("cwd"), env, true).unwrap()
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
    let specs = crate::specs().unwrap();
    let store = Store::open(&scratch.0.join("data")).unwrap();
    let user = scratch.0.join("user");
    let (mut session, _) = crate::start(
        store,
        Format::Sqlite,
        &cwd,
        &user,
        &[],
        &specs,
        Effort::High,
    )
    .unwrap();
    let tools = Toolbox::new(
        session.directory(),
        &cwd,
        [("PATH".to_owned(), PATH.to_owned())],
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
    let mut limits = Limits {
        turns: 9,
        context: u64::MAX,
    };
    let outcome = crate::prompt(
        &provider,
        &tools,
        &mut session,
        "hi".to_owned(),
        &mut limits,
        &events,
        &cancel,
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
async fn a_failed_command_says_what_it_printed_and_its_code() {
    let scratch = Scratch::new("exit");
    let (failed, text) = nu(
        &scratch.tools(PATH),
        "^sh -c 'echo out; echo err >&2; exit 3'",
    )
    .await;
    assert!(failed);
    assert!(text.starts_with("out\nerr\n"), "{text}");
    assert!(text.contains("exited with code 3"), "{text}");
}

#[tokio::test]
async fn a_cancel_stops_the_command_and_its_processes() {
    let scratch = Scratch::new("cancel");
    let tools = scratch.tools(PATH);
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
    let (failed, text) = answer(&scratch.tools(PATH), &call("c", "nu", input), &cancel).await;
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(failed);
    assert!(text.ends_with("\ntimed out after 1 s"), "{text}");
}

#[tokio::test]
async fn the_reason_of_a_stop_shows_after_a_long_output() {
    let scratch = Scratch::new("long");
    let (_sender, cancel) = watch::channel(false);
    let input = r#"{"command":"^sh -c 'seq 1 10000; sleep 60'","timeout_secs":1}"#;
    let (_, text) = answer(&scratch.tools(PATH), &call("c", "nu", input), &cancel).await;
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
    let (_, text) = answer(&scratch.tools(PATH), &call("c", "nu", input), &cancel).await;
    assert_eq!(text, "(no output)\ntimed out after 1 s");
}

#[tokio::test]
async fn a_missing_session_directory_is_an_error() {
    let scratch = Scratch::new("missing");
    let tools = scratch.tools(PATH);
    fs::remove_dir(scratch.0.join("session")).unwrap();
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
    let tools = scratch.tools(PATH);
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
    assert_eq!(fs::read_dir(scratch.0.join("session")).unwrap().count(), 0);
}

#[tokio::test]
async fn each_call_saves_its_output_in_its_own_file() {
    let scratch = Scratch::new("files");
    let tools = scratch.tools(PATH);
    nu(&tools, "'first'").await;
    nu(&tools, "'second'").await;
    for (file, written) in [("1.txt", "first\n"), ("2.txt", "second\n")] {
        let path = scratch.0.join("session").join(file);
        assert_eq!(fs::read_to_string(&path).unwrap(), written);
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn rtk_takes_the_commands_it_answers_for() {
    let scratch = Scratch::new("rtk");
    let tools = scratch.tools(&scratch.rtk());
    for (command, printed) in [
        ("^echo asked", "ran by rtk: echo asked\n"),
        ("^echo allowed", "ran by rtk: echo allowed\n"),
        ("^echo other", "other\n"),
        ("^echo refused", "refused\n"),
        (
            "^echo asked; ^echo other; ^echo allowed",
            "ran by rtk: echo asked\nother\nran by rtk: echo allowed\n",
        ),
    ] {
        assert_eq!(nu(&tools, command).await, (false, printed.to_owned()));
    }
}

#[tokio::test]
async fn a_command_runs_as_written_when_rtk_does_not_answer() {
    let scratch = Scratch::new("slow-rtk");
    let tools = scratch.tools(&scratch.rtk());
    let start = Instant::now();
    assert_eq!(nu(&tools, "^echo slow").await, (false, "slow\n".to_owned()));
    assert!(start.elapsed() >= Duration::from_secs(2));
    assert!(start.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn a_cancel_stops_the_wait_for_rtk() {
    let scratch = Scratch::new("cancel-rtk");
    let tools = scratch.tools(&scratch.rtk());
    let (sender, cancel) = watch::channel(false);
    let slow = call("c", "nu", r#"{"command":"^echo slow"}"#);
    let start = Instant::now();
    let (answered, ()) = tokio::join!(answer(&tools, &slow, &cancel), async {
        time::sleep(Duration::from_millis(300)).await;
        sender.send_replace(true);
    });
    assert!(start.elapsed() < Duration::from_millis(1500));
    assert_eq!(answered, (true, "cancelled by user".to_owned()));
}

#[tokio::test]
async fn rtk_is_not_asked_about_nushell_commands() {
    let scratch = Scratch::new("builtins");
    let tools = scratch.tools(&scratch.rtk());
    for command in ["ls", "find foo", "git log | lines"] {
        nu(&tools, command).await;
    }
    assert!(!scratch.0.join("bin/asked").exists());
    nu(&tools, "^echo asked").await;
    let asked = fs::read_to_string(scratch.0.join("bin/asked")).unwrap();
    assert_eq!(asked, "echo asked\n");
}

#[tokio::test]
async fn with_rtk_off_it_is_never_started() {
    let scratch = Scratch::new("rtk-off");
    let env = [("PATH".to_owned(), scratch.rtk())];
    let (session, cwd) = (scratch.0.join("session"), scratch.0.join("cwd"));
    let tools = Toolbox::new(&session, &cwd, env, false).unwrap();
    let ran = nu(&tools, "^echo asked").await;
    assert_eq!(ran, (false, "asked\n".to_owned()));
    assert!(!scratch.0.join("bin/asked").exists());
}

#[tokio::test]
async fn without_rtk_commands_run_and_it_is_not_looked_for_again() {
    let scratch = Scratch::new("no-rtk");
    let tools = scratch.tools(&scratch.path_with_rtk());
    let ran = (false, "asked\n".to_owned());
    assert_eq!(nu(&tools, "^echo asked").await, ran);
    scratch.rtk();
    assert_eq!(nu(&tools, "^echo asked").await, ran);
}

#[tokio::test]
async fn the_file_tools_take_paths_from_the_directory_of_the_session() {
    let scratch = Scratch::new("files");
    let tools = scratch.tools(PATH);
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
    fs::write(cwd.join("image"), "GIF89a").unwrap();
    let image = tools
        .run(&call("c", "read", r#"{"path":"image"}"#), &cancel)
        .await;
    assert_eq!(
        image.content,
        [Content::Media {
            mime: "image/gif".to_owned(),
            data: "R0lGODlh".to_owned()
        }]
    );
    let (failed, said) = answer(&tools, &call("c", "read", r#"{"path":"none"}"#), &cancel).await;
    assert!(failed);
    let expected = format!("cannot read {}: ", cwd.join("none").display());
    assert!(said.starts_with(&expected), "{said}");
}
