// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UI of the binary, in a pseudo-terminal. What it draws is not read here: what it does shows
//! in its requests, its session and its last line.

use std::{fs, path::Path, process::Command, thread, time::Duration};

use serde_json::json;

use super::{
    Sandbox, done, nu,
    pty::{Terminal, wait_for},
    response, result,
};

/// How long without output means that the UI waits: while it works it draws all the time.
const QUIET: Duration = Duration::from_secs(1);

/// Waits until the UI waits.
fn settle(terminal: &Terminal) {
    // What was just typed may not have been read yet.
    thread::sleep(Duration::from_millis(100));
    wait_for(|| terminal.quiet() > QUIET);
}

/// A response that fails.
fn failed() -> String {
    "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\
     \"message\":\"boom\"}}\n\n"
        .to_owned()
}

#[test]
fn prompts_share_a_shell_until_new_starts_another_session() {
    let sandbox = Sandbox::new("ui-new");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    // The request that brings the result of `command`, and the end of the prompt.
    let run = |call: &str, command: &str| {
        sandbox.api.reply(nu(call, command));
        let request = sandbox.api.request();
        sandbox.api.reply(done());
        result(&request, call).0
    };

    terminal.type_in("set it\r");
    sandbox.api.request();
    run("a", "$env.FI_UI = 'kept'");
    settle(&terminal);
    terminal.type_in("read it\r");
    sandbox.api.request();
    let read = run("b", "$env.FI_UI");
    assert!(read.contains("kept"), "{read}");
    settle(&terminal);

    terminal.type_in("/new\r");
    settle(&terminal);
    terminal.type_in("again\r");
    let request = sandbox.api.request();
    assert!(!request.contains("set it"), "{request}");
    let read = run("c", "$env.FI_UI? | default 'gone'");
    assert!(read.contains("gone"), "{read}");
    settle(&terminal);

    terminal.type_in("\u{4}");
    let (code, after) = terminal.end();
    assert_eq!(code, Some(0_i32), "{after}");
    assert!(after.contains("fi -s 2 to go on"), "{after}");
    sandbox.remove();
}

#[test]
fn an_error_keeps_the_session_an_effort_is_stored_once_and_compact_compacts() {
    let sandbox = Sandbox::new("ui-error");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    let efforts = |entries: &str| entries.matches("\"effort\"").count();
    let stored = || sandbox.ended(&["entries", "1"]).1;

    terminal.type_in("one\r");
    sandbox.api.request();
    sandbox.api.reply(done());
    settle(&terminal);
    terminal.type_in("two\r");
    sandbox.api.request();
    sandbox.api.reply(failed());
    settle(&terminal);
    // Twice Shift+Tab: the last effort is what the next message gets.
    terminal.type_in("\u{1b}[Z\u{1b}[Z");
    settle(&terminal);
    assert_eq!(efforts(&stored()), 1, "{}", stored());
    terminal.type_in("three\r");
    let request = sandbox.api.request();
    assert!(
        request.contains("one") && request.contains("three"),
        "{request}"
    );
    assert_eq!(efforts(&stored()), 2, "{}", stored());
    sandbox.api.reply(done());
    settle(&terminal);

    assert!(!stored().contains("\"compaction\""), "{}", stored());
    terminal.type_in("/compact\r");
    settle(&terminal);
    assert!(stored().contains("\"compaction\""), "{}", stored());
    assert_eq!(efforts(&stored()), 3, "{}", stored());

    terminal.type_in("/quit\r");
    let (code, after) = terminal.end();
    assert_eq!(code, Some(0_i32), "{after}");
    assert!(after.contains("fi -s 1 to go on"), "{after}");
    sandbox.remove();
}

#[test]
fn a_kill_ends_the_command_and_the_session_goes_on_at_once() {
    let sandbox = Sandbox::new("ui-kill");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.type_in("wait\r");
    sandbox.api.request();
    let started = sandbox.work.join("started");
    sandbox
        .api
        .reply(nu("a", "touch started; ^sleep 30; touch ended"));
    wait_for(|| started.exists());
    let killed = Command::new("kill")
        .arg(terminal.child.id().to_string())
        .status()
        .unwrap();
    assert!(killed.success());
    let (code, after) = terminal.end();
    assert_eq!(code, Some(130_i32), "{after}");
    assert!(after.contains("fi -s 1 to go on"), "{after}");

    let mut terminal = Terminal::start(sandbox.fi(&["-c"]));
    // Without a key.
    let request = sandbox.api.request();
    let (said, failed) = result(&request, "a");
    assert!(failed, "{said}");
    sandbox.api.reply(done());
    settle(&terminal);
    // The UI stays once it has gone on.
    terminal.type_in("more\r");
    assert!(sandbox.api.request().contains("more"));
    sandbox.api.reply(done());
    settle(&terminal);
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    assert!(!sandbox.work.join("ended").exists());
    sandbox.remove();
}

#[test]
fn without_a_terminal_fi_alone_is_an_error() {
    let sandbox = Sandbox::new("ui-none");
    let (code, stdout, stderr) = sandbox.ended(&[]);
    assert_eq!(code, Some(2_i32), "{stderr}");
    assert!(stderr.contains("a prompt is required"), "{stderr}");
    assert_eq!(stdout, "");
    // A screen to draw is not enough: there must be keys to read.
    let mut command = sandbox.command(Path::new("/bin/sh"));
    command
        .args(["-c", "\"$0\" </dev/null"])
        .arg(env!("CARGO_BIN_EXE_fi"));
    let mut terminal = Terminal::spawn(command);
    wait_for(|| terminal.child.try_wait().unwrap().is_some());
    assert_eq!(terminal.child.wait().unwrap().code(), Some(2_i32));
    wait_for(|| terminal.said().contains("a prompt is required"));
    assert!(!sandbox.root.join("data").exists());
    sandbox.remove();
}

/// A response that says `text` and ends the prompt.
fn says(text: &str) -> String {
    response(
        &json!({ "type": "text", "text": "" }),
        &json!({ "type": "text_delta", "text": text }),
        "end_turn",
    )
}

#[test]
fn the_screen_shows_the_conversation_and_where_it_is() {
    let sandbox = Sandbox::new("ui-screen");
    let git = sandbox.work.join(".git");
    fs::create_dir(&git).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let mut command = sandbox.fi(&[]);
    command.env("HOME", &sandbox.root);
    let mut terminal = Terminal::start(command);
    terminal.shows("~/work (main)");
    terminal.type_in("go\r");
    sandbox.api.request();
    sandbox
        .api
        .reply(nu("a", "'ref: refs/heads/other' | save -f .git/HEAD"));
    sandbox.api.request();
    // The command changed the branch.
    terminal.shows("~/work (other)");
    sandbox.api.reply(says("the answer"));
    terminal.shows("the answer");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));

    // In the home directory itself.
    let mut command = sandbox.fi(&["-c"]);
    command.env("HOME", &sandbox.work);
    let mut terminal = Terminal::start(command);
    terminal.shows("~ (other)");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

#[test]
fn messages_wait_and_are_taken_back() {
    let sandbox = Sandbox::new("ui-waiting");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.type_in("go\r");
    sandbox.api.request();
    // It runs until the test lets it end, and ends by itself if the test fails.
    sandbox.api.reply(nu(
        "a",
        "^sh -c 'i=0; while [ ! -e release ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done'",
    ));
    terminal.type_in("quince\r");
    terminal.shows("Steering: quince");
    terminal.type_in("walnut\u{1b}\r");
    terminal.shows("Follow-up: walnut");
    // Alt+Up.
    terminal.type_in("\u{1b}[1;3A");
    wait_for(|| {
        let screen = terminal.screen();
        !screen.contains("Steering") && !screen.contains("Follow-up")
    });
    terminal.shows("quince");
    terminal.shows("walnut");

    terminal.type_in("\u{3}damson\r");
    terminal.shows("Steering: damson");
    fs::write(sandbox.work.join("release"), "").unwrap();
    let request = sandbox.api.request();
    assert!(request.contains("damson"), "{request}");
    assert!(!request.contains("quince"), "{request}");
    // It was sent, so it waits no more.
    wait_for(|| !terminal.screen().contains("Steering"));
    sandbox.api.reply(done());
    settle(&terminal);
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

#[test]
fn a_session_with_nothing_to_go_on_with_is_shown() {
    let sandbox = Sandbox::new("ui-resume");
    sandbox.session();
    let mut terminal = Terminal::start(sandbox.fi(&["-c"]));
    terminal.shows("go");
    // Of the request that the session was made with.
    terminal.shows("cache ");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

/// What the shell of this test waits for, so that the test says when its command ends.
const WAITS: &str = "^sh -c 'while [ ! -e release ]; do sleep 0.05; done'";

#[test]
fn commands_of_the_user_go_with_the_next_message() {
    let sandbox = Sandbox::new("ui-shell");
    fs::write(sandbox.work.join("zebra.txt"), "").unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.type_in("!!$env.FI_UI = 'kept'; print platypus\r");
    terminal.type_in("!print $'told ($env.FI_UI)'\r");
    // A message typed while a command runs waits for it.
    terminal.type_in(&format!("!{WAITS}; print released\r"));
    terminal.type_in("go\r");
    terminal.shows("Steering: go");
    terminal.type_in("@zeb");
    terminal.shows("zebra.txt");
    terminal.type_in("\u{3}");
    fs::write(sandbox.work.join("release"), "").unwrap();
    let request = sandbox.api.request();
    for said in ["told kept", "released"] {
        assert!(request.contains(said), "{request}");
    }
    assert!(!request.contains("platypus"), "{request}");
    sandbox.api.reply(done());
    terminal.shows("cache ");
    settle(&terminal);
    let entries = sandbox.ended(&["entries", "1"]).1;
    assert!(entries.contains("told kept"), "{entries}");
    assert!(!entries.contains("platypus"), "{entries}");

    // An answer that ends while a command runs leaves the message that waits for it.
    fs::remove_file(sandbox.work.join("release")).unwrap();
    terminal.type_in("first\r");
    sandbox.api.request();
    terminal.type_in(&format!("!{WAITS}\r"));
    terminal.type_in("second\r");
    terminal.shows("Steering: second");
    sandbox.api.reply(done());
    // The screen is not quiet while the command runs.
    wait_for(|| !terminal.screen().contains("Working"));
    fs::write(sandbox.work.join("release"), "").unwrap();
    let request = sandbox.api.request();
    assert!(request.contains("second"), "{request}");
    sandbox.api.reply(done());
    settle(&terminal);

    // Escape stops the command, which the model is told.
    terminal.type_in("!touch asleep; ^sleep 30\r");
    wait_for(|| sandbox.work.join("asleep").exists());
    terminal.type_in("\u{1b}");
    thread::sleep(Duration::from_millis(100));
    terminal.type_in("after\r");
    let request = sandbox.api.request();
    assert!(
        request.contains("The user ran `touch asleep; ^sleep 30`, which failed:"),
        "{request}"
    );
    sandbox.api.reply(done());
    settle(&terminal);

    // A new session drops the commands, and gives back the message that waits.
    terminal.type_in("!touch dropped; ^sleep 30\r");
    wait_for(|| sandbox.work.join("dropped").exists());
    terminal.type_in("quince\r");
    terminal.shows("Steering: quince");
    terminal.type_in("\u{3}/new\r");
    terminal.shows("session 2");
    terminal.shows("quince");
    terminal.type_in("\r");
    let request = sandbox.api.request();
    assert!(!request.contains("The user ran"), "{request}");
    sandbox.api.reply(done());
    settle(&terminal);

    // Quitting stops the command.
    terminal.type_in("!touch quit; ^sleep 30; touch ended\r");
    wait_for(|| sandbox.work.join("quit").exists());
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    assert!(!sandbox.work.join("ended").exists());
    sandbox.remove();
}

#[test]
fn a_new_session_takes_what_the_user_trusts() {
    let sandbox = Sandbox::new("ui-trust");
    sandbox.session();
    fs::create_dir(sandbox.work.join(".fi")).unwrap();
    fs::write(sandbox.work.join(".fi/SYSTEM.md"), "the project's prompt").unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&["-c"]));
    terminal.type_in("/new\r");
    terminal.shows("not used, because");
    let decided = json!({ sandbox.work.to_str().unwrap(): true });
    fs::write(
        sandbox.root.join("config/fi/trust.json"),
        decided.to_string(),
    )
    .unwrap();
    terminal.type_in("/new\r");
    terminal.shows("session 3");
    terminal.type_in("hi\r");
    let request = sandbox.api.request();
    assert!(request.contains("the project's prompt"), "{request}");
    sandbox.api.reply(done());
    settle(&terminal);
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}
