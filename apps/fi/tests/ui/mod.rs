// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UI of the binary, in a pseudo-terminal. What it draws is not read here: what it does shows
//! in its requests, its session and its last line.

use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::{
    Sandbox, done, failed, finish, grows, import, last_message, model, nu,
    pty::{ENTERED, LIMIT, Terminal, wait_for},
    read_a, response, result, texts, thirty_lines,
};

/// How long without output means that the UI waits: while it works it draws all the time.
const QUIET: Duration = Duration::from_secs(1);

/// Waits until the screen no longer has `text`.
pub(crate) fn hides(terminal: &Terminal, text: &str) {
    let start = Instant::now();
    while terminal.screen().contains(text) {
        assert!(
            start.elapsed() < LIMIT,
            "{text:?} is still shown:\n{}",
            terminal.screen()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until the UI waits.
pub(crate) fn settle(terminal: &Terminal) {
    // What was just typed may not have been read yet.
    thread::sleep(Duration::from_millis(100));
    wait_for(|| terminal.quiet() > QUIET);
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

/// A repository in `dir`, without a commit, as far as libgit2 needs one.
fn repository(dir: &Path) {
    let git = dir.join(".git");
    fs::create_dir_all(git.join("objects")).unwrap();
    fs::create_dir(git.join("refs")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

#[test]
fn a_review_starts_at_the_last_prompt_and_its_comments_are_sent() {
    let sandbox = Sandbox::new("ui-review");
    repository(&sandbox.work);
    fs::write(sandbox.work.join("a"), "one\n").unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.type_in("/review\r");
    terminal.shows("no snapshot was taken");

    terminal.type_in("write it\r");
    sandbox.api.request();
    // It runs until the test lets it end, and ends by itself if the test fails.
    sandbox.api.reply(nu(
        "a",
        "'two\n' | save -f a; ^sh -c 'i=0; while [ ! -e ../release ] && [ $i -lt 1200 ]; do sleep \
         0.05; i=$((i+1)); done'",
    ));
    wait_for(|| fs::read_to_string(sandbox.work.join("a")).is_ok_and(|a| a == "two\n"));
    terminal.type_in("more\r");
    terminal.shows("Steering: more");
    // While fi works: the files as they are now.
    terminal.type_in("/review\r");
    terminal.shows("1 + two");
    // It closes the review, and fi goes on.
    terminal.type_in("\u{1b}");
    terminal.shows("Steering: more");
    fs::write(sandbox.root.join("release"), "").unwrap();
    let request = sandbox.api.request();
    assert!(request.contains("more"), "{request}");
    // After the message that was sent meanwhile, which does not move the base.
    sandbox.api.reply(nu("b", "'new\n' | save b"));
    sandbox.api.request();
    sandbox.api.reply(done());
    settle(&terminal);

    terminal.type_in("/review\r");
    terminal.shows("2 files  +2 -1");
    // Down, to the removed line.
    terminal.type_in("\u{1b}[B\r");
    terminal.shows("enter keep");
    terminal.type_in("keep one\r");
    terminal.shows("│ keep one");
    terminal.type_in("\u{1b}");
    terminal.shows("Review of the changes:");
    terminal.type_in("\r");
    let request = sandbox.api.request();
    let said = last_message(&request).concat();
    assert_eq!(
        said,
        "Review of the changes:\n\na:1 (removed)\n> one\n\nkeep one"
    );
    sandbox.api.reply(done());
    settle(&terminal);

    // Nothing changed since that prompt.
    terminal.type_in("/review\r");
    terminal.shows("nothing changed since the last prompt");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

#[test]
fn a_prompt_of_the_command_line_has_a_base_too() {
    let sandbox = Sandbox::new("ui-review-cli");
    repository(&sandbox.work);
    fs::write(sandbox.work.join("a"), "one\n").unwrap();
    for (args, command) in [
        (&["first"][..], "'new\n' | save b"),
        (&["-c", "second"][..], "'two\n' | save -f a"),
    ] {
        let replies = [nu("a", command), done()];
        let (code, said, _) = sandbox.answered(&mut sandbox.fi(args), &replies);
        assert_eq!(code, Some(0_i32), "{said}");
    }
    let mut terminal = Terminal::start(sandbox.fi(&["-c"]));
    terminal.shows("second");
    terminal.type_in("/review\r");
    // Not `b`, of the prompt before.
    terminal.shows("1 file  +1 -1");
    terminal.shows("1 + two");
    terminal.type_in("\u{1b}");
    settle(&terminal);
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

#[test]
fn without_a_repository_there_is_no_review() {
    let sandbox = Sandbox::new("ui-review-none");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.type_in("go\r");
    sandbox.api.request();
    sandbox.api.reply(done());
    settle(&terminal);
    terminal.type_in("/review\r");
    terminal.shows("not in a git repository");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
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
    hides(&terminal, "Steering");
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

#[test]
fn a_continued_session_keeps_its_model_and_a_new_one_has_the_configured_one() {
    let sandbox = Sandbox::new("ui-model");
    let config = sandbox.root.join("config/fi/config.toml");
    fs::write(&config, "model = \"claude-haiku-5-5\"\neffort = \"low\"\n").unwrap();
    sandbox.session();
    fs::remove_file(&config).unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&["-c"]));
    // Nothing of the compaction answers, so that the model is that of before it.
    terminal.type_in("/compact\r");
    settle(&terminal);
    assert!(sandbox.entries().contains("\"compaction\""));
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));

    let mut terminal = Terminal::start(sandbox.fi(&["-c"]));
    terminal.shows("claude-haiku-5-5 • low");
    terminal.type_in("two\r");
    assert_eq!(model(&sandbox.api.request()), "claude-haiku-5-5");
    sandbox.api.reply(done());
    settle(&terminal);
    terminal.type_in("/new\r");
    terminal.shows("session 2");
    terminal.type_in("three\r");
    assert_eq!(model(&sandbox.api.request()), "claude-opus-5-6");
    sandbox.api.reply(done());
    settle(&terminal);
    // The effort of the UI is that of a new session, but not of one that has its own.
    terminal.type_in("\u{1b}[Z");
    terminal.shows("claude-opus-5-6 • medium");
    terminal.type_in("/resume\r");
    terminal.shows("this project");
    terminal.type_in("go\r");
    terminal.shows("claude-haiku-5-5 • low");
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
    hides(&terminal, "Working");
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

#[test]
fn a_new_session_keeps_a_trust_that_is_not_saved() {
    let sandbox = Sandbox::new("ui-trust-once");
    fs::create_dir(sandbox.work.join(".fi")).unwrap();
    fs::write(sandbox.work.join(".fi/SYSTEM.md"), "the project's prompt").unwrap();
    let mut terminal = Terminal::spawn(sandbox.fi(&[]));
    wait_for(|| terminal.said().contains("Trust it?"));
    terminal.type_in("o\r");
    wait_for(|| terminal.said().contains(ENTERED));
    terminal.type_in("/new\r");
    terminal.shows("session 2");
    terminal.type_in("hi\r");
    let request = sandbox.api.request();
    assert!(request.contains("the project's prompt"), "{request}");
    sandbox.api.reply(done());
    settle(&terminal);
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

/// Sends `message`, which is answered with `reply`, and returns its request.
fn ask(sandbox: &Sandbox, terminal: &mut Terminal, message: &str, reply: String) -> String {
    terminal.type_in(&format!("{message}\r"));
    let request = sandbox.api.request();
    sandbox.api.reply(reply);
    request
}

/// Opens the tree, which shows what `keys` ask for, and takes the entry `rows` above where the
/// session stands.
fn go_back(terminal: &mut Terminal, keys: &str, rows: usize) {
    settle(terminal);
    terminal.type_in("/tree\r");
    terminal.shows("Session tree");
    settle(terminal);
    terminal.type_in(&format!("{keys}{}\r", "\u{1b}[A".repeat(rows)));
    terminal.shows("files and shell are as they were");
    settle(terminal);
    // The message that was put back.
    terminal.type_in("\u{3}");
    settle(terminal);
}

/// The first `count` messages of a request.
fn messages(request: &str, count: usize) -> Vec<Value> {
    let request: Value = serde_json::from_str(request).unwrap();
    let messages: &Vec<Value> = request.get("messages").and_then(Value::as_array).unwrap();
    messages.iter().take(count).cloned().collect()
}

#[test]
fn going_back_in_the_tree_leaves_the_other_branch_out_of_the_requests() {
    let sandbox = Sandbox::new("ui-tree");
    fs::write(sandbox.work.join("a"), thirty_lines()).unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    let first = ask(&sandbox, &mut terminal, "quince", done());
    settle(&terminal);
    let second = ask(&sandbox, &mut terminal, "walnut", done());

    // To before the second message.
    go_back(&mut terminal, "", 1);
    let third = ask(&sandbox, &mut terminal, "damson", done());
    assert!(!third.contains("walnut"), "{third}");
    assert_eq!(messages(&third, 2), messages(&second, 2));
    assert!(grows(&[first, third]));

    // To before the first message of all.
    go_back(&mut terminal, "", 3);
    let request = ask(&sandbox, &mut terminal, "medlar", done());
    assert!(
        !request.contains("quince") && !request.contains("damson"),
        "{request}"
    );

    // A file read on a branch that is left is read again in full.
    settle(&terminal);
    ask(&sandbox, &mut terminal, "peach", read_a("r1"));
    sandbox.api.request();
    sandbox.api.reply(done());
    go_back(&mut terminal, "", 2);
    ask(&sandbox, &mut terminal, "plum", read_a("r2"));
    let request = sandbox.api.request();
    sandbox.api.reply(done());
    let read = texts(&request, "r2").concat();
    assert!(read.contains("line number 30"), "{read}");

    // To after a call, which has no result there. `Ctrl+A` shows it.
    go_back(&mut terminal, "\u{1}", 2);
    let request = ask(&sandbox, &mut terminal, "cherry", done());
    let (said, failed) = result(&request, "r2");
    assert!(failed, "{said}");
    settle(&terminal);

    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

#[test]
fn a_session_of_another_directory_works_there_and_one_in_use_is_left() {
    let sandbox = Sandbox::new("ui-sessions");
    let other = sandbox.root.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("AGENTS.md"), "the other instructions").unwrap();
    // The UI cannot ask about another directory.
    let trusted = json!({ other.to_str().unwrap(): true }).to_string();
    fs::create_dir_all(sandbox.root.join("config/fi")).unwrap();
    fs::write(sandbox.root.join("config/fi/trust.json"), trusted).unwrap();
    let file = sandbox.root.join("pi/s.jsonl");
    let lines = [import::said("a", None, 1, "platypus")];
    import::write(&file, "s1", &other, None, &lines);
    let (code, _, said) = sandbox.ended(&["import", file.to_str().unwrap()]);
    assert_eq!(code, Some(0_i32), "{said}");
    let (code, said, _) = sandbox.answered(&mut sandbox.fi(&["quince"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    let holder = sandbox.fi(&["-s", "2", "hold"]).spawn().unwrap();
    sandbox.api.request();

    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.type_in("/resume\r");
    terminal.shows("quince");
    terminal.type_in("quince\r");
    terminal.shows("session 2 is in use");
    sandbox.api.reply(done());
    finish(holder);
    let request = ask(&sandbox, &mut terminal, "walnut", done());
    assert!(!request.contains("quince"), "{request}");
    settle(&terminal);

    terminal.type_in("/resume\r");
    terminal.shows("this project");
    terminal.type_in("\t");
    terminal.shows("platypus");
    terminal.type_in("platypus\r");
    // Its message was not answered, but nothing is sent for having opened it.
    terminal.shows("has no answer yet");
    let request = ask(&sandbox, &mut terminal, "tangerine", nu("a", "pwd"));
    assert!(request.contains("tangerine"), "{request}");
    assert!(request.contains("platypus"), "{request}");
    assert!(request.contains("the other instructions"), "{request}");
    let request = sandbox.api.request();
    sandbox.api.reply(done());
    let (said, _) = result(&request, "a");
    assert!(said.trim().ends_with(other.to_str().unwrap()), "{said}");
    settle(&terminal);

    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

/// The list of two models, as the API gives it.
fn listing() -> String {
    let yes = json!({ "supported": true });
    let capabilities = json!({
        "batch": yes, "citations": yes, "code_execution": yes, "image_input": yes,
        "pdf_input": yes, "structured_outputs": yes,
        "context_management": { "supported": true },
        "effort": { "supported": true, "high": yes, "low": yes, "max": yes, "medium": yes },
        "thinking": { "supported": true, "types": { "adaptive": yes, "enabled": yes } },
    });
    let models: Vec<Value> = [("claude-opus-5-6", "Opus"), ("claude-haiku-5-5", "Haiku")]
        .into_iter()
        .map(|(id, name)| {
            json!({
                "type": "model", "id": id, "display_name": name,
                "created_at": "2026-01-01T00:00:00Z",
                "max_input_tokens": 100_000_i32, "max_tokens": 128_000_i32,
                "lifecycle": "active",
                "capabilities": capabilities,
            })
        })
        .collect();
    json!({ "data": models, "has_more": false, "first_id": "a", "last_id": "b" }).to_string()
}

/// `reply`, to a request that read `tokens` from the cache.
fn cached(reply: &str, tokens: u32) -> String {
    let read = format!("\"cache_read_input_tokens\":{tokens},\"input_tokens\":10");
    let reply = reply.replace("\"input_tokens\":10", &read);
    assert!(reply.contains(&read), "{reply}");
    reply
}

#[test]
fn a_model_chosen_while_fi_works_answers_from_the_next_prompt_on() {
    let sandbox = Sandbox::new("ui-choose");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    ask(
        &sandbox,
        &mut terminal,
        "go",
        nu(
            "a",
            "^sh -c 'i=0; while [ ! -e release ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done'",
        ),
    );
    // Ctrl+L.
    terminal.type_in("\u{c}");
    assert_eq!(sandbox.api.request(), "");
    sandbox.api.reply(listing());
    terminal.shows("claude-haiku-5-5");
    terminal.type_in("haiku\r");
    // The first response took few tokens, which are said as one thousand.
    terminal.shows("Haiku from the next prompt on: it has to write about 1k tokens");
    // It has no cache yet, so the lower limit counts.
    terminal.shows("/75k");
    fs::write(sandbox.work.join("release"), "").unwrap();
    let request = sandbox.api.request();
    assert_eq!(model(&request), "claude-opus-5-6");
    // 1000 tokens less than the context after the next response.
    sandbox.api.reply(cached(&done(), 8015));
    settle(&terminal);
    let request = ask(&sandbox, &mut terminal, "more", cached(&done(), 9000));
    assert_eq!(model(&request), "claude-haiku-5-5");
    // 90% of its window, which is under the configured limit.
    terminal.shows("/90k");
    settle(&terminal);
    // Each has a cache of its own, which holds what it was last asked.
    for (name, said) in [
        (
            "opus",
            "Opus from the next prompt on: it has to write about 1k tokens",
        ),
        (
            "haiku",
            "Haiku from the next prompt on: its cache still holds",
        ),
    ] {
        terminal.type_in("\u{c}");
        assert_eq!(sandbox.api.request(), "");
        sandbox.api.reply(listing());
        terminal.shows("Select a model");
        terminal.type_in(&format!("{name}\r"));
        terminal.shows(said);
    }
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

#[test]
fn fast_mode_has_its_cache_and_price_and_ends_with_the_session() {
    let sandbox = Sandbox::new("ui-fast");
    let config = sandbox.root.join("config/fi/config.toml");
    fs::write(config, "model = \"claude-opus-5-5\"\n").unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    let asked = |request: &str| request.contains("\"speed\":\"fast\"");
    let request = ask(&sandbox, &mut terminal, "go", cached(&done(), 30_000));
    assert!(!asked(&request), "{request}");
    settle(&terminal);

    terminal.type_in("/fast\r");
    terminal.shows("in fast mode, at 2 times the price, from the next prompt on");
    // Twice the 5 dollars of writing a million tokens.
    terminal.shows("it has to write about 30k tokens to its cache, $0.30");
    terminal.shows("fast • claude-opus-5-5");
    let fast = cached(&done(), 30_000).replace("\"usage\":{", "\"usage\":{\"speed\":\"fast\",");
    let request = ask(&sandbox, &mut terminal, "on", fast);
    assert!(asked(&request), "{request}");
    settle(&terminal);
    assert_eq!(sandbox.entries().matches("\"fast\":true").count(), 1);

    terminal.type_in("/fast\r");
    terminal.shows("at standard speed from the next prompt on: its cache still");
    let request = ask(&sandbox, &mut terminal, "more", cached(&done(), 30_000));
    assert!(!asked(&request), "{request}");
    settle(&terminal);

    terminal.type_in("/fast\r");
    settle(&terminal);
    terminal.type_in("/new\r");
    settle(&terminal);
    assert!(
        !terminal.screen().contains("fast •"),
        "{}",
        terminal.screen()
    );
    let request = ask(&sandbox, &mut terminal, "again", done());
    assert!(!asked(&request), "{request}");
    settle(&terminal);
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

#[test]
fn a_switch_to_a_model_without_a_cache_compacts_from_the_idle_limit() {
    let sandbox = Sandbox::new("ui-switch");
    let config = sandbox.root.join("config/fi/config.toml");
    fs::write(config, "[compaction]\nidle_limit = 20000\n").unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    ask(&sandbox, &mut terminal, "go", cached(&done(), 30_000));
    settle(&terminal);
    // Its cache holds the context, so only the other limit counts.
    ask(&sandbox, &mut terminal, "on", cached(&done(), 30_000));
    terminal.shows("/150k (auto) cache 5m");
    settle(&terminal);
    assert!(!sandbox.entries().contains("\"compaction\""));

    terminal.type_in("\u{c}");
    assert_eq!(sandbox.api.request(), "");
    sandbox.api.reply(listing());
    terminal.shows("claude-haiku-5-5");
    terminal.type_in("haiku\r");
    terminal.shows("Haiku from the next prompt on: fi compacts the context first");
    terminal.shows("/20k (auto)");
    let request = ask(&sandbox, &mut terminal, "more", cached(&done(), 500));
    assert_eq!(model(&request), "claude-haiku-5-5");
    terminal.shows("/90k (auto) cache 5m");
    settle(&terminal);
    assert!(sandbox.entries().contains("\"compaction\""));
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

/// Escape, until `title` is gone.
fn close(terminal: &mut Terminal, title: &str) {
    terminal.type_in("\u{1b}");
    hides(terminal, title);
}

#[test]
fn a_side_question_the_context_and_a_table_open_while_fi_works() {
    let sandbox = Sandbox::new("ui-side");
    fs::write(sandbox.work.join("zebra.txt"), "").unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.type_in("/table\r");
    terminal.shows("no result of nu is a table");
    ask(&sandbox, &mut terminal, "go", nu("a", "ls"));
    sandbox.api.request();
    // It runs until the test lets it end, and ends by itself if the test fails.
    sandbox.api.reply(nu(
        "b",
        "^sh -c 'i=0; while [ ! -e release ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done'",
    ));
    terminal.shows("release");
    let stored = sandbox.entries();

    terminal.type_in("/table\r");
    terminal.shows("Table 1 of 1: ls");
    terminal.shows("zebra.txt");
    close(&mut terminal, "Table 1 of 1");
    terminal.type_in("/context\r");
    terminal.shows("Context: ");
    terminal.shows("nu: ls");
    close(&mut terminal, "Context: ");

    // Its request leaves out the call that runs.
    let request = ask(&sandbox, &mut terminal, "/btw why", says("because quince"));
    assert!(request.contains("A side question of the user"), "{request}");
    assert!(request.contains("why"), "{request}");
    assert!(!request.contains("release"), "{request}");
    terminal.shows("because quince");
    close(&mut terminal, "Side question");
    // Without a question, the last one is shown again.
    terminal.type_in("/btw\r");
    terminal.shows("because quince");
    close(&mut terminal, "Side question");
    // A try that fails is made again, which is said meanwhile.
    let error = json!({ "type": "overloaded_error", "message": "busy" });
    let busy = json!({ "type": "error", "error": error });
    let failed = format!("event: error\ndata: {busy}\n\n");
    ask(&sandbox, &mut terminal, "/btw and", failed);
    terminal.shows("trying again");
    sandbox.api.request();
    sandbox.api.reply(says("then medlar"));
    terminal.shows("then medlar");
    close(&mut terminal, "Side question");
    assert_eq!(sandbox.entries(), stored);

    fs::write(sandbox.work.join("release"), "").unwrap();
    let request = sandbox.api.request();
    assert!(!request.contains("side question"), "{request}");
    assert!(!request.contains("because quince"), "{request}");
    sandbox.api.reply(done());
    settle(&terminal);
    // A side question that is not answered yet is given up, and its cost is stored.
    terminal.type_in("/btw last\r");
    sandbox.api.request();
    let killed = Command::new("kill")
        .arg(terminal.child.id().to_string())
        .status()
        .unwrap();
    assert!(killed.success());
    assert_eq!(terminal.end().0, Some(130_i32));
    sandbox.api.reply(String::new());
    let database = sandbox.root.join("data/fi/fi.db");
    let read = format!(
        "open '{}' | query db 'select purpose, error from request order by id' \
         | where purpose == btw | get error | last",
        database.display()
    );
    let replies = [nu("c", &read), done()];
    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["-s", "1", "go"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    let (read, failed) = result(&requests[1], "c");
    assert!(read.ends_with("\ncancelled\n") && !failed, "{read}");
    sandbox.remove();
}

#[test]
fn a_new_session_says_what_it_loaded() {
    let sandbox = Sandbox::new("ui-loaded");
    let skill = sandbox.root.join("config/fi/skills/platypus");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "---\ndescription: d\n---\n").unwrap();
    fs::write(sandbox.root.join("config/fi/AGENTS.md"), "text").unwrap();
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.shows("skills: platypus");
    terminal.type_in("hi\r");
    sandbox.api.request();
    sandbox.api.reply(done());
    settle(&terminal);
    terminal.type_in("/new\r");
    terminal.shows("session 2");
    terminal.shows("skills: platypus");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));

    let mut terminal = Terminal::start(sandbox.fi(&["-s", "1"]));
    settle(&terminal);
    let screen = terminal.screen();
    assert!(!screen.contains("platypus"), "{screen}");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}
