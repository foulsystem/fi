// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The binary importing sessions of pi, continuing them and searching them.

use std::{fs, os::unix::fs::symlink, path::Path};

use serde_json::{Value, json};

use super::{Sandbox, done, model, nu, result};

/// A line of a session of pi.
fn line(id: &str, parent: Option<&str>, second: u8, fields: Value) -> Value {
    let mut line = json!({
        "id": id, "parentId": parent, "timestamp": format!("2026-01-02T12:00:{second:02}Z"),
    });
    let Value::Object(fields) = fields else {
        return line;
    };
    line.as_object_mut().unwrap().extend(fields);
    line
}

pub(super) fn said(id: &str, parent: Option<&str>, second: u8, text: &str) -> Value {
    let message = json!({"role": "user", "content": text});
    line(
        id,
        parent,
        second,
        json!({"type": "message", "message": message}),
    )
}

/// A reply that makes the `calls`.
fn called(id: &str, parent: &str, second: u8, calls: &[&str]) -> Value {
    let content: Vec<Value> = calls
        .iter()
        .map(|call| {
            json!({"type": "toolCall", "id": call, "name": "bash", "arguments": {"command": "ls"}})
        })
        .collect();
    let message = json!({
        "role": "assistant", "provider": "p", "model": "m", "stopReason": "toolUse",
        "content": content,
    });
    line(
        id,
        Some(parent),
        second,
        json!({"type": "message", "message": message}),
    )
}

fn answered(id: &str, parent: &str, second: u8, call: &str) -> Value {
    let message = json!({"role": "toolResult", "toolCallId": call, "content": "a result"});
    line(
        id,
        Some(parent),
        second,
        json!({"type": "message", "message": message}),
    )
}

/// The file of the session `id`, started in `cwd`.
pub(super) fn write(path: &Path, id: &str, cwd: &Path, parent: Option<&Path>, lines: &[Value]) {
    let head = json!({
        "type": "session", "version": 3_i32, "id": id, "cwd": cwd,
        "timestamp": "2026-01-02T12:00:00Z", "parentSession": parent,
    });
    let text: String = std::iter::once(&head)
        .chain(lines)
        .map(|line| line.to_string() + "\n")
        .collect();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// What `fi import` says of the sessions, without what it left out.
fn counts(imported: u8, replaced: u8, skipped: u8, kept: u8, failed: u8) -> String {
    format!(
        "imported: {imported}\nreplaced: {replaced}\nskipped: {skipped}\n\
         continued by fi, left as they are: {kept}\nfailed: {failed}\n"
    )
}

/// The ids of the blocks of `kind` of a message, under `key`.
fn ids(message: &Value, kind: &str, key: &str) -> Vec<String> {
    message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some(kind))
        .map(|block| block.get(key).unwrap().as_str().unwrap().to_owned())
        .collect()
}

/// Whether the message after each call of the request has its result, as the API wants.
fn every_call_is_answered(request: &str) -> bool {
    let request: Value = serde_json::from_str(request).unwrap();
    let messages: &Vec<Value> = request.get("messages").and_then(Value::as_array).unwrap();
    messages.iter().enumerate().all(|(index, message)| {
        let calls = ids(message, "tool_use", "id");
        calls.is_empty()
            || messages
                .get(index + 1)
                .is_some_and(|next| ids(next, "tool_result", "tool_use_id") == calls)
    })
}

#[test]
fn an_imported_session_continues_with_a_request_the_api_accepts() {
    let sandbox = Sandbox::new("import-continued");
    let file = sandbox.root.join("pi/s.jsonl");
    let lines = [
        said("a", None, 1, "please list the files"),
        called("b", "a", 2, &["c|1", "c2"]),
        answered("c", "b", 3, "c|1"),
        said("d", Some("c"), 4, "and again"),
        // Nothing follows it.
        called("e", "d", 5, &["c3"]),
    ];
    write(&file, "s1", &sandbox.work, None, &lines);
    let path = file.to_str().unwrap();
    let (code, out, progress) = sandbox.ended(&["import", path]);
    assert_eq!(code, Some(0_i32), "{progress}");
    assert_eq!(out, counts(1, 0, 0, 0, 0));
    assert_eq!(progress, format!("1/1: {path}\n"));

    // `-c` leaves it out: it has no system prompt yet.
    let (code, _, said_) = sandbox.ended(&["-c", "go on"]);
    assert_eq!(code, Some(1_i32));
    assert!(said_.contains("no session in"), "{said_}");

    // It has the configured model, and then keeps it.
    let config = sandbox.root.join("config/fi/config.toml");
    fs::write(&config, "model = \"claude-haiku-5-5\"\n").unwrap();
    let (code, said_, requests) = sandbox.answered(
        &mut sandbox.fi(&["-s", "1", "go on"]),
        &[nu("t1", "recall --all 'list files'"), done()],
    );
    assert_eq!(code, Some(0_i32), "{said_}");
    for request in &requests {
        assert!(every_call_is_answered(request), "{request}");
    }
    let first: Value = serde_json::from_str(&requests[0]).unwrap();
    let system = first.get("system").unwrap().to_string();
    assert!(system.contains("You are fi"), "{system}");
    let tools = first.get("tools").unwrap().to_string();
    assert!(tools.contains("recall --all"), "{tools}");
    assert_eq!(
        result(&requests[0], "c3"),
        ("interrupted, outcome unknown".to_owned(), true)
    );
    assert_eq!(result(&requests[0], "c_1"), ("a result".to_owned(), false));
    let (found, failed) = result(&requests[1], "t1");
    assert!(!failed, "{found}");
    assert!(found.contains("please list the files"), "{found}");

    // Now it is one of fi.
    fs::remove_file(&config).unwrap();
    let (code, said_, more) = sandbox.answered(&mut sandbox.fi(&["-c", "more"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said_}");
    assert!(said_.contains(", claude-haiku-5-5"), "{said_}");
    for request in requests.iter().chain(&more) {
        assert_eq!(model(request), "claude-haiku-5-5");
    }

    let (_, out, _) = sandbox.ended(&["import", path]);
    assert_eq!(out, counts(0, 0, 1, 0, 0));
    let mut grown = lines.to_vec();
    grown.push(said("f", Some("e"), 6, "from pi"));
    write(&file, "s1", &sandbox.work, None, &grown);
    let (code, out, progress) = sandbox.ended(&["import", path]);
    assert_eq!(code, Some(0_i32), "{progress}");
    assert_eq!(out, counts(0, 0, 0, 1, 0));
    assert!(
        progress.contains("session 1 is left as it is: fi continued it"),
        "{progress}"
    );
    assert!(!sandbox.entries().contains("from pi"));
    sandbox.remove();
}

#[test]
fn an_imported_session_whose_directory_is_gone_stays_as_it_was() {
    let sandbox = Sandbox::new("import-gone");
    let gone = sandbox.root.join("gone");
    let file = sandbox.root.join("pi/s.jsonl");
    write(&file, "s1", &gone, None, &[said("a", None, 1, "hi")]);
    let projects = sandbox.root.join("projects.json");
    let list = json!([{"cwd": gone, "remote": "git@host:owner/app.git"}]);
    fs::write(&projects, list.to_string()).unwrap();
    let (code, _, said_) = sandbox.ended(&[
        "import",
        "--projects",
        projects.to_str().unwrap(),
        file.to_str().unwrap(),
    ]);
    assert_eq!(code, Some(0_i32), "{said_}");
    let (_, listed, _) = sandbox.ended(&["project"]);
    assert!(listed.contains("owner/app"), "{listed}");

    let before = sandbox.entries();
    let (code, _, said_) = sandbox.ended(&["-s", "1", "go on"]);
    assert_eq!(code, Some(1_i32));
    assert!(said_.contains("is not a directory any more"), "{said_}");
    assert_eq!(sandbox.entries(), before);
    sandbox.remove();
}

#[test]
fn a_folder_is_imported_file_by_file_and_says_what_it_could_not() {
    let sandbox = Sandbox::new("import-folder");
    let folder = sandbox.root.join("pi");
    let work = &sandbox.work;
    let parent = folder.join("a.jsonl");
    write(
        &parent,
        "parent",
        work,
        None,
        &[
            said("a", None, 1, "one"),
            line("m", Some("a"), 2, json!({"type": "model_change"})),
        ],
    );
    let broken = format!("{}{{secret words\n", fs::read_to_string(&parent).unwrap());
    fs::write(&parent, broken).unwrap();
    let child = folder.join("sub/b.jsonl");
    write(
        &child,
        "child",
        work,
        Some(&parent),
        &[said("a", None, 1, "two")],
    );
    fs::write(folder.join("bad.jsonl"), "{}\n").unwrap();
    fs::write(
        folder.join("old.jsonl"),
        "{\"type\":\"session\",\"version\":2}\n",
    )
    .unwrap();
    fs::write(folder.join("note.txt"), "not a session").unwrap();
    symlink(&folder, folder.join("sub/loop")).unwrap();

    let missing = sandbox.root.join("missing.jsonl");
    let (code, out, said_) = sandbox.ended(&[
        "import",
        folder.to_str().unwrap(),
        missing.to_str().unwrap(),
    ]);
    assert_eq!(code, Some(1_i32), "{said_}");
    assert_eq!(
        out,
        format!("{}left out, model_change: 1\n", counts(2, 0, 0, 0, 3))
    );
    let has = |part: String| assert!(said_.contains(&part), "{part}\nin\n{said_}");
    has("1/5: ".to_owned());
    has(format!(
        "warning: {}: line 4 is broken and left out",
        parent.display()
    ));
    has(format!(
        "error: {}: not a session of pi: it has no header",
        folder.join("bad.jsonl").display()
    ));
    has(format!(
        "error: {}: a session of pi of version 2: fi reads version 3",
        folder.join("old.jsonl").display()
    ));
    has(format!(
        "error: {}: cannot read it\ncaused by: ",
        missing.display()
    ));
    assert!(!said_.contains("secret words"), "{said_}");
    sandbox.remove();
}

#[test]
fn a_list_of_projects_that_is_wrong_imports_nothing() {
    let sandbox = Sandbox::new("import-projects");
    let file = sandbox.root.join("pi/s.jsonl");
    write(
        &file,
        "s1",
        &sandbox.work,
        None,
        &[said("a", None, 1, "hi")],
    );
    let projects = sandbox.root.join("projects.json");
    for (list, error) in [
        (None, "cannot read"),
        (Some("{}"), "is not a list of"),
        (
            Some(r#"[{"cwd": "/w", "remote": "/srv/app", "more": 1}]"#),
            "is not a list of",
        ),
        (
            Some(r#"[{"cwd": "/w", "remote": "/srv/app"}]"#),
            "the remote of /w in --projects names no repository",
        ),
    ] {
        if let Some(list) = list {
            fs::write(&projects, list).unwrap();
        }
        let (code, out, said_) = sandbox.ended(&[
            "import",
            "--projects",
            projects.to_str().unwrap(),
            file.to_str().unwrap(),
        ]);
        assert_eq!(code, Some(1_i32), "{said_}");
        assert!(said_.contains(error), "{said_}");
        assert_eq!(out, "");
    }
    let (code, _, said_) = sandbox.ended(&["entries", "1"]);
    assert_eq!(code, Some(1_i32), "{said_}");
    sandbox.remove();
}

#[test]
fn every_session_is_searched() {
    let sandbox = Sandbox::new("search");
    let folder = sandbox.root.join("pi");
    let other = sandbox.root.join("other");
    write(
        &folder.join("a.jsonl"),
        "a",
        &sandbox.work,
        None,
        &[said("a", None, 1, "a needle here")],
    );
    write(
        &folder.join("b.jsonl"),
        "b",
        &other,
        None,
        &[said("a", None, 1, "another needle")],
    );
    let (code, _, said_) = sandbox.ended(&["import", folder.to_str().unwrap()]);
    assert_eq!(code, Some(0_i32), "{said_}");

    let search = |args: &[&str]| {
        let args: Vec<&str> = ["search"].iter().chain(args).copied().collect();
        let (code, out, said) = sandbox.ended(&args);
        assert_eq!(code, Some(0_i32), "{said}");
        out
    };
    let first = "1  2026-01-02  work  a needle here\n  a needle here\n";
    let second = "2  2026-01-02  other  another needle\n  another needle\n";
    assert_eq!(search(&["needle", "--limit", "1"]).lines().count(), 2);
    let both = search(&["needle"]);
    assert!(both.contains(first) && both.contains(second), "{both}");
    assert_eq!(search(&["needle", "--project", "1"]), first);
    assert_eq!(search(&["needle", "--since", "2026-01-03"]), "");
    assert_eq!(search(&["haystack"]), "");
    let json = search(&["another", "--json"]);
    let hit: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        hit,
        json!({
            "session": 2_i32, "entry": 2_i32, "date": "2026-01-02", "project": "other",
            "title": "another needle", "excerpt": "another needle",
        })
    );

    let (code, lines, said_) = sandbox.ended(&["entries", "--entry", "2"]);
    assert_eq!(code, Some(0_i32), "{said_}");
    assert!(lines.contains("another needle"), "{lines}");
    let (code, _, said_) = sandbox.ended(&["entries", "--entry", "9"]);
    assert_eq!(code, Some(1_i32));
    assert!(said_.contains("no entry 9"), "{said_}");
    let (code, _, said_) = sandbox.ended(&["search", "needle", "--project", "9"]);
    assert_eq!(code, Some(1_i32));
    assert!(said_.contains("no project 9"), "{said_}");
    sandbox.remove();
}
