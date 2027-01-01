// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A test server, described in `mcp.toml`, and the sessions that use it.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde_json::{Value, json, value::RawValue};

use super::{
    super::{
        Sandbox, called, done, nu,
        pty::{Terminal, wait_for},
        result,
        ui::settle,
    },
    describe, tools,
};

/// What only the server and the model may see.
const MARKER: &str = "s3cret";

/// The table of the server `a`, whose files go to the folder that is returned.
fn server(sandbox: &Sandbox) -> (String, PathBuf) {
    let folder = sandbox.root.join("a");
    fs::create_dir_all(&folder).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/fi-mcp/tests/server.sh");
    let text = format!(
        "[a]\ncommand = 'sh'\nargs = ['{}', '{}', 'new']\n",
        script.display(),
        folder.display()
    );
    (text, folder)
}

/// How many times the server of `folder` started.
fn starts(folder: &Path) -> usize {
    let started = fs::read_to_string(folder.join("started")).unwrap_or_default();
    started.lines().count()
}

/// Waits until no process of the server of `folder` is left.
fn gone(folder: &Path) {
    let started = fs::read_to_string(folder.join("started")).unwrap();
    for pid in started.split_whitespace() {
        let runs = || {
            let sent = Command::new("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status();
            sent.unwrap().success()
        };
        wait_for(|| !runs());
    }
}

/// The bytes of the field `name` of a request.
fn field(request: &str, name: &str) -> String {
    let mut fields: std::collections::BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(request).unwrap();
    fields.remove(name).unwrap().get().to_owned()
}

fn hello(call: &str) -> String {
    called(call, "mcp__a__hello", &json!({}))
}

#[test]
fn a_session_calls_a_server_and_keeps_the_tools_it_started_with() {
    let sandbox = Sandbox::new("mcp-kept");
    let (text, folder) = server(&sandbox);
    describe(&sandbox, &format!("{text}[b]\ncommand = '/nowhere'\n"));
    fs::write(folder.join("tools"), "hello old").unwrap();
    let (code, said, first) = sandbox.answered(&mut sandbox.fi(&["go"]), &[hello("x"), done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert!(
        said.contains("MCP server b: cannot start /nowhere"),
        "{said}"
    );
    assert_eq!(tools(&first[0]), ["mcp__a__hello", "mcp__a__old"]);
    let system = field(&first[0], "system");
    assert!(system.contains("MCP servers: a. Search"), "{system}");
    assert_eq!(result(&first[1], "x"), ("hello".to_owned(), false));
    assert_eq!(starts(&folder), 1);
    gone(&folder);

    fs::write(folder.join("tools"), "hello new").unwrap();
    let (code, said, second) = sandbox.answered(&mut sandbox.fi(&["-c", "more"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(starts(&folder), 1);
    for name in ["tools", "system"] {
        assert_eq!(field(&second[0], name), field(&first[0], name));
    }

    let replies = [hello("y"), done()];
    let (code, said, third) = sandbox.answered(&mut sandbox.fi(&["-c", "again"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(result(&third[1], "y"), ("hello".to_owned(), false));
    assert_eq!(starts(&folder), 2);
    gone(&folder);
    sandbox.remove();
}

#[test]
fn a_new_session_of_the_ui_has_the_tools_there_are_now() {
    let sandbox = Sandbox::new("mcp-ui");
    sandbox.session();
    let (text, folder) = server(&sandbox);
    describe(&sandbox, &format!("{text}[b]\ncommand = '/nowhere'\n"));
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.shows("MCP server b: cannot start");
    let ask = |terminal: &mut Terminal, shown: &str| {
        terminal.shows(shown);
        terminal.type_in("hi\r");
        let request = sandbox.api.request();
        sandbox.api.reply(done());
        settle(terminal);
        tools(&request).len()
    };
    terminal.type_in("/new\r");
    assert_eq!(ask(&mut terminal, "session 3"), 4);
    terminal.type_in("/resume\r");
    terminal.shows("this project");
    terminal.type_in("go\r");
    assert_eq!(ask(&mut terminal, "session 1"), 0);
    terminal.type_in("/new\r");
    assert_eq!(ask(&mut terminal, "session 4"), 4);
    assert_eq!(starts(&folder), 1);
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    gone(&folder);
    sandbox.remove();
}

#[test]
fn no_server_is_left_after_a_signal_or_a_failed_start() {
    let sandbox = Sandbox::new("mcp-left");
    let (text, folder) = server(&sandbox);
    describe(&sandbox, &text);
    let mut fi = sandbox
        .fi(&["go"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    sandbox.api.request();
    sandbox.api.reply(called("x", "mcp__a__slow", &json!({})));
    let got = || fs::read_to_string(folder.join("got")).unwrap_or_default();
    wait_for(|| got().contains("tools/call"));
    let signal = Command::new("kill")
        .args(["-INT", &fi.id().to_string()])
        .status();
    assert!(signal.unwrap().success());
    assert_eq!(fi.wait().unwrap().code(), Some(130_i32));
    assert!(got().contains("notifications/cancelled"));
    gone(&folder);

    // Its prompt cannot be made.
    fs::create_dir(sandbox.root.join("config/fi/AGENTS.md")).unwrap();
    let (code, _, said) = sandbox.ended(&["go"]);
    assert_eq!(code, Some(1_i32), "{said}");
    assert_eq!(starts(&folder), 2);
    gone(&folder);
    sandbox.remove();
}

#[test]
fn a_login_that_cannot_be_and_a_logout_say_so() {
    let sandbox = Sandbox::new("mcp-login");
    let (text, folder) = server(&sandbox);
    let ended = |args: &[&str]| {
        let (code, out, said) = sandbox.ended(&[&["mcp"], args].concat());
        assert_eq!(out, "");
        (code, said)
    };
    let logout = (Some(0_i32), "not logged in to a\n".to_owned());
    let none = (Some(1_i32), "error: there is no server \"a\"\n".to_owned());
    assert_eq!(ended(&["login", "a"]), none);
    // The login of a server that is described no more can be forgotten.
    assert_eq!(ended(&["logout", "a"]), logout);
    describe(&sandbox, &text);
    assert_eq!(ended(&["logout", "a"]), logout);
    let (code, said) = ended(&["logout", "../a"]);
    assert_eq!(code, Some(1_i32), "{said}");

    let login = sandbox.root.join("data/fi/mcp/a.json");
    fs::create_dir_all(login.parent().unwrap()).unwrap();
    fs::write(&login, "broken").unwrap();
    let logout = (Some(0_i32), "logged out of a\n".to_owned());
    assert_eq!(ended(&["logout", "a"]), logout);
    assert!(!login.exists());
    assert_eq!(starts(&folder), 0);
    sandbox.remove();
}

#[test]
fn a_broken_file_leaves_no_session() {
    let sandbox = Sandbox::new("mcp-broken");
    describe(&sandbox, "[a]\ncomand = 'x'");
    let (code, _, said) = sandbox.ended(&["go"]);
    assert_eq!(code, Some(1_i32), "{said}");
    assert!(said.contains("line 2: unknown field `comand`"), "{said}");
    assert!(!sandbox.root.join("data").exists());
    sandbox.remove();
}

#[test]
fn the_log_has_nothing_of_what_a_server_is_given_or_says() {
    let sandbox = Sandbox::new("mcp-log");
    let (text, _) = server(&sandbox);
    describe(
        &sandbox,
        &format!(
            "{text}env = {{ MARK = '{MARKER}' }}\n\
             [b]\nurl = 'http://127.0.0.1:1/{MARKER}'\nheaders = {{ X = '{MARKER}' }}\n"
        ),
    );
    let logins = sandbox.root.join("data/fi/mcp");
    fs::create_dir_all(&logins).unwrap();
    let login = json!({
        "url": format!("http://127.0.0.1:1/{MARKER}"),
        "client_secret": MARKER,
        "credentials": {
            "client_id": "fi",
            "token_response": {
                "access_token": MARKER, "refresh_token": MARKER, "token_type": "bearer",
            },
        },
    });
    fs::write(logins.join("b.json"), login.to_string()).unwrap();
    let call = |call, tool| called(call, tool, &json!({ "text": MARKER }));
    let replies = [
        call("x", "mcp__a__hello"),
        call("y", "mcp__a__fail"),
        done(),
    ];
    let mut fi = sandbox.fi(&["go"]);
    let (code, said, requests) = sandbox.answered(fi.env("FI_LOG", "trace"), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    assert!(said.contains("other users can read"), "{said}");
    // The login was read. The calls show their input, and this line nothing.
    let b = said.lines().find(|line| line.starts_with("MCP server b"));
    let b = b.unwrap();
    assert!(
        b.contains("cannot ask how to log in") && !b.contains(MARKER),
        "{said}"
    );
    assert_eq!(result(&requests[1], "x").0, format!("hello{MARKER}"));
    let (why, failed) = result(&requests[2], "y");
    assert!(
        failed && why.contains(&format!("it failed{MARKER}")),
        "{why}"
    );

    let logs = fs::read_dir(sandbox.root.join("state/fi/log")).unwrap();
    let log: String = logs
        .map(|file| fs::read_to_string(file.unwrap().path()).unwrap())
        .collect();
    assert!(!log.contains(MARKER), "{log}");
    let connected: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|line: &Value| line["span"]["name"] == "mcp_connect" && line["message"] == "close")
        .collect();
    assert_eq!(connected.len(), 2, "{log}");
    // It lasts as long as the connecting, not as the server.
    let place = |name| log.rfind(&format!(r#""name":"{name}""#));
    assert!(place("mcp_connect") < place("prompt"), "{log}");
    sandbox.remove();
}

#[cfg(feature = "subagents")]
#[test]
fn a_child_calls_the_server_of_its_parent() {
    let sandbox = Sandbox::new("mcp-child");
    let (text, folder) = server(&sandbox);
    describe(&sandbox, &text);
    super::super::subagents::set(&sandbox, true);
    let start = called("d", "delegate", &json!({ "task": "look" }));
    let fi = sandbox.fi(&["go"]).spawn().unwrap();
    let [_, child] = super::super::subagents::present::answer(
        &sandbox,
        &[start, done(), done()],
        &[hello("x"), done()],
    );
    let (code, _, said) = super::super::finish(fi);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(result(&child[1], "x"), ("hello".to_owned(), false));
    assert_eq!(starts(&folder), 1);
    gone(&folder);
    sandbox.remove();
}

#[test]
fn commands_get_the_variable_that_a_server_takes() {
    let sandbox = Sandbox::new("mcp-variable");
    let (text, folder) = server(&sandbox);
    describe(
        &sandbox,
        &format!("{text}env = {{ MINE = {{ env = 'TOKEN' }} }}\n"),
    );
    let mut fi = sandbox.fi(&["go"]);
    let replies = [nu("x", "$env.TOKEN"), done()];
    let (code, said, requests) = sandbox.answered(fi.env("TOKEN", "kept"), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    assert!(result(&requests[1], "x").0.contains("kept"));
    let env = fs::read_to_string(folder.join("env")).unwrap();
    assert!(
        env.contains("MINE=kept") && !env.contains("ANTHROPIC_API_KEY"),
        "{env}"
    );
    sandbox.remove();
}
