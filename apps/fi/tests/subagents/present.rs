// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A root and its children in one process, against the API of the test.

use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
};

use fi_core::Model;
use fi_store::Store;
use serde_json::{Value, json, value::RawValue};

use super::{
    super::{
        Sandbox, called, done, failed, finish, model, nu,
        pty::{Terminal, wait_for},
        result,
    },
    set,
};

/// Whether the root sent a request, whose first message is `go`, and not a child.
fn is_root(request: &str) -> bool {
    let request: Value = serde_json::from_str(request).unwrap();
    request["messages"][0]["content"][0]["text"] == "go"
}

/// The texts of the messages after the last response in a request.
fn news(request: &str) -> Vec<String> {
    let request: Value = serde_json::from_str(request).unwrap();
    let messages = request["messages"].as_array().unwrap().iter().rev();
    let mut texts: Vec<String> = messages
        .take_while(|message| message["role"] != "assistant")
        .filter_map(|message| Some(message["content"][0]["text"].as_str()?.to_owned()))
        .collect();
    texts.reverse();
    texts
}

/// Answers the requests of the root with `root`, and those of its children with `children`, each in
/// order, and returns both. Which comes first is not known.
pub(crate) fn answer(sandbox: &Sandbox, root: &[String], children: &[String]) -> [Vec<String>; 2] {
    let mut asked = [Vec::new(), Vec::new()];
    for _ in 0..root.len() + children.len() {
        let request = sandbox.api.request();
        let [ref mut of_root, ref mut of_children] = asked;
        let (asked, replies) = if is_root(&request) {
            (of_root, root)
        } else {
            (of_children, children)
        };
        sandbox.api.reply(replies[asked.len()].clone());
        asked.push(request);
    }
    asked
}

/// A root that waits for two children, each in a command that would last a minute, and the files with
/// the processes of these.
fn working(sandbox: &Sandbox) -> (Child, [PathBuf; 2]) {
    set(sandbox, true);
    let fi = sandbox
        .fi(&["go"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = |call| called(call, "delegate", &json!({ "task": "look" }));
    let sleep = |file| nu("n", &format!("^sh -c 'echo $$ > {file}; exec sleep 60'"));
    answer(
        sandbox,
        &[start("a"), start("b"), done()],
        &[sleep("one"), sleep("two")],
    );
    let files = ["one", "two"].map(|name| sandbox.work.join(name));
    for file in &files {
        wait_for(|| fs::read_to_string(file).is_ok_and(|pid| pid.ends_with('\n')));
    }
    (fi, files)
}

/// Whether the process in `file` got `signal`.
fn kill(signal: &str, file: &PathBuf) -> bool {
    let pid = fs::read_to_string(file).unwrap();
    let sent = Command::new("kill")
        .args([signal, pid.trim()])
        .stderr(Stdio::null())
        .status();
    sent.unwrap().success()
}

/// Goes on with the last session, first with `args`, and returns what is new in the first request:
/// all there is to tell is told once.
fn told_once(sandbox: &Sandbox, args: &[&str]) -> Vec<String> {
    let go_on = |args: &[&str]| {
        let (code, said, requests) = sandbox.answered(&mut sandbox.fi(args), &[done()]);
        assert_eq!(code, Some(0_i32), "{said}");
        assert!(said.contains("session 1,"), "{said}");
        news(&requests[0])
    };
    let told = go_on(args);
    assert_eq!(go_on(&["-c", "again"]), ["again"]);
    told
}

#[test]
fn a_child_works_in_its_directory_and_wakes_its_parent() {
    let sandbox = Sandbox::new("child");
    set(&sandbox, true);
    let there = sandbox.work.join("sub");
    fs::create_dir(&there).unwrap();
    let fi = sandbox.fi(&["go"]).spawn().unwrap();
    let start = called("d", "delegate", &json!({ "task": "look", "cwd": "sub" }));
    let [root, child] = answer(
        &sandbox,
        &[start, done(), done()],
        &[nu("n", "$env.PWD"), done()],
    );
    let (code, _, said) = finish(fi);
    assert_eq!(code, Some(0_i32), "{said}");
    let started = format!("session 2 started in {}", there.display());
    assert_eq!(result(&root[1], "d"), (started, false));
    assert_eq!(
        result(&child[1], "n").0.trim_end(),
        there.display().to_string()
    );
    let report = news(&root[2]).concat();
    assert!(
        report.contains("ession 2") && report.contains("ok"),
        "{report}"
    );
    sandbox.remove();
}

#[test]
fn a_child_keeps_the_model_it_was_given_though_its_request_failed() {
    let sandbox = Sandbox::new("child-model");
    set(&sandbox, true);
    let listed = Model {
        id: "m".to_owned(),
        name: "M".to_owned(),
        context_window: None,
        max_output: None,
        released_at: None,
        retires_at: None,
        details: RawValue::from_string("{}".to_owned()).unwrap(),
    };
    let store = Store::open(&sandbox.root.join("data/fi")).unwrap();
    store.set_models("anthropic", &[listed]).unwrap();
    let start = |call, model| {
        let input = json!({ "task": "look", "model": model });
        called(call, "delegate", &input)
    };
    let send = json!({ "task": "again", "session": 2_u8 });
    let fi = sandbox.fi(&["go"]).spawn().unwrap();
    let [root, child] = answer(
        &sandbox,
        &[
            start("a", "x"),
            start("b", "m"),
            done(),
            called("c", "delegate", &send),
            done(),
            done(),
        ],
        &[failed(), done()],
    );
    let (code, _, said) = finish(fi);
    assert_eq!(code, Some(0_i32), "{said}");
    let refused = "no model x: there are m".to_owned();
    assert_eq!(result(&root[1], "a"), (refused, true));
    assert!(news(&root[3]).concat().contains("boom"), "{}", root[3]);
    let again = "session 2 goes on".to_owned();
    assert_eq!(result(&root[4], "c"), (again, false));
    assert_ne!(model(&root[0]), "m");
    assert!(child.iter().all(|asked| model(asked) == "m"));
    sandbox.remove();
}

#[test]
fn a_child_is_trusted_as_its_parent_is() {
    let sandbox = Sandbox::new("children-trust");
    set(&sandbox, true);
    fs::write(sandbox.work.join("AGENTS.md"), "the instructions").unwrap();
    // What the call answers, and whether the child has the instructions.
    let delegated = || {
        let start = called("d", "delegate", &json!({ "task": "look" }));
        let [root, child] = answer(&sandbox, &[start, done(), done()], &[done()]);
        let instructed = child[0].contains("the instructions");
        assert_eq!(root[0].contains("the instructions"), instructed);
        (result(&root[1], "d").0, instructed)
    };
    let started = |id: u8| format!("session {id} started in {}", sandbox.work.display());

    let fi = sandbox.fi(&["go"]).spawn().unwrap();
    let (said, instructed) = delegated();
    assert_eq!(finish(fi).0, Some(0_i32));
    let note = said.strip_prefix(&started(2)).unwrap();
    assert!(note.contains("AGENTS.md") && !instructed, "{said}");

    let mut terminal = Terminal::spawn(sandbox.fi(&["go"]));
    wait_for(|| terminal.said().contains("yes, this time"));
    terminal.type_in("o\r");
    assert_eq!(delegated(), (started(4), true));
    assert_eq!(terminal.child.wait().unwrap().code(), Some(0_i32));
    sandbox.remove();
}

#[test]
fn a_signal_stops_the_children_and_their_commands() {
    let sandbox = Sandbox::new("children-stop");
    let (mut fi, files) = working(&sandbox);
    let sent = Command::new("kill")
        .args(["-INT", &fi.id().to_string()])
        .status();
    assert!(sent.unwrap().success());
    assert_eq!(fi.wait().unwrap().code(), Some(130_i32));
    assert!(files.iter().all(|file| !kill("-0", file)), "one still runs");

    let told = told_once(&sandbox, &["-c", "more"]);
    assert_eq!(told.len(), 3, "{told:?}");
    assert_eq!(told[2], "more");
    sandbox.remove();
}

/// Types `text` in a UI that waits, which starts a child whose command would last a minute, and
/// returns the file with the process of that.
fn start_child(sandbox: &Sandbox, terminal: &mut Terminal, text: &str) -> PathBuf {
    let file = sandbox.work.join(text);
    let _none = fs::remove_file(&file);
    terminal.type_in(&format!("{text}\r"));
    let start = called(text, "delegate", &json!({ "task": "look" }));
    let sleep = format!("^sh -c 'echo $$ > {text}; exec sleep 60'");
    answer(sandbox, &[start, done()], &[nu("n", &sleep)]);
    wait_for(|| fs::read_to_string(&file).is_ok_and(|pid| pid.ends_with('\n')));
    terminal.shows("1 agent ");
    file
}

#[test]
fn the_ui_goes_on_with_a_report_by_itself() {
    let sandbox = Sandbox::new("children-ui");
    set(&sandbox, true);
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    let file = start_child(&sandbox, &mut terminal, "go");
    terminal.type_in("/agents\r");
    terminal.shows("2 look  working");
    terminal.type_in("\r");
    terminal.shows("exec sleep 60");
    assert!(kill("-9", &file), "it has ended");
    let [root, _] = answer(&sandbox, &[done()], &[done()]);
    terminal.shows("agent 2, done, ");
    terminal.type_in("\u{1b}");
    terminal.shows("2 look  done");
    terminal.type_in("\u{1b}");
    let told = news(&root[0]);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("report of session 2, done: look"));
    terminal.shows("report of session 2, done: look (1 line");
    wait_for(|| !terminal.screen().contains("1 agent"));
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    sandbox.remove();
}

#[test]
fn the_ui_stops_the_children_when_it_is_asked_and_when_it_ends() {
    let sandbox = Sandbox::new("children-ui-stop");
    set(&sandbox, true);
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    let file = start_child(&sandbox, &mut terminal, "go");
    terminal.type_in("/stop\r");
    wait_for(|| !terminal.screen().contains("1 agent"));
    assert!(!kill("-0", &file), "it still runs");
    terminal.type_in("/stop\r");
    terminal.shows("no agent works");

    // The report of what was stopped came with a message, not by itself.
    terminal.type_in("more\r");
    let [root, _] = answer(&sandbox, &[done()], &[]);
    let told = news(&root[0]);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[0].starts_with("report of session 2, stopped: look"));
    assert_eq!(told[1], "more");

    let file = start_child(&sandbox, &mut terminal, "last");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    assert!(!kill("-0", &file), "it still runs");
    sandbox.remove();
}

#[test]
fn a_parent_that_was_killed_hears_once_of_each_child() {
    let sandbox = Sandbox::new("children-killed");
    let (mut fi, files) = working(&sandbox);
    fi.kill().unwrap();
    fi.wait().unwrap();
    assert!(files.iter().all(|file| kill("-9", file)), "one has ended");

    // What they did is enough to go on with.
    let told = told_once(&sandbox, &["-c"]);
    assert_eq!(told.len(), 2, "{told:?}");
    let mut ends = told.iter();
    assert!(ends.all(|end| end.contains("interrupted")), "{told:?}");
    let (code, _, said) = sandbox.ended(&["-c"]);
    assert_ne!(code, Some(0_i32), "nothing is left to go on with: {said}");
    sandbox.remove();
}
