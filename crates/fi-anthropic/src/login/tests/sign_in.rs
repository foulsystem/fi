// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Signing in.

use std::{
    future::{self, Ready},
    io::{Read as _, Write as _},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::mpsc,
    thread,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest as _, Sha256};
use url::Url;

use super::*;
use crate::login::Method;

const CLIENT: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CODE_REDIRECT: &str = "https://platform.claude.com/oauth/code/callback";

async fn sign_in<F>(
    scratch: &Scratch,
    mock: &MockHttpClient,
    method: Method,
    ask: F,
) -> Result<(), LoginError>
where
    F: FnOnce(String) -> Ready<Option<String>>,
{
    let builder = anthropic::Client::builder().http_client(mock.clone());
    // Any free port: fi may be signing in on this machine.
    Login::at(&scratch.0)
        .sign_in_with(builder, 0, method, ask)
        .await
}

/// The value of `name` in the URL of the sign-in.
fn param(url: &str, name: &str) -> String {
    let url = Url::parse(url).unwrap();
    let (_, value) = url.query_pairs().find(|pair| pair.0 == name).unwrap();
    value.into_owned()
}

/// The port that the URL of the sign-in sends the browser back to.
fn port(url: &str) -> u16 {
    let redirect = Url::parse(&param(url, "redirect_uri")).unwrap();
    redirect.port().unwrap()
}

/// Requests `target` of the callback, as a browser would. Returns the status line and the page.
fn get(port: u16, target: &str) -> (String, String) {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    write!(stream, "GET {target} HTTP/1.1\r\nhost: localhost\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, page) = response.split_once("\r\n\r\n").unwrap();
    assert!(
        head.contains("content-type: text/plain; charset=utf-8"),
        "{head}"
    );
    (head.lines().next().unwrap().to_owned(), page.to_owned())
}

/// Checks the one request of a sign-in and the login it stored.
fn assert_exchanged(
    scratch: &Scratch,
    mock: &MockHttpClient,
    code: &str,
    state: &str,
    redirect_uri: &str,
) {
    assert_eq!(mock.requests().len(), 1);
    let sent = mock.last_request();
    assert_eq!(sent.uri, "https://platform.claude.com/v1/oauth/token");
    assert_eq!(sent.header("authorization"), None);
    assert_eq!(sent.header("x-api-key"), None);
    assert_eq!(
        sent.json(),
        json!({
            "grant_type": "authorization_code",
            "client_id": CLIENT,
            "code": code,
            "state": state,
            "redirect_uri": redirect_uri,
            "code_verifier": state,
        })
    );
    let entry = scratch.entry();
    assert_eq!(entry["type"], "oauth");
    assert_eq!(entry["access"], "access-1");
    assert_eq!(entry["refresh"], "access-1-refresh");
    assert!(entry["expires"].as_u64().unwrap() > now());
    assert_eq!(mode(&scratch.0.join("auth.json")), 0o600);
}

fn mock() -> MockHttpClient {
    let mock = MockHttpClient::new();
    mock.push_json(200, granted("access-1"));
    mock
}

#[tokio::test]
async fn the_browser_brings_the_code_to_the_callback() {
    let scratch = Scratch::new("callback");
    scratch.write(&format!(r#"{{"openai":{OTHER}}}"#));
    let mock = mock();
    let (send, receive) = mpsc::channel::<String>();
    let browser = thread::spawn(move || {
        let url = receive.recv().unwrap();
        let state = param(&url, "state");
        let targets = [
            format!("/other?code=code-1&state={state}"),
            "/callback?code=code-1&state=wrong".to_owned(),
            format!("/callback?state={state}"),
            format!("/callback?code=code-1&state={state}"),
        ];
        let pages = targets.map(|target| get(port(&url), &target));
        (url, pages)
    });
    let ask = |url| {
        send.send(url).unwrap();
        future::ready(None)
    };
    sign_in(&scratch, &mock, Method::Browser, ask)
        .await
        .unwrap();

    let (url, pages) = browser.join().unwrap();
    let expected = [
        ("404 Not Found", "Not found."),
        ("400 Bad Request", "Sign-in failed: wrong state."),
        ("400 Bad Request", "Sign-in failed: no code."),
        ("200 OK", "fi has the code. You can close this window."),
    ];
    for ((status, page), (code, text)) in pages.into_iter().zip(expected) {
        assert_eq!(status, format!("HTTP/1.1 {code}"));
        assert_eq!(page, text);
    }
    let redirect_uri = format!("http://localhost:{}/callback", port(&url));
    let state = param(&url, "state");
    assert_exchanged(&scratch, &mock, "code-1", &state, &redirect_uri);
    assert!(scratch.read().contains(OTHER));
}

#[tokio::test]
async fn a_pasted_redirect_url_brings_the_code() {
    let scratch = Scratch::new("pasted");
    let mock = mock();
    let mut asked = String::new();
    let ask = |url: String| {
        let pasted = format!(
            "  {}?code=code-1&state={}\n",
            param(&url, "redirect_uri"),
            param(&url, "state")
        );
        asked = url;
        future::ready(Some(pasted))
    };
    sign_in(&scratch, &mock, Method::Browser, ask)
        .await
        .unwrap();

    let state = param(&asked, "state");
    let redirect_uri = format!("http://localhost:{}/callback", port(&asked));
    assert_exchanged(&scratch, &mock, "code-1", &state, &redirect_uri);
}

#[tokio::test]
async fn a_code_copied_from_the_page_is_exchanged() {
    /// What the user pastes, given the `state` of the sign-in.
    type Form = fn(&str) -> String;
    let forms: [(&str, Form); 4] = [
        ("hash", |state| format!("code-1#{state}")),
        ("query", |state| format!("?code=code-1&state={state}")),
        ("pair", |_| "code=code-1".to_owned()),
        ("bare", |_| "code-1".to_owned()),
    ];
    for (name, form) in forms {
        let scratch = Scratch::new(name);
        let mock = mock();
        let mut asked = String::new();
        let ask = |url: String| {
            let pasted = form(&param(&url, "state"));
            asked = url;
            future::ready(Some(pasted))
        };
        sign_in(&scratch, &mock, Method::Code, ask).await.unwrap();

        let state = param(&asked, "state");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&state));
        assert_eq!(state.len(), 43);
        assert_eq!(
            asked,
            format!(
                "https://claude.ai/oauth/authorize?code=true&client_id={CLIENT}&response_type=code\
                 &redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback\
                 &scope=org%3Acreate_api_key+user%3Aprofile+user%3Ainference\
                 +user%3Asessions%3Aclaude_code+user%3Amcp_servers+user%3Afile_upload\
                 &code_challenge={challenge}&code_challenge_method=S256&state={state}"
            )
        );
        assert_exchanged(&scratch, &mock, "code-1", &state, CODE_REDIRECT);
    }
}

#[tokio::test]
async fn a_pasted_value_that_cannot_be_used_is_not_exchanged() {
    let scratch = Scratch::new("unusable");
    let mock = MockHttpClient::new();
    let answers: [(Method, Option<&str>, &str); 7] = [
        (Method::Code, Some("code-1#wrong"), "State"),
        (
            Method::Browser,
            Some("http://localhost/callback?code=code-1&state=wrong"),
            "State",
        ),
        (Method::Browser, Some("code-1#wrong"), "State"),
        (Method::Code, Some("#"), "NoCode"),
        (Method::Code, Some("  "), "NoCode"),
        (Method::Browser, Some("http://localhost/callback"), "NoCode"),
        (Method::Code, None, "NothingPasted"),
    ];
    for (method, pasted, expected) in answers {
        let ask = |_| future::ready(pasted.map(str::to_owned));
        let error = sign_in(&scratch, &mock, method, ask).await.unwrap_err();
        assert_eq!(format!("{error:?}"), expected, "{pasted:?}");
    }
    assert!(mock.requests().is_empty());
    assert!(!scratch.0.exists());
}

#[tokio::test]
async fn a_callback_with_an_error_ends_the_sign_in() {
    let scratch = Scratch::new("denied");
    let mock = MockHttpClient::new();
    let (send, receive) = mpsc::channel::<String>();
    let browser = thread::spawn(move || {
        let url = receive.recv().unwrap();
        let state = param(&url, "state");
        get(
            port(&url),
            &format!("/callback?error=access_denied&state={state}"),
        )
    });
    let ask = |url| {
        send.send(url).unwrap();
        future::ready(None)
    };
    let error = sign_in(&scratch, &mock, Method::Browser, ask)
        .await
        .unwrap_err();

    assert_eq!(error.to_string(), "the sign-in was refused: access_denied");
    let (status, page) = browser.join().unwrap();
    assert_eq!(status, "HTTP/1.1 400 Bad Request");
    assert_eq!(page, "Sign-in failed. You can close this window.");
    assert!(mock.requests().is_empty());
    assert!(!scratch.0.exists());
}

#[tokio::test]
async fn a_taken_port_is_left_for_a_free_one() {
    let scratch = Scratch::new("taken");
    let mock = mock();
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let busy = taken.local_addr().unwrap().port();
    let mut used = busy;
    let builder = anthropic::Client::builder().http_client(mock.clone());
    Login::at(&scratch.0)
        .sign_in_with(builder, busy, Method::Browser, |url| {
            used = port(&url);
            future::ready(Some(format!("code-1#{}", param(&url, "state"))))
        })
        .await
        .unwrap();

    assert_ne!(used, busy);
    assert_eq!(scratch.entry()["access"], "access-1");
}

#[tokio::test]
async fn no_error_and_no_debug_shows_a_token_or_the_code() {
    let paste = |url: String| future::ready(Some(format!("MARKER#{}", param(&url, "state"))));
    let answers: [(u16, Value); 3] = [
        (
            400,
            json!({"error": "invalid_grant", "error_description": "MARKER"}),
        ),
        (500, json!({"error": "MARKER"})),
        (
            200,
            json!({"access_token": "MARKER", "expires_in": 3600_i32}),
        ),
    ];
    let scratch = Scratch::new("silent");
    for (status, body) in answers {
        let mock = MockHttpClient::new();
        mock.push_json(status, body);
        let error = sign_in(&scratch, &mock, Method::Code, paste)
            .await
            .unwrap_err();
        assert!(!everything(&error).contains("MARKER"), "{error:?}");
        assert!(!scratch.0.join("auth.json").exists());
    }

    // The tokens are there and cannot be written.
    let mock = MockHttpClient::new();
    mock.push_json(200, granted("MARKER"));
    scratch.write(r#"{"anthropic": "MARKER""#);
    let error = sign_in(&scratch, &mock, Method::Code, paste)
        .await
        .unwrap_err();
    assert!(matches!(error, LoginError::Parse { .. }), "{error:?}");
    assert!(!everything(&error).contains("MARKER"), "{error:?}");
    assert!(!format!("{:?}", Login::at(&scratch.0)).contains("MARKER"));

    let error = sign_in(&scratch, &mock, Method::Code, |_| {
        future::ready(Some("MARKER#wrong".to_owned()))
    })
    .await
    .unwrap_err();
    assert!(!everything(&error).contains("MARKER"), "{error:?}");
}
