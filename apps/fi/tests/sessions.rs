// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The binary continuing, branching and deleting sessions, and its UI, against an API of the
//! test.
#![expect(
    clippy::unwrap_used,
    reason = "the helpers of a test fail by a panic, as its body does"
)]

use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    net::{Shutdown, TcpListener, TcpStream},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::{self, Child, Command, Output, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

use pty::{LIMIT, wait_for};
use serde_json::{Value, json, value::RawValue};

mod import;
mod mcp;
#[path = "../../../crates/fi-tui/tests/pty/mod.rs"]
mod pty;
mod subagents;
mod ui;

/// An API that takes one request at a time: the test reads it, then gives the reply.
struct Api {
    url: String,
    requests: Receiver<String>,
    replies: Sender<String>,
}

impl Api {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (sent, requests) = mpsc::channel();
        let (replies, given) = mpsc::channel::<String>();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream: TcpStream = stream.unwrap();
                sent.send(body(&stream)).unwrap();
                let Ok(reply) = given.recv() else { return };
                // The program may have given the request up, so each may fail.
                drop(write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len(),
                ));
                drop(stream.shutdown(Shutdown::Write));
                // Closing with bytes unread would reset the connection.
                drop(io::copy(&mut stream, &mut io::sink()));
            }
        });
        Self {
            url,
            requests,
            replies,
        }
    }

    fn request(&self) -> String {
        self.requests.recv_timeout(LIMIT).unwrap()
    }

    fn reply(&self, events: String) {
        self.replies.send(events).unwrap();
    }
}

/// The body of the request on `stream`.
fn body(stream: &TcpStream) -> String {
    let mut reader = BufReader::new(stream);
    let mut length: usize = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body).unwrap();
    String::from_utf8(body).unwrap()
}

/// The events of a response of one block.
fn response(block: &Value, delta: &Value, stop: &str) -> String {
    let message = json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m", "content": [],
        "stop_reason": null, "stop_sequence": null,
        "usage": { "input_tokens": 10_u8, "output_tokens": 1_u8 },
    });
    let stopped = json!({ "stop_reason": stop, "stop_sequence": null });
    [
        ("message_start", json!({ "message": message })),
        (
            "content_block_start",
            json!({ "index": 0_u8, "content_block": block }),
        ),
        (
            "content_block_delta",
            json!({ "index": 0_u8, "delta": delta }),
        ),
        ("content_block_stop", json!({ "index": 0_u8 })),
        (
            "message_delta",
            json!({ "delta": stopped, "usage": { "output_tokens": 5_u8 } }),
        ),
        ("message_stop", json!({})),
    ]
    .into_iter()
    .map(|(kind, mut data)| {
        let fields = data.as_object_mut().unwrap();
        fields.insert("type".to_owned(), kind.into());
        format!("event: {kind}\ndata: {data}\n\n")
    })
    .collect::<Vec<String>>()
    .concat()
}

/// A response that ends the prompt.
fn done() -> String {
    response(
        &json!({ "type": "text", "text": "" }),
        &json!({ "type": "text_delta", "text": "ok" }),
        "end_turn",
    )
}

/// A response that fails.
fn failed() -> String {
    "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\
     \"message\":\"boom\"}}\n\n"
        .to_owned()
}

/// A response that calls `tool` with `input`.
fn called(call: &str, tool: &str, input: &Value) -> String {
    response(
        &json!({ "type": "tool_use", "id": call, "name": tool, "input": {} }),
        &json!({ "type": "input_json_delta", "partial_json": input.to_string() }),
        "tool_use",
    )
}

/// A response that calls `nu` with `command`.
fn nu(call: &str, command: &str) -> String {
    called(call, "nu", &json!({ "command": command }))
}

/// A response that reads the file `a`.
fn read_a(call: &str) -> String {
    called(call, "read", &json!({ "path": "a" }))
}

/// The texts of the result of `call` in a request.
fn texts(request: &str, call: &str) -> Vec<String> {
    let request: Value = serde_json::from_str(request).unwrap();
    let block: &Value = request
        .get("messages")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|message| message.get("content")?.as_array())
        .flatten()
        .find(|block| block.get("tool_use_id").and_then(Value::as_str) == Some(call))
        .unwrap();
    block
        .get("content")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|text| text.get("text").and_then(Value::as_str).unwrap().to_owned())
        .collect()
}

/// The blocks of the last message of a request, as texts.
fn last_message(request: &str) -> Vec<String> {
    let request: Value = serde_json::from_str(request).unwrap();
    let messages: &Vec<Value> = request.get("messages").and_then(Value::as_array).unwrap();
    messages
        .last()
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|block| {
            block
                .get("text")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// Whether the messages of each request start with the bytes of those of the one before.
fn grows(requests: &[String]) -> bool {
    let messages = |request: &String| {
        let mut fields: BTreeMap<String, Box<RawValue>> = serde_json::from_str(request).unwrap();
        fields.remove("messages").unwrap()
    };
    let all: Vec<Box<RawValue>> = requests.iter().map(messages).collect();
    all.iter()
        .zip(all.iter().skip(1))
        .all(|(one, next)| next.get().starts_with(one.get().strip_suffix(']').unwrap()))
}

/// The model that a request asks for.
fn model(request: &str) -> String {
    let request: Value = serde_json::from_str(request).unwrap();
    request
        .get("model")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned()
}

/// The lines of the file the tests read.
fn thirty_lines() -> String {
    let lines: Vec<String> = (1_u8..=30)
        .map(|number| format!("line number {number}\n"))
        .collect();
    lines.concat()
}

/// The text of the result of `call` in a request, and whether it says the call failed.
fn result(request: &str, call: &str) -> (String, bool) {
    let request: Value = serde_json::from_str(request).unwrap();
    let block: &Value = request
        .get("messages")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|message| message.get("content")?.as_array())
        .flatten()
        .find(|block| block.get("tool_use_id").and_then(Value::as_str) == Some(call))
        .unwrap();
    let content: &Value = block.get("content").unwrap();
    let text: &str = content
        .as_str()
        .or_else(|| content.get(0_usize)?.get("text")?.as_str())
        .unwrap();
    let failed = block.get("is_error") == Some(&Value::Bool(true));
    (text.to_owned(), failed)
}

/// The exit code of an ended `fi`, its stdout and its stderr.
fn finish(mut child: Child) -> (Option<i32>, String, String) {
    wait_for(|| child.try_wait().unwrap().is_some());
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (status.code(), text(stdout), text(stderr))
}

/// The directories of one test, with its API.
struct Sandbox {
    root: PathBuf,
    /// Where `fi` runs.
    work: PathBuf,
    api: Api,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("fi-sessions-{}-{name}", process::id()));
        drop(fs::remove_dir_all(&root));
        fs::create_dir_all(root.join("config/fi")).unwrap();
        fs::create_dir_all(root.join("work")).unwrap();
        // As `fi` reads its working directory.
        let root = fs::canonicalize(root).unwrap();
        Self {
            work: root.join("work"),
            root,
            api: Api::start(),
        }
    }

    fn fi(&self, args: &[&str]) -> Command {
        let mut command = self.command(Path::new(env!("CARGO_BIN_EXE_fi")));
        command.args(args);
        command
    }

    /// `program`, with the directories and the API of this test.
    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.work)
            .env_clear()
            // Where `just cov` wants the coverage of the program.
            .envs(env::var_os("LLVM_PROFILE_FILE").map(|file| ("LLVM_PROFILE_FILE", file)))
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("ANTHROPIC_API_KEY", "fake")
            .env("ANTHROPIC_BASE_URL", &self.api.url)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Runs `command` to its end, giving `replies` to its requests, which are returned.
    fn answered(
        &self,
        command: &mut Command,
        replies: &[String],
    ) -> (Option<i32>, String, Vec<String>) {
        let child = command.spawn().unwrap();
        let requests: Vec<String> = replies
            .iter()
            .map(|reply| {
                let request = self.api.request();
                self.api.reply(reply.clone());
                request
            })
            .collect();
        let (code, _, said) = finish(child);
        (code, said, requests)
    }

    /// Runs `fi` with `args` to its end, when it sends no request.
    fn ended(&self, args: &[&str]) -> (Option<i32>, String, String) {
        finish(self.fi(args).spawn().unwrap())
    }

    /// The lines of session 1.
    fn entries(&self) -> String {
        let (code, lines, said) = self.ended(&["entries", "1"]);
        assert_eq!(code, Some(0_i32), "{said}");
        lines
    }

    /// Answers a first prompt, in session 1.
    fn session(&self) {
        let (code, said, _) = self.answered(&mut self.fi(&["go"]), &[done()]);
        assert_eq!(code, Some(0_i32), "{said}");
    }

    fn remove(self) {
        assert!(self.api.requests.try_recv().is_err(), "a request too many");
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn commands_go_through_the_rtk_that_takes_them() {
    let sandbox = Sandbox::new("rtk");
    let script = sandbox.root.join("rtk.sh");
    // It takes every command, and only says which one it was given to run.
    fs::write(
        &script,
        "#!/bin/sh\nif [ \"$1\" = rewrite ]; then printf 'rtk %s' \"$3\"; else echo \"rtk ran $*\"; fi\n",
    )
    .unwrap();
    // Another process writes the program: a test that forks while it is open for writing here
    // would make running it fail.
    let installed = Command::new("install")
        .args(["-m", "755"])
        .args([&script, &sandbox.root.join("rtk")])
        .status()
        .unwrap();
    assert!(installed.success());
    let mut fi = sandbox.fi(&["go"]);
    fi.env("PATH", format!("{}:/usr/bin:/bin", sandbox.root.display()));
    let (code, said, requests) = sandbox.answered(&mut fi, &[nu("a", "^uname -s"), done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    let (ran, _) = result(&requests[1], "a");
    assert!(ran.contains("rtk ran uname -s"), "{ran}");
    sandbox.remove();
}

#[test]
fn a_session_killed_during_a_call_continues_at_once() {
    let sandbox = Sandbox::new("killed");
    let mut first = sandbox
        .fi(&["go"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    sandbox.api.request();
    sandbox
        .api
        .reply(nu("t1", "^sh -c 'echo $$ > pid; exec sleep 60'"));
    let file = sandbox.work.join("pid");
    wait_for(|| fs::read_to_string(&file).is_ok_and(|pid| pid.ends_with('\n')));
    first.kill().unwrap();
    first.wait().unwrap();

    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["-c"]), &[done()]);
    let pid = fs::read_to_string(&file).unwrap();
    let kill = |signal: &str| Command::new("kill").args([signal, pid.trim()]).status();
    assert!(kill("-0").unwrap().success(), "the sleep has ended");
    assert!(kill("-9").unwrap().success());
    assert_eq!(code, Some(0_i32), "{said}");
    let request: Value = serde_json::from_str(&requests[0]).unwrap();
    assert_eq!(request["messages"][1]["content"][0]["id"], "t1");
    assert_eq!(
        result(&requests[0], "t1"),
        ("interrupted, outcome unknown".to_owned(), true)
    );
    sandbox.remove();
}

#[test]
fn a_signal_to_stop_ends_the_command_too() {
    for signal in ["-INT", "-TERM"] {
        let sandbox = Sandbox::new(&format!("signal{signal}"));
        let mut fi = sandbox
            .fi(&["go"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        sandbox.api.request();
        sandbox
            .api
            .reply(nu("t1", "^sh -c 'echo $$ > pid; exec sleep 60'"));
        let file = sandbox.work.join("pid");
        wait_for(|| fs::read_to_string(&file).is_ok_and(|pid| pid.ends_with('\n')));
        let kill = |signal: &str, pid: &str| {
            let sent = Command::new("kill")
                .args([signal, pid.trim()])
                .stderr(Stdio::null())
                .status();
            sent.unwrap().success()
        };
        assert!(kill(signal, &fi.id().to_string()));
        assert_eq!(fi.wait().unwrap().code(), Some(130_i32), "{signal}");
        let pid = fs::read_to_string(&file).unwrap();
        wait_for(|| !kill("-0", &pid));
        sandbox.remove();
    }
}

#[test]
fn the_next_request_starts_with_the_bytes_of_the_last() {
    let sandbox = Sandbox::new("bytes");
    let rules = sandbox.root.join("config/fi/AGENTS.md");
    fs::write(&rules, "first rules").unwrap();
    let (_, _, first) = sandbox.answered(&mut sandbox.fi(&["go"]), &[done()]);
    fs::write(&rules, "other rules").unwrap();
    let (code, said, second) = sandbox.answered(&mut sandbox.fi(&["-c", "again"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");

    let fields = |request: &str| -> BTreeMap<String, Box<RawValue>> {
        serde_json::from_str(request).unwrap()
    };
    let (first, second) = (fields(&first[0]), fields(&second[0]));
    assert!(first["system"].get().contains("first rules"));
    for name in ["system", "tools"] {
        assert_eq!(first[name].get(), second[name].get());
    }
    let messages = first["messages"].get().strip_suffix(']').unwrap();
    assert!(
        second["messages"].get().starts_with(messages),
        "{messages}\n{}",
        second["messages"]
    );
    sandbox.remove();
}

#[test]
fn a_session_that_waits_for_its_reply_is_in_use() {
    let sandbox = Sandbox::new("in-use");
    let first = sandbox.fi(&["go"]).spawn().unwrap();
    sandbox.api.request();
    let before = sandbox.entries();

    let (code, _, said) = sandbox.ended(&["-c", "more"]);
    assert_eq!(code, Some(1_i32), "{said}");
    assert!(said.contains("error: session 1 is in use"), "{said}");
    assert_eq!(sandbox.entries(), before);

    sandbox.api.reply(done());
    let (code, _, said) = finish(first);
    assert_eq!(code, Some(0_i32), "{said}");
    sandbox.remove();
}

#[test]
fn a_prompt_out_of_turns_is_continued() {
    let sandbox = Sandbox::new("turns");
    fs::write(sandbox.root.join("config/fi/config.toml"), "max_turns = 1").unwrap();
    let (code, said, _) = sandbox.answered(&mut sandbox.fi(&["go"]), &[nu("t1", "1")]);
    assert_eq!(code, Some(3_i32), "{said}");
    assert!(
        said.ends_with("stopped: no turns are left; -c or -s without a prompt continues\n"),
        "{said}"
    );

    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["-c"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(result(&requests[0], "t1"), ("1\n".to_owned(), false));
    sandbox.remove();
}

#[test]
fn a_request_is_stored_with_the_commit_of_the_program() {
    let sandbox = Sandbox::new("commit");
    let database = sandbox.root.join("data/fi/fi.db");
    let read = format!(
        "open '{}' | query db 'select fi_version, fi_commit from request' | first | values | to json --raw",
        database.display()
    );
    let replies = [nu("t1", &read), done()];
    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["go"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    // Without git there is no commit.
    let stored = json!([env!("CARGO_PKG_VERSION"), option_env!("FI_COMMIT")]);
    assert_eq!(result(&requests[1], "t1"), (format!("{stored}\n"), false));
    sandbox.remove();
}

#[test]
fn the_first_command_of_a_continued_session_says_its_shell_is_new() {
    let sandbox = Sandbox::new("shell");
    fs::create_dir(sandbox.work.join("sub")).unwrap();
    let replies = [nu("t1", "cd sub"), done()];
    let (code, said, first) = sandbox.answered(&mut sandbox.fi(&["go"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    assert!(!first[1].contains("new shell in"), "{}", first[1]);

    let replies = [nu("t2", "pwd"), nu("t3", "pwd"), done()];
    let (code, said, second) = sandbox.answered(&mut sandbox.fi(&["-c", "where"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    let work = sandbox.work.display();
    let line = format!("new shell in {work}: earlier variables, definitions and cd are gone\n");
    assert_eq!(result(&second[1], "t2"), (format!("{line}{work}\n"), false));
    assert_eq!(result(&second[2], "t3"), (format!("{work}\n"), false));
    sandbox.remove();
}

#[test]
fn a_continued_session_keeps_its_effort() {
    let sandbox = Sandbox::new("effort");
    let config = sandbox.root.join("config/fi/config.toml");
    fs::write(&config, "effort = \"low\"").unwrap();
    sandbox.session();
    fs::write(&config, "effort = \"max\"").unwrap();
    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["-c", "again"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert!(
        said.starts_with("session 1, API key, low effort\n"),
        "{said}"
    );
    let request: Value = serde_json::from_str(requests.first().unwrap()).unwrap();
    assert_eq!(request.pointer("/output_config/effort").unwrap(), "low");
    assert!(!sandbox.entries().contains("max"), "{}", sandbox.entries());

    let (code, said, _) = sandbox.answered(&mut sandbox.fi(&["new"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert!(said.starts_with("session 2, API key\n"), "{said}");
    assert!(sandbox.ended(&["entries", "2"]).1.contains("max"));
    sandbox.remove();
}

#[test]
fn a_refused_resume_sends_and_stores_nothing() {
    let sandbox = Sandbox::new("refused");
    let none = format!("error: no session in {}\n", sandbox.work.display());
    for (args, error) in [
        (&["-c"][..], none.as_str()),
        (&["-c", "hi"], &none),
        (&["-s", "7"], "error: no session 7\n"),
        (&["-s", "7", "hi"], "error: no session 7\n"),
    ] {
        let (code, _, said) = sandbox.ended(args);
        assert_eq!((code, said.as_str()), (Some(1_i32), error));
    }
    let sessions = fs::read_dir(sandbox.root.join("data/fi/sessions")).unwrap();
    assert_eq!(sessions.count(), 0);

    sandbox.session();
    let before = sandbox.entries();
    let (code, _, said) = sandbox.ended(&["-c"]);
    assert_eq!(code, Some(1_i32), "{said}");
    assert_eq!(
        said,
        "session 1, API key\nerror: nothing to resume: give a prompt\n"
    );
    assert_eq!(sandbox.entries(), before);
    sandbox.remove();
}

#[test]
fn a_session_is_continued_from_elsewhere_and_branched() {
    let sandbox = Sandbox::new("elsewhere");
    sandbox.session();
    // A prompt, not the command.
    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["-c", "login"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert!(requests[0].contains(r#""text":"login""#), "{}", requests[0]);

    let (code, _, said) = sandbox.ended(&["-c", "--from", "2"]);
    assert_eq!(code, Some(2_i32), "{said}");

    // Entry 2 is the first prompt: the branch leaves out its answer and what came after.
    let mut command = sandbox.fi(&["-s", "1", "--from", "2"]);
    command.current_dir(&sandbox.root);
    let (code, said, requests) = sandbox.answered(&mut command, &[nu("t1", "pwd"), done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    let work = sandbox.work.display().to_string();
    let line = format!("session 1, API key in {work}\n");
    assert!(said.starts_with(&line), "{said}");
    let request: Value = serde_json::from_str(&requests[0]).unwrap();
    assert_eq!(request["messages"].as_array().unwrap().len(), 1);
    assert!(result(&requests[1], "t1").0.ends_with(&format!("{work}\n")));

    let before = sandbox.entries();
    fs::remove_dir_all(&sandbox.work).unwrap();
    let mut command = sandbox.fi(&["-s", "1", "hi"]);
    command.current_dir(&sandbox.root);
    let (code, said, _) = sandbox.answered(&mut command, &[]);
    let gone = format!("error: {work} is not a directory any more\n");
    assert_eq!((code, said), (Some(1_i32), gone));
    let mut command = sandbox.fi(&["entries", "1"]);
    command.current_dir(&sandbox.root);
    let (code, lines, _) = finish(command.spawn().unwrap());
    assert_eq!((code, lines), (Some(0_i32), before));
    sandbox.remove();
}

#[test]
fn a_session_is_printed_and_deleted_without_configuration_or_credential() {
    let sandbox = Sandbox::new("removed");
    sandbox.session();
    fs::write(sandbox.root.join("config/fi/config.toml"), "modle = 1").unwrap();
    let bare = |args: &[&str]| {
        let mut command = sandbox.fi(args);
        command.env_remove("ANTHROPIC_API_KEY");
        command
    };

    let printed: [(&[&str], &str); 2] = [
        (&["entries", "1"], "error: cannot write the session\n"),
        (&["project"], "error: cannot write the answer\n"),
    ];
    for (args, failure) in printed {
        // A reader that stops early.
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let child = bare(args).stdout(writer).spawn().unwrap();
        let (code, _, said) = finish(child);
        assert_eq!((code, said.as_str()), (Some(0_i32), ""));

        // Any other failure to write is one: here, a full socket that does not wait.
        let (_reader, mut writer) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        while writer.write(&[0_u8]).is_ok() {}
        let child = bare(args).stdout(OwnedFd::from(writer)).spawn().unwrap();
        let (code, _, said) = finish(child);
        assert_eq!(code, Some(1_i32), "{said}");
        assert!(said.starts_with(failure), "{said}");
    }

    let (code, _, said) = finish(bare(&["rm", "1"]).spawn().unwrap());
    assert_eq!((code, said.as_str()), (Some(0_i32), "deleted session 1\n"));
    let (code, lines, said) = finish(bare(&["entries", "1"]).spawn().unwrap());
    assert_eq!(
        (code, lines.as_str(), said.as_str()),
        (Some(1_i32), "", "error: no session 1\n")
    );
    assert!(!sandbox.root.join("data/fi/sessions/1").exists());
    sandbox.remove();
}

#[test]
fn projects_are_listed_tagged_and_merged() {
    let sandbox = Sandbox::new("projects");
    sandbox.session();
    let other = sandbox.root.join("other");
    fs::create_dir(&other).unwrap();
    let mut there = sandbox.fi(&["go"]);
    there.current_dir(&other);
    let (code, said, _) = sandbox.answered(&mut there, &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");

    // What it prints, without the time of the last use.
    let projects = || {
        let (code, lines, said) = sandbox.ended(&["project"]);
        assert_eq!((code, said.as_str()), (Some(0_i32), ""));
        let lines: Vec<String> = lines
            .lines()
            .map(|line| {
                let head = line.split_once("  last used: ");
                head.map_or(line, |(head, _)| head).to_owned()
            })
            .collect();
        lines
    };
    let changed = |args: &[&str]| {
        let (code, lines, said) = sandbox.ended(args);
        assert_eq!((code, lines.as_str()), (Some(0_i32), ""), "{said}");
        said
    };
    let work = format!("  path {}", sandbox.work.display());
    let there = format!("  path {}", other.display());
    assert_eq!(
        projects(),
        [
            "1  work  sessions: 1",
            &work,
            "2  other  sessions: 1",
            &there
        ]
    );

    let tag = ["project", "tag", "2", "domain", "security"];
    assert_eq!(changed(&tag), "");
    assert_eq!(changed(&tag), "");
    changed(&["project", "tag", "2", "technology", "tokio"]);
    changed(&["project", "untag", "2", "technology", "tokio"]);
    assert_eq!(
        changed(&["project", "merge", "2", "1"]),
        "merged project 2 into 1\n"
    );
    assert_eq!(
        projects(),
        ["1  work  sessions: 2", &there, &work, "  domain security"]
    );

    let refused: [(&[&str], &str); 2] = [
        (
            &["project", "merge", "1", "1"],
            "error: cannot merge project 1 with itself\n",
        ),
        (
            &["project", "untag", "2", "domain", "security"],
            "error: no project 2\n",
        ),
    ];
    for (args, error) in refused {
        let (code, lines, said) = sandbox.ended(args);
        assert_eq!(
            (code, lines.as_str(), said.as_str()),
            (Some(1_i32), "", error)
        );
    }
    for args in [
        ["project", "tag", "1", "colour", "red"],
        ["project", "tag", "1", "domain", ""],
    ] {
        let (code, _, said) = sandbox.ended(&args);
        assert_eq!(code, Some(2_i32), "{said}");
    }
    sandbox.remove();
}

#[test]
fn what_the_model_has_seen_holds_across_processes_until_a_branch_leaves_it() {
    let sandbox = Sandbox::new("shown");
    let text = thirty_lines();
    let file = sandbox.work.join("a");
    fs::write(&file, &text).unwrap();
    let whole = ["lines 1-30 of 30".to_owned(), text.clone()];

    let replies = [read_a("t1"), done()];
    let (code, said, first) = sandbox.answered(&mut sandbox.fi(&["go"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(texts(&first[1], "t1"), whole);

    let replies = [read_a("t2"), done()];
    let (code, said, second) = sandbox.answered(&mut sandbox.fi(&["-c", "again"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(last_message(&second[0]), ["again"]);
    assert_eq!(
        texts(&second[1], "t2"),
        [
            "lines 1-30 of 30; already shown: 1-30",
            "[lines 1-30 already shown]\n"
        ]
    );

    // Changed between two prompts: named after the next one.
    fs::write(&file, format!("{text}more\n")).unwrap();
    let (code, said, third) = sandbox.answered(&mut sandbox.fi(&["-c", "more"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(
        last_message(&third[0]),
        [
            "more",
            "a changed: lines 1-31 of 31; already shown: 1-30",
            "[lines 1-30 already shown]\nmore\n"
        ]
    );
    let requests: Vec<String> = [first, second, third].concat();
    assert!(grows(&requests), "{requests:?}");

    // Entry 2 is the first prompt: the branch leaves out the read and what came after.
    fs::write(&file, &text).unwrap();
    let mut command = sandbox.fi(&["-s", "1", "--from", "2"]);
    let (code, said, branch) = sandbox.answered(&mut command, &[read_a("t3"), done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(texts(&branch[1], "t3"), whole);
    sandbox.remove();
}

#[test]
fn a_read_leaves_nothing_out_when_it_is_turned_off() {
    let sandbox = Sandbox::new("skip-off");
    let config = "[read]\nskip_shown = false\n";
    fs::write(sandbox.root.join("config/fi/config.toml"), config).unwrap();
    let text = thirty_lines();
    fs::write(sandbox.work.join("a"), &text).unwrap();
    let replies = [read_a("t1"), read_a("t2"), done()];
    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["go"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    for call in ["t1", "t2"] {
        assert_eq!(texts(&requests[2], call), ["lines 1-30 of 30", &text]);
    }
    sandbox.remove();
}

/// `reply`, saying that its request took 30,000 tokens.
fn large(reply: &str) -> String {
    reply.replace(r#""input_tokens":10"#, r#""input_tokens":30000"#)
}

/// The rows of the JSON at the end of the result of `call`: the entry and the role of each.
fn rows(request: &str, call: &str) -> Vec<(i64, String)> {
    let (text, failed) = result(request, call);
    assert!(!failed, "{text}");
    let json = text.get(text.find('[').unwrap()..).unwrap();
    let rows: Vec<Value> = serde_json::from_str(json).unwrap();
    rows.iter()
        .map(|row| {
            let entry = row.get("entry").and_then(Value::as_i64).unwrap();
            let role = row.get("role").and_then(Value::as_str).unwrap();
            (entry, role.to_owned())
        })
        .collect()
}

#[test]
fn recall_finds_what_the_session_holds() {
    let sandbox = Sandbox::new("recall");
    let config = sandbox.root.join("config/fi/config.toml");
    fs::write(config, "[compaction]\nlimit = 20000\n").unwrap();
    let asked = r#"remember it's "quoted""#;
    let (code, said, _) = sandbox.answered(
        &mut sandbox.fi(&[asked]),
        &[nu("c", "'the zebra ' + 'output'"), large(&done())],
    );
    assert_eq!(code, Some(0_i32), "{said}");

    let search = |call: &str| nu(call, "recall 'ZEBRA OUTPUT' | to json --raw");
    // Calls the tool refuses, which are stored all the same.
    let (code, said, requests) = sandbox.answered(
        &mut sandbox.fi(&["-c", "recall it"]),
        &[
            called("list", "nu", &json!({"command": ["ls"]})),
            called("bare", "nu", &json!("ls")),
            search("first"),
            search("again"),
            nu("quoted", r#"recall r#'it's "quoted"'# | to json --raw"#),
            nu("back", r"recall '(z)ebra out(p)ut|(\w)\3' | to json --raw"),
            nu("number", "recall 4"),
            nu("calls", "recall 3"),
            nu("absent", "recall 'walrus'"),
            nu("unknown", "recall 99"),
            done(),
        ],
    );
    assert_eq!(code, Some(0_i32), "{said}");
    // The last response was too large, so the output left the context before this prompt.
    assert!(said.contains("compacted 30005 tokens into "), "{said}");
    let first: &String = &requests[0];
    assert!(first.contains("This session was compacted."), "{first}");
    assert!(!first.contains("the zebra output"), "{first}");
    let last = requests.last().unwrap();
    // Neither a search nor what one gave is found by the next.
    for call in ["first", "again"] {
        assert_eq!(rows(last, call), [(4, "output".to_owned())]);
    }
    assert_eq!(rows(last, "quoted"), [(2, "user".to_owned())]);
    // A backreference keeps its number.
    assert!(rows(last, "back").contains(&(4, "output".to_owned())));
    let (shown, failed) = result(last, "number");
    assert!(
        !failed
            && shown.contains(
                "#4 output\n[nu {\"command\":\"'the zebra ' + 'output'\"}]\nthe zebra output"
            ),
        "{shown}"
    );
    let (calls, failed) = result(last, "calls");
    assert!(!failed && calls.contains("\n[results: #4]"), "{calls}");
    let (absent, failed) = result(last, "absent");
    assert!(
        !failed && absent.contains("no entry matches walrus"),
        "{absent}"
    );
    let (unknown, failed) = result(last, "unknown");
    assert!(failed && unknown.contains("no entry 99"), "{unknown}");

    // Each call gives two entries that match: the call, then its output.
    let mut replies: Vec<String> = (0..26_u8)
        .map(|call| nu(&format!("needle{call}"), "'needle'"))
        .collect();
    replies.extend([nu("many", "recall 'needle' | to json --raw"), done()]);
    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["-c", "many"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    let last = requests.last().unwrap();
    assert_eq!(rows(last, "many").len(), 52);
    sandbox.remove();
}

#[test]
fn an_answer_on_stdout_ends_with_a_line_break() {
    let sandbox = Sandbox::new("answer");
    let child = sandbox.fi(&["go"]).spawn().unwrap();
    sandbox.api.request();
    sandbox.api.reply(done());
    let (code, answer, said) = finish(child);
    assert_eq!((code, answer.as_str()), (Some(0_i32), "ok\n"), "{said}");
    sandbox.remove();
}

#[test]
fn the_totals_end_with_the_cost_of_the_prompt() {
    let sandbox = Sandbox::new("cost");
    // A response of `model` that read a million tokens.
    let million = |model: &str| {
        done()
            .replace(r#""model":"m""#, &format!(r#""model":"{model}""#))
            .replace(r#""input_tokens":10"#, r#""input_tokens":1000000"#)
    };
    let cost = |args: &[&str], model: &str| {
        let (code, said, _) = sandbox.answered(&mut sandbox.fi(args), &[million(model)]);
        assert_eq!(code, Some(0_i32), "{said}");
        said.rsplit_once(" out").unwrap().1.to_owned()
    };
    let opus = "claude-opus-5-6";
    assert_eq!(cost(&["go"], opus), ", $4.00\n");
    // Of this prompt, not of the session.
    assert_eq!(cost(&["-c", "again"], opus), ", $4.00\n");
    assert_eq!(cost(&["-c", "again"], "m"), ", $?\n");
    sandbox.remove();
}
