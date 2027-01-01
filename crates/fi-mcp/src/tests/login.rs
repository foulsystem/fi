// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    fs,
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt as _,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    thread,
    time::Duration,
};

use serde_json::json;

use super::{LIMIT, MARKER, Scratch, answer, call, http, names, reply, request, text};
use crate::{App, Client, Login, LoginError, Name, Server, Servers, Value, logout};

const APP: App = App {
    document: "https://fi.invalid/client.json",
    redirect: "http://localhost:1/callback",
};
const NEEDED: &str = "it needs a login: fi mcp login a";

/// A server and its authorization server.
struct Authority {
    address: SocketAddr,
    state: Arc<Mutex<State>>,
}

struct State {
    /// The number of the last token, the only one that is taken.
    issued: u32,
    /// How many seconds the next token is good for.
    life: u32,
    /// The scope that a call needs.
    scope: Option<&'static str>,
    registers: bool,
    /// Takes the URL of a document as a `client_id`.
    document: bool,
    /// The status and the place that `/mcp/moved` sends to.
    moved: Option<(i32, String)>,
    /// What the next token request gets instead of a token.
    broken: Option<(i32, String)>,
    /// What was asked for, and the body.
    got: Vec<(String, String)>,
}

impl Authority {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            issued: 0,
            life: 3600,
            scope: None,
            registers: true,
            document: false,
            moved: None,
            broken: None,
            got: Vec::new(),
        }));
        let shared = Arc::clone(&state);
        // Nothing waits for it: it ends with the test.
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (stream, state): (TcpStream, _) = (stream.unwrap(), Arc::clone(&shared));
                thread::spawn(move || serve(&stream, address, &state));
            }
        });
        Self { address, state }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The server `a` at `path`, which `scratch` keeps the login of.
    fn servers(&self, scratch: &Scratch, path: &str, client: Option<Client>) -> Servers {
        let url = format!("http://{}{path}", self.address);
        let server = Server::remote(&url, Vec::new(), client).unwrap();
        scratch.servers([("a", server)], LIMIT)
    }

    /// The bodies of the token requests that hold `text`.
    fn tokens(&self, text: &str) -> Vec<String> {
        let state = self.state();
        let asked = state.got.iter().filter(|got| got.0 == "/token");
        let bodies = asked.map(|got| got.1.clone());
        bodies.filter(|body| body.contains(text)).collect()
    }
}

fn serve(stream: &TcpStream, address: SocketAddr, state: &Mutex<State>) {
    let (head, body) = request(stream);
    let path = head.split(' ').nth(1).unwrap().to_owned();
    if path == "/token" {
        // So that two refreshes at once would meet here.
        thread::sleep(Duration::from_millis(100));
    }
    let mut state = state.lock().unwrap();
    state.got.push((path.clone(), body.clone()));
    let here = format!("http://{address}");
    let found = |body: serde_json::Value| (200_i32, body.to_string());
    let (status, body) = match path.as_str() {
        "/.well-known/oauth-protected-resource" => found(json!({
            "resource": here,
            "authorization_servers": [here],
            "scopes_supported": ["read"],
        })),
        "/.well-known/oauth-authorization-server" => {
            let mut metadata = json!({
                "issuer": here,
                "authorization_endpoint": format!("{here}/authorize"),
                "token_endpoint": format!("{here}/token"),
                "response_types_supported": ["code"],
                "code_challenge_methods_supported": ["S256"],
            });
            if state.registers {
                metadata["registration_endpoint"] = format!("{here}/register").into();
            }
            metadata["client_id_metadata_document_supported"] = state.document.into();
            found(metadata)
        }
        "/register" => found(json!({
            "client_id": "registered",
            "client_secret": format!("{MARKER}-registered"),
            "client_name": "fi",
            "redirect_uris": [APP.redirect],
        })),
        "/token" => match state.broken.take() {
            Some(broken) => broken,
            None if body.contains("grant_type=refresh_token")
                && !body.contains(&format!("refresh_token={MARKER}-refresh-{}", state.issued)) =>
            {
                (400_i32, json!({"error": "invalid_grant"}).to_string())
            }
            None => {
                state.issued += 1;
                found(json!({
                    "access_token": format!("{MARKER}-access-{}", state.issued),
                    "refresh_token": format!("{MARKER}-refresh-{}", state.issued),
                    "token_type": "bearer",
                    "expires_in": state.life,
                }))
            }
        },
        // Only what fi sends: `rmcp` refuses it while it looks for how to log in.
        "/mcp/moved"
            if head.starts_with("post")
                && let Some((status, ref place)) = state.moved =>
        {
            return reply(stream, status, &format!("location: {place}\r\n"), "");
        }
        mcp if mcp.starts_with("/mcp") => {
            let token = format!("authorization: bearer {MARKER}-access-{}\r\n", state.issued);
            let (status, challenge) = if !head.contains(&token) {
                (401_i32, String::new())
            } else if let Some(scope) = state.scope
                && body.contains("tools/call")
            {
                let error = format!(r#" error="insufficient_scope", scope="{scope}","#);
                (403_i32, error)
            } else {
                let (status, body) = answer(&head, &body);
                return reply(stream, status, "", &body);
            };
            let header = format!(
                "www-authenticate: Bearer{challenge} \
                 resource_metadata=\"{here}/.well-known/oauth-protected-resource\"\r\n"
            );
            return reply(stream, status, &header, "");
        }
        _ => (404_i32, String::new()),
    };
    drop(state);
    reply(stream, status, "", &body);
}

/// Allows `login`, as the user would in a browser.
async fn allow(login: Login) -> Result<(), LoginError> {
    let redirect = format!("{}?code=c&state={}", APP.redirect, login.state());
    login.finish(&redirect).await
}

async fn logged_in(servers: &Servers, scopes: &[String]) {
    allow(servers.login("a", scopes, APP).await.unwrap())
        .await
        .unwrap();
}

async fn hello(servers: &Servers) -> String {
    text(&call(servers, "mcp__a__hello").await).to_owned()
}

/// A client that the user registered.
fn mine(id: &str) -> Client {
    Client {
        id: id.to_owned(),
        secret: Some(Value::Literal(format!("{MARKER}-mine"))),
    }
}

#[tokio::test]
async fn a_login_is_kept_refreshed_and_forgotten() {
    for (client, id) in [(None, "registered"), (Some(mine("mine")), "mine")] {
        let (scratch, authority) = (Scratch::new(), Authority::start());
        let servers = authority.servers(&scratch, "/mcp", client);
        let listed = servers.list().await;
        assert_eq!(
            listed.left,
            [format!("MCP server a: cannot connect: {NEEDED}")]
        );

        // Of no use at once, so the first request refreshes it.
        authority.state().life = 0;
        logged_in(&servers, &[]).await;
        authority.state().life = 3600;
        let file = scratch.path("logins/a.json");
        let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&scratch.path("logins")), 0o700);

        let listed = servers.list().await;
        assert_eq!(names(&listed.specs), ["mcp__a__hello"], "{listed:?}");
        assert_eq!(hello(&servers).await, "hello");
        let refreshes = authority.tokens("grant_type=refresh_token");
        assert_eq!(refreshes.len(), 1, "{refreshes:?}");
        // The server took a secret, and gets it with the refresh too.
        let sent = authority.tokens("grant_type=authorization_code");
        assert_eq!(sent.len(), 1, "{sent:?}");
        let kept = fs::read_to_string(&file).unwrap();
        assert!(kept.contains(&format!("{MARKER}-refresh-2")), "{kept}");
        assert!(kept.contains(id), "{kept}");
        // The secret of `mcp.toml` stays there.
        assert!(!kept.contains(&format!("{MARKER}-mine")), "{kept}");

        let name = Name::new("a").unwrap();
        assert!(logout(&scratch.path("logins"), &name).unwrap());
        assert!(!logout(&scratch.path("logins"), &name).unwrap());
        // It was connected, and does not go on with a login that is gone.
        assert_eq!(hello(&servers).await, format!("cannot connect: {NEEDED}"));
        // Another fi logs in.
        let other = authority.servers(&scratch, "/mcp", Some(mine("other")));
        if id == "registered" {
            logged_in(&other, &[]).await;
            assert_eq!(hello(&servers).await, "hello");
        }
        servers.close().await;
        other.close().await;
    }
}

#[tokio::test]
async fn two_processes_never_send_the_same_refresh_token() {
    let (scratch, authority) = (Scratch::new(), Authority::start());
    let [one, two] = [(); 2].map(|()| authority.servers(&scratch, "/mcp", None));
    authority.state().life = 0;
    logged_in(&one, &[]).await;
    authority.state().life = 3600;
    let (first, second) = tokio::join!(hello(&one), hello(&two));
    assert_eq!([first, second], ["hello", "hello"]);
    // The second waits for the first, and refreshes what that one got.
    let mut sent = authority.tokens("grant_type=refresh_token");
    sent.sort();
    let count = sent.len();
    sent.dedup();
    assert!(count > 0 && sent.len() == count, "{sent:?}");
    one.close().await;
    two.close().await;
}

#[tokio::test]
async fn a_login_is_for_one_url_and_one_client() {
    let (scratch, authority) = (Scratch::new(), Authority::start());
    let servers = authority.servers(&scratch, "/mcp", None);
    logged_in(&servers, &[]).await;
    for (path, client) in [("/mcp/other", None), ("/mcp", Some(mine("mine")))] {
        let other = authority.servers(&scratch, path, client);
        let said = hello(&other).await;
        assert!(said.ends_with(NEEDED), "{said}");
        other.close().await;
    }
    assert_eq!(hello(&servers).await, "hello");
    servers.close().await;
}

#[tokio::test]
async fn a_refresh_that_fails_shows_no_token() {
    let refused = json!({"error": "invalid_grant", "error_description": MARKER}).to_string();
    for (broken, expected) in [
        ((400_i32, refused), NEEDED),
        ((500_i32, MARKER.to_owned()), "refresh failed"),
        (
            (200_i32, format!(r#"{{"access_token":"{MARKER}"}}"#)),
            "refresh failed",
        ),
    ] {
        let (scratch, authority) = (Scratch::new(), Authority::start());
        let servers = authority.servers(&scratch, "/mcp", None);
        authority.state().life = 0;
        logged_in(&servers, &[]).await;
        authority.state().broken = Some(broken);
        let said = hello(&servers).await;
        assert!(said.contains(expected), "{said}");
        assert!(!said.contains(MARKER), "{said}");
        servers.close().await;
    }
}

#[tokio::test]
async fn a_call_that_needs_a_scope_names_the_login_that_asks_for_it() {
    let (scratch, authority) = (Scratch::new(), Authority::start());
    let servers = authority.servers(&scratch, "/mcp", None);
    logged_in(&servers, &[]).await;
    assert_eq!(hello(&servers).await, "hello");
    for (scope, expected) in [
        (
            "write files:all",
            "the login does not allow it: fi mcp login a --scope write --scope files:all",
        ),
        ("$(id) -x", "it does not allow it"),
    ] {
        authority.state().scope = Some(scope);
        assert_eq!(hello(&servers).await, expected);
    }
    let login = servers
        .login("a", &["write".to_owned()], APP)
        .await
        .unwrap();
    assert!(login.url().contains("scope=read+write&"), "{}", login.url());
    assert_eq!(format!("{login:?}"), r#"Login { name: Name("a"), .. }"#);
    allow(login).await.unwrap();
    // Without a scope, it is what the server wants.
    let login = servers.login("a", &[], APP).await.unwrap();
    assert!(login.url().contains("scope=read&"), "{}", login.url());
    servers.close().await;
}

#[tokio::test]
async fn fi_is_known_by_its_document_rather_than_registered() {
    let (scratch, authority) = (Scratch::new(), Authority::start());
    authority.state().document = true;
    let servers = authority.servers(&scratch, "/mcp", None);
    let login = servers.login("a", &[], APP).await.unwrap();
    let id = "client_id=https%3A%2F%2Ffi.invalid%2Fclient.json&";
    assert!(login.url().contains(id), "{}", login.url());
    assert!(authority.state().got.iter().all(|got| got.0 != "/register"));
    servers.close().await;
}

#[tokio::test]
async fn a_login_does_not_follow_a_server_elsewhere() {
    let (scratch, authority, other) = (Scratch::new(), Authority::start(), Authority::start());
    let servers = authority.servers(&scratch, "/mcp/moved", None);
    let (here, there) = (authority.address, other.address);
    let moved = |status, to| Some((status, format!("http://{to}/mcp")));
    // It asks for no login, and says how to.
    authority.state().moved = moved(302_i32, here);
    logged_in(&servers, &[]).await;
    assert_ne!(hello(&servers).await, "hello");
    authority.state().moved = moved(307_i32, there);
    assert_ne!(hello(&servers).await, "hello");
    assert_eq!(other.state().got, []);
    authority.state().moved = moved(307_i32, here);
    assert_eq!(hello(&servers).await, "hello");
    servers.close().await;
}

#[tokio::test]
async fn a_login_that_cannot_be_says_why() {
    let (scratch, authority) = (Scratch::new(), Authority::start());
    let url = format!("http://{}", authority.address);
    let remote = |path: &str, headers| {
        Server::remote(&format!("{url}{path}?key={MARKER}"), headers, None).unwrap()
    };
    let token = Value::Literal(MARKER.to_owned());
    let token = vec![("Authorization".to_owned(), token)];
    let open = TcpListener::bind("127.0.0.1:0").unwrap();
    let plain = format!("http://{}/mcp", open.local_addr().unwrap());
    let plain = Server::remote(&plain, Vec::new(), None).unwrap();
    let (sender, _got) = mpsc::channel();
    // Nothing waits for it: it ends with the test.
    thread::spawn(move || http(&open, &sender));
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let closed = format!("http://{}/{MARKER}", closed.unwrap());
    let closed = Server::remote(&closed, Vec::new(), None).unwrap();
    let servers = scratch.servers(
        [
            ("plain", plain),
            ("closed", closed),
            ("local", scratch.server("local", "new")),
            ("token", remote("/mcp", token)),
            ("a", remote("/mcp", Vec::new())),
        ],
        LIMIT,
    );
    authority.state().registers = false;
    for (name, expected) in [
        ("nope", "there is no server \"nope\""),
        ("local", "local is a local server: it has no login"),
        ("token", "token has its `Authorization` in `headers`"),
        ("plain", "plain asks for no login"),
        ("closed", "Connection refused"),
        ("a", "only takes clients it knows: register fi there"),
    ] {
        let said = servers.login(name, &[], APP).await.unwrap_err().to_string();
        assert!(said.contains(expected), "{said}");
        assert!(!said.contains(MARKER), "{said}");
    }
    let refused = text(&call(&servers, "mcp__token__hello").await).to_owned();
    assert!(
        refused.contains("it refuses the `Authorization` of `headers`"),
        "{refused}"
    );

    authority.state().registers = true;
    let login = servers.login("a", &[], APP).await.unwrap();
    let other = format!("{}?code={MARKER}&state=other", APP.redirect);
    let said = login.finish(&other).await.unwrap_err().to_string();
    assert!(said.starts_with("cannot log in to a: "), "{said}");
    assert!(!said.contains(MARKER), "{said}");
    assert!(!scratch.path("logins/a.json").exists());
    servers.close().await;
}

#[tokio::test]
async fn a_file_that_is_no_login_is_named_and_not_quoted() {
    let (scratch, authority) = (Scratch::new(), Authority::start());
    let servers = authority.servers(&scratch, "/mcp", None);
    fs::create_dir(scratch.path("logins")).unwrap();
    fs::write(scratch.path("logins/a.json"), format!("\"{MARKER}\"")).unwrap();
    let said = hello(&servers).await;
    assert!(said.contains("is not a login: remove it"), "{said}");
    assert!(said.contains("a.json") && !said.contains(MARKER), "{said}");
    fs::remove_file(scratch.path("logins/a.json")).unwrap();
    fs::create_dir(scratch.path("logins/a.json")).unwrap();
    let said = hello(&servers).await;
    assert!(said.contains("cannot read "), "{said}");
    servers.close().await;
}
