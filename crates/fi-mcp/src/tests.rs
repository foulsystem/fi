// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use fi_core::{Call, CallId, Content, Effect, ToolOutput, ToolSpec};
use fi_extension::{Extensions, ToolCall};
use serde_json::value::RawValue;
use tempfile::TempDir;
use tokio::{sync::watch, time};

mod login;

use crate::{Host, Listed, Name, Server, Servers, Value};

/// What a secret of the user has in it.
const MARKER: &str = "s3cret";
/// Enough for a server to start, on a machine that runs every test at once.
const LIMIT: Duration = Duration::from_secs(20);

struct Scratch(TempDir);

impl Scratch {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn host(&self) -> Host {
        Host {
            env: vec![
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("SHARED".to_owned(), "1".to_owned()),
            ],
            variable: Box::new(|name| match name {
                "TOKEN" => Some(format!("Bearer {MARKER}")),
                "EMPTY" => Some(String::new()),
                "LINES" => Some(format!("{MARKER}\n")),
                _ => None,
            }),
            directory: self.0.path().to_owned(),
            logs: self.path("logs"),
            logins: self.path("logins"),
        }
    }

    /// The test server in `mode`, whose files go to the folder `name`.
    fn server(&self, name: &str, mode: &str) -> Server {
        self.with(name, mode, Vec::new())
    }

    fn with(&self, name: &str, mode: &str, env: Vec<(String, Value)>) -> Server {
        let folder = self.path(name);
        fs::create_dir_all(&folder).unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/server.sh");
        let args = [script.as_path(), &folder, Path::new(mode)];
        let args = args.map(|arg| arg.to_str().unwrap().to_owned()).to_vec();
        Server::local("sh".to_owned(), args, env)
    }

    fn servers<const N: usize>(&self, servers: [(&str, Server); N], limit: Duration) -> Servers {
        let servers = servers.map(|(name, server)| (Name::new(name).unwrap(), server));
        Servers::limited(BTreeMap::from(servers), self.host(), limit)
    }

    /// The server `a` alone, in `mode`.
    fn one(&self, mode: &str) -> Servers {
        self.servers([("a", self.server("a", mode))], LIMIT)
    }

    /// The file `name` of the server `a`. Empty when it never wrote it.
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path("a").join(name)).unwrap_or_default()
    }

    fn starts(&self) -> usize {
        self.read("started").lines().count()
    }

    /// Waits until `a` got `text`.
    async fn got(&self, text: &str) {
        until(|| self.read("got").contains(text), text).await;
    }

    /// Waits until no process of `a` is left.
    async fn gone(&self) {
        let started = self.read("started");
        assert_ne!(started, "");
        let alive = |pid: &str| {
            let output = Command::new("ps").args(["-o", "stat=", "-p", pid]).output();
            let state = String::from_utf8(output.unwrap().stdout).unwrap();
            // A zombie is only waiting for its parent.
            !state.trim().is_empty() && !state.starts_with('Z')
        };
        until(|| !started.split_whitespace().any(alive), "the end").await;
    }
}

async fn until(done: impl Fn() -> bool, what: &str) {
    for _ in 0_i32..1_000_i32 {
        if done() {
            return;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    panic!("waited for {what}");
}

fn names(specs: &[ToolSpec]) -> Vec<&str> {
    specs.iter().map(|spec| spec.name.as_str()).collect()
}

fn specs(names: &[&str]) -> Vec<ToolSpec> {
    let spec = |name: &&str| ToolSpec {
        name: (*name).to_owned(),
        description: String::new(),
        input: RawValue::from_string("{}".to_owned()).unwrap(),
        deferred: true,
    };
    names.iter().map(spec).collect()
}

/// Calls `tool`, which no list is needed for.
async fn call(servers: &Servers, tool: &str) -> ToolOutput {
    let (_sender, cancel) = watch::channel(false);
    call_until(servers, tool, cancel).await
}

async fn call_until(servers: &Servers, tool: &str, cancel: fi_core::Cancel) -> ToolOutput {
    let extension = servers.extension(specs(&[tool]));
    let [ref provided] = *extension.tools else {
        panic!("{tool} is not there");
    };
    let call = Call {
        id: CallId::new("c"),
        name: tool.to_owned(),
        input: RawValue::from_string(r#"{"q":"x y"}"#.to_owned()).unwrap(),
    };
    let asked = ToolCall {
        call,
        cancel,
        session: 1,
    };
    (provided.run)(asked).await
}

fn text(output: &ToolOutput) -> &str {
    let [Content::Text(ref text)] = *output.content else {
        panic!("{output:?}");
    };
    text
}

fn said(output: &ToolOutput) -> (&str, bool, Effect) {
    (text(output), output.failed, output.effect)
}

#[tokio::test]
async fn a_server_that_never_answers_does_not_hide_the_others() {
    let scratch = Scratch::new();
    let servers = scratch.servers(
        [
            ("a", scratch.server("a", "mute")),
            ("b", scratch.server("b", "")),
            (
                "c",
                Server::local("/none".to_owned(), Vec::new(), Vec::new()),
            ),
        ],
        Duration::from_secs(5),
    );
    let Listed { specs, left } = servers.list().await;
    assert_eq!(
        names(&specs),
        [
            "mcp__b__hello",
            "mcp__b__fail",
            "mcp__b__slow",
            "mcp__b__exit"
        ]
    );
    assert!(specs.iter().all(|spec| spec.deferred));
    let [ref mute, ref none] = *left else {
        panic!("{left:?}");
    };
    assert!(
        mute.starts_with("MCP server a: no list of tools after 5 s. It may say more in "),
        "{mute}"
    );
    assert!(
        none.starts_with("MCP server c: cannot start /none: "),
        "{none}"
    );
    // Its log is empty.
    assert!(!none.contains("say more"), "{none}");
    // The one that timed out is not left behind either.
    scratch.gone().await;
    servers.close().await;
}

#[tokio::test]
async fn a_server_of_each_protocol_is_used() {
    for mode in ["new", ""] {
        let scratch = Scratch::new();
        let servers = scratch.one(mode);
        assert_eq!(servers.list().await.left, [""; 0], "{mode}");
        let output = call(&servers, "mcp__a__hello").await;
        assert_eq!(said(&output), ("hello", false, Effect::Ran), "{mode}");
        servers.close().await;
        let got = scratch.read("got");
        assert_eq!(got.contains(r#""method":"initialize""#), mode.is_empty());
        assert!(got.contains(r#""arguments":{"q":"x y"}"#), "{got}");
    }
}

/// `rmcp` waits 10 s for it before it tries the older protocol, which the limit has to leave.
#[tokio::test]
async fn an_old_server_that_ignores_the_new_protocol_is_used_within_the_limit() {
    let scratch = Scratch::new();
    let server = scratch.server("a", "ignores");
    let servers = scratch.servers([("a", server)], super::servers::CONNECT);
    assert_eq!(servers.list().await.left, [""; 0]);
    servers.close().await;
}

#[tokio::test]
async fn the_system_prompt_names_the_servers_that_gave_tools() {
    let scratch = Scratch::new();
    let servers = scratch.servers(
        ["a", "b", "c"].map(|name| (name, scratch.server(name, ""))),
        LIMIT,
    );
    let prompt = async |names: &[&str]| {
        let extension = servers.extension(specs(names));
        assert_eq!(extension.name, "mcp");
        Extensions(vec![extension]).system("p".to_owned()).await
    };
    assert_eq!(prompt(&[]).await, "p");
    assert_eq!(prompt(&["nu", "mcp__gone__x"]).await, "p");
    assert_eq!(
        prompt(&["mcp__c__x", "mcp__a__x", "mcp__a__y"]).await,
        "p\n\nMCP servers: a, c. Search for their tools."
    );
}

#[tokio::test]
async fn a_stored_tool_starts_its_server_at_its_first_call() {
    let scratch = Scratch::new();
    let servers = scratch.one("");
    let extension = servers.extension(specs(&["mcp__a__hello", "mcp__gone__x"]));
    assert_eq!(extension.tools.len(), 1);
    servers.close().await;
    assert_eq!(scratch.starts(), 0);
    for _ in 0_i32..2_i32 {
        assert_eq!(text(&call(&servers, "mcp__a__hello").await), "hello");
    }
    assert_eq!(scratch.starts(), 1);
    // The server has no such tool any more.
    let output = call(&servers, "mcp__a__gone").await;
    assert!(output.failed);
    assert!(text(&output).contains("no such method"), "{output:?}");
    let output = call(&servers, "mcp__a__fail").await;
    assert!(output.failed);
    assert!(text(&output).contains("it failed"), "{output:?}");
    servers.close().await;
    scratch.gone().await;
}

#[tokio::test]
async fn a_list_is_kept_and_a_failed_one_is_asked_for_again() {
    let scratch = Scratch::new();
    let servers = scratch.one("");
    let tools = scratch.path("a").join("tools");
    // The API refuses a name with a dot.
    fs::write(&tools, "one t.wo").unwrap();
    let listed = servers.list().await;
    assert_eq!(names(&listed.specs), ["mcp__a__one"]);
    assert_eq!(listed.left.len(), 1);
    fs::write(&tools, "three").unwrap();
    let again = servers.list().await;
    assert_eq!(names(&again.specs), ["mcp__a__one"]);
    assert_eq!((again.left, scratch.starts()), (listed.left, 1));
    servers.close().await;
    assert_eq!(names(&servers.list().await.specs), ["mcp__a__three"]);
    servers.close().await;
}

#[tokio::test]
async fn a_server_that_ended_starts_again_and_no_call_is_repeated() {
    let scratch = Scratch::new();
    let servers = scratch.one("");
    let output = call(&servers, "mcp__a__exit").await;
    assert!(output.failed);
    assert_eq!(output.effect, Effect::Ran);
    assert_eq!(text(&call(&servers, "mcp__a__hello").await), "hello");
    assert_eq!(scratch.starts(), 2);
    assert_eq!(scratch.read("got").matches(r#""name":"exit""#).count(), 1);
    servers.close().await;
    scratch.gone().await;
}

#[tokio::test]
async fn a_cancel_ends_a_call_and_the_server_learns_of_it() {
    let scratch = Scratch::new();
    let servers = scratch.one("");
    let (sender, cancel) = watch::channel(false);
    let user = async {
        scratch.got(r#""name":"slow""#).await;
        sender.send_replace(true);
    };
    let (output, ()) = tokio::join!(call_until(&servers, "mcp__a__slow", cancel), user);
    assert_eq!(said(&output), ("cancelled by user", true, Effect::Ran));
    scratch.got("notifications/cancelled").await;
    servers.close().await;
}

#[tokio::test]
async fn a_cancel_while_a_server_starts_leaves_no_process() {
    let scratch = Scratch::new();
    let servers = scratch.one("mute");
    let (sender, cancel) = watch::channel(false);
    let user = async {
        scratch.got("server/discover").await;
        sender.send_replace(true);
    };
    let (output, ()) = tokio::join!(call_until(&servers, "mcp__a__hello", cancel), user);
    assert_eq!(said(&output), ("cancelled by user", true, Effect::Refused));
    servers.close().await;
    scratch.gone().await;
}

#[test]
fn a_list_that_is_dropped_leaves_no_process() {
    let scratch = Scratch::new();
    let servers = scratch.one("mute");
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    runtime().block_on(async {
        tokio::select! {
            _ = servers.list() => panic!("listed"),
            () = scratch.got("server/discover") => {}
        }
        servers.close().await;
    });
    // As when fi ends: its tasks get no more time.
    runtime().block_on(scratch.gone());
}

#[tokio::test]
async fn a_local_server_gets_no_other_variable_and_its_stderr_is_kept() {
    let scratch = Scratch::new();
    let env = vec![
        ("LITERAL".to_owned(), Value::Literal(MARKER.to_owned())),
        ("SHARED".to_owned(), Value::Variable("TOKEN".to_owned())),
    ];
    let servers = scratch.servers([("a", scratch.with("a", "new", env))], LIMIT);
    let log = scratch.path("logs/a.log");
    for _ in 0_i32..2_i32 {
        assert_eq!(servers.list().await.left, [""; 0]);
        servers.close().await;
        // Emptied at each start.
        assert_eq!(fs::read_to_string(&log).unwrap(), "stderr of new\n");
    }
    assert_eq!(log.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let env = scratch.read("env");
    let mut names: Vec<&str> = env
        .lines()
        .filter_map(|line| Some(line.split_once('=')?.0))
        // Those are of the shell.
        .filter(|name| !["_", "PWD", "OLDPWD", "SHLVL"].contains(name))
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["LITERAL", "PATH", "SHARED"]);
    assert!(env.contains(&format!("LITERAL={MARKER}\n")), "{env}");
    assert!(env.contains(&format!("SHARED=Bearer {MARKER}\n")), "{env}");
}

#[tokio::test]
async fn a_variable_that_is_missing_leaves_out_its_server() {
    let scratch = Scratch::new();
    let named = |name: &str, variable: &str| {
        scratch.with(
            name,
            "",
            vec![("A".to_owned(), Value::Variable(variable.to_owned()))],
        )
    };
    let lines = vec![("X-Key".to_owned(), Value::Variable("LINES".to_owned()))];
    let servers = scratch.servers(
        [
            ("a", named("a", "NONE")),
            ("b", named("b", "EMPTY")),
            (
                "c",
                Server::remote("http://127.0.0.1:1", lines, None).unwrap(),
            ),
            ("d", scratch.server("d", "")),
        ],
        LIMIT,
    );
    let listed = servers.list().await;
    assert_eq!(listed.specs.len(), 4);
    assert_eq!(
        listed.left,
        [
            "MCP server a: the variable NONE is not set, is empty or is not UTF-8",
            "MCP server b: the variable EMPTY is not set, is empty or is not UTF-8",
            "MCP server c: the value of the header x-key has a character that HTTP does not take",
        ]
    );
    servers.close().await;
}

/// Reads the head of a request, in lower case, and its body.
fn request(stream: &TcpStream) -> (String, String) {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut head).unwrap(), 0);
    }
    head.make_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body).unwrap();
    (head, String::from_utf8(body).unwrap())
}

/// The status and the body that an old server answers to a request, always the same.
fn answer(head: &str, body: &str) -> (i32, String) {
    let body: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let id = &body["id"];
    if id.is_null() {
        let status = if head.starts_with("post") {
            202_i32
        } else {
            405_i32
        };
        return (status, String::new());
    }
    let result = match body["method"].as_str() {
        Some("initialize") => {
            r#""result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"t","version":"1"}}"#
        }
        Some("tools/list") => {
            r#""result":{"tools":[{"name":"hello","inputSchema":{"type":"object"}}]}"#
        }
        Some("tools/call") => r#""result":{"content":[{"type":"text","text":"hello"}]}"#,
        _ => r#""error":{"code":-32601,"message":"no"}"#,
    };
    (200, format!(r#"{{"jsonrpc":"2.0","id":{id},{result}}}"#))
}

/// `headers` are whole lines.
fn reply(mut stream: &TcpStream, status: i32, headers: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status} x\r\n{headers}content-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

/// Is an old server over HTTP, and sends the head of each request to `got` before it answers.
fn http(listener: &TcpListener, got: &mpsc::Sender<String>) {
    for stream in listener.incoming() {
        let stream: TcpStream = stream.unwrap();
        let (head, body) = request(&stream);
        let (status, body) = answer(&head, &body);
        got.send(head).unwrap();
        reply(&stream, status, "", &body);
    }
}

#[tokio::test]
async fn a_remote_server_gets_the_headers_with_every_request() {
    let scratch = Scratch::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp?key={MARKER}", listener.local_addr().unwrap());
    let headers = vec![
        (
            "Authorization".to_owned(),
            Value::Variable("TOKEN".to_owned()),
        ),
        ("X-Key".to_owned(), Value::Literal(format!("{MARKER}2"))),
    ];
    let server = Server::remote(&url, headers, None).unwrap();
    let (sender, got) = mpsc::channel();
    // Nothing waits for it: it ends with the test.
    thread::spawn(move || http(&listener, &sender));
    let servers = scratch.servers([("a", server)], LIMIT);
    let listed = servers.list().await;
    assert_eq!(names(&listed.specs), ["mcp__a__hello"], "{listed:?}");
    assert_eq!(text(&call(&servers, "mcp__a__hello").await), "hello");
    servers.close().await;
    let heads: Vec<String> = got.try_iter().collect();
    // `server/discover`, `initialize`, `tools/list` and `tools/call`, at least.
    assert!(heads.len() >= 4, "{heads:?}");
    for head in heads {
        assert!(
            head.contains(&format!("\r\nauthorization: bearer {MARKER}\r\n")),
            "{head}"
        );
        assert!(
            head.contains(&format!("\r\nx-key: {MARKER}2\r\n")),
            "{head}"
        );
    }
}

#[tokio::test]
async fn a_remote_server_that_cannot_be_used_says_why_and_no_url() {
    let scratch = Scratch::new();
    let status = |status: &'static str| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        // Nothing waits for it: it ends with the test.
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream: TcpStream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut head).unwrap(), 0);
                }
                write!(
                    stream,
                    "HTTP/1.1 {status} x\r\nwww-authenticate: Bearer realm=\"{MARKER}\"\r\n\
                     content-length: 9000\r\nconnection: close\r\n\r\n{}",
                    "é".repeat(4500)
                )
                .unwrap();
            }
        });
        address
    };
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    for (address, expected) in [
        (closed, "Connection refused"),
        (status("401"), "it needs a login: fi mcp login a"),
        (status("404"), "404"),
    ] {
        let url = format!("http://{address}/mcp?key={MARKER}");
        let server = Server::remote(&url, Vec::new(), None).unwrap();
        let servers = scratch.servers([("a", server)], LIMIT);
        let listed = servers.list().await;
        let called = call(&servers, "mcp__a__hello").await;
        servers.close().await;
        for said in [&*listed.left[0], text(&called)] {
            assert!(said.contains(expected), "{said}");
            assert!(!said.contains(MARKER) && !said.contains("::"), "{said}");
            assert!(said.chars().count() < 350, "{said}");
        }
    }
}

#[test]
fn neither_an_error_nor_a_debug_shows_a_value() {
    let scratch = Scratch::new();
    let secret = || Value::Literal(MARKER.to_owned());
    let local = scratch.with("a", MARKER, vec![("KEY".to_owned(), secret())]);
    let url = format!("https://example.com/{MARKER}?k={MARKER}");
    let remote = Server::remote(&url, vec![("X-Key".to_owned(), secret())], None).unwrap();
    let servers = scratch.servers([("a", local), ("b", remote)], LIMIT);
    let shown = format!("{servers:?}");
    assert!(!shown.contains(MARKER), "{shown}");
    for name in ["KEY", "x-key", "Literal", "example.com", "directory"] {
        assert!(shown.contains(name), "{shown}");
    }
    for (url, header, value) in [
        (MARKER, "x", MARKER),
        ("ftp://s3cret/", "x", MARKER),
        ("http://a", "x y", MARKER),
        ("http://a", "x", "s3cret\n"),
    ] {
        let value = Value::Literal(value.to_owned());
        let error = Server::remote(url, vec![(header.to_owned(), value)], None).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(MARKER), "{shown}");
    }
}

#[test]
fn a_name_has_no_underscore() {
    for name in ["a", "a-1", "0"] {
        assert_eq!(Name::new(name).unwrap().as_str(), name);
    }
    for name in ["", "a_b", "A", "a.b", "é"] {
        assert!(Name::new(name).is_err(), "{name}");
    }
}
