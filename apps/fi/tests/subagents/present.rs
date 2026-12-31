// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A root and its children in one process, against the API of the test.

use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
};

use serde_json::{Value, json};

use super::{
    super::{Sandbox, called, done, finish, nu, pty::wait_for, result},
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
fn answer(sandbox: &Sandbox, root: &[String], children: &[String]) -> [Vec<String>; 2] {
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

/// Goes on with the last session twice, and returns what is new in the first of the two requests:
/// all there is to tell is told once.
fn told_once(sandbox: &Sandbox) -> Vec<String> {
    let go_on = |text| {
        let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["-c", text]), &[done()]);
        assert_eq!(code, Some(0_i32), "{said}");
        assert!(said.contains("session 1,"), "{said}");
        news(&requests[0])
    };
    let told = go_on("more");
    assert_eq!(go_on("again"), ["again"]);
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
fn a_signal_stops_the_children_and_their_commands() {
    let sandbox = Sandbox::new("children-stop");
    let (mut fi, files) = working(&sandbox);
    let sent = Command::new("kill")
        .args(["-INT", &fi.id().to_string()])
        .status();
    assert!(sent.unwrap().success());
    assert_eq!(fi.wait().unwrap().code(), Some(130_i32));
    assert!(files.iter().all(|file| !kill("-0", file)), "one still runs");

    let told = told_once(&sandbox);
    assert_eq!(told.len(), 3, "{told:?}");
    assert_eq!(told[2], "more");
    sandbox.remove();
}

#[test]
fn a_parent_that_was_killed_hears_once_of_each_child() {
    let sandbox = Sandbox::new("children-killed");
    let (mut fi, files) = working(&sandbox);
    fi.kill().unwrap();
    fi.wait().unwrap();
    assert!(files.iter().all(|file| kill("-9", file)), "one has ended");

    let told = told_once(&sandbox);
    assert_eq!(told.len(), 3, "{told:?}");
    let ends = told[..2].iter();
    assert!(
        ends.clone().all(|end| end.contains("interrupted")),
        "{told:?}"
    );
    assert_eq!(told[2], "more");
    sandbox.remove();
}
