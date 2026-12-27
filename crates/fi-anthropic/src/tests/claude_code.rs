//! Requests with a subscription login.

use super::*;
use crate::{
    Login,
    claude_code::{SessionId, billing, user_agent},
    login::tests::{LATER, Scratch, everything, granted, stored},
};

fn logged_in(name: &str) -> Scratch {
    let scratch = Scratch::new(name);
    scratch.write(&stored("access-1", LATER));
    scratch
}

/// A provider with the login of `scratch`. It waits as the real one does: a mock client would not
/// wait for the lock of the login.
fn with_login(mock: &MockHttpClient, scratch: &Scratch) -> Anthropic {
    let builder = anthropic::Client::builder().http_client(mock.clone());
    Anthropic::with_login(builder, Login::at(&scratch.0), DEFAULT_MODEL).unwrap()
}

/// `read`, which Claude Code has too, and `echo`, which it has not.
fn tools() -> Echo {
    let mut tools = echo();
    tools.0.insert(
        0,
        ToolSpec {
            name: "read".to_owned(),
            description: "Reads.".to_owned(),
            input: raw(r#"{"type":"object"}"#),
        },
    );
    tools
}

fn names(body: &Value) -> Vec<&str> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

/// A call of `name`, then an answer.
fn push_call(mock: &MockHttpClient, id: &str, name: &str) {
    let call = json!([
        {"type": "thinking", "thinking": "", "signature": "signed"},
        {"type": "tool_use", "id": id, "name": name, "input": {}},
    ]);
    mock.push_message_stream(reply(&format!("{id}_call"), &call, "tool_use"));
    mock.push_message_stream(text(&format!("{id}_done")));
}

async fn ask(provider: &Anthropic) -> Result<Turn, AnthropicError> {
    let preamble = Preamble {
        system: "",
        tools: &[],
    };
    let entries = [Entry::User(vec![Content::Text("go".to_owned())])];
    let (events, _shown) = mpsc::unbounded_channel::<Event>();
    let request = Request {
        preamble,
        entries: &entries,
    };
    provider.turn(request, &events).await
}

#[tokio::test]
async fn a_login_request_is_that_of_claude_code() {
    let mock = MockHttpClient::new();
    let scratch = logged_in("request");
    mock.push_message_stream(text("msg_1"));
    let provider = with_login(&mock, &scratch);
    converse(&provider, "Be brief.", &tools(), &mut session(), "go").await;

    let sent = mock.last_request();
    let agent = user_agent();
    let headers: [(&str, Option<&str>); 7] = [
        ("authorization", Some("Bearer access-1")),
        ("x-api-key", None),
        ("accept", Some("application/json")),
        ("anthropic-dangerous-direct-browser-access", Some("true")),
        ("user-agent", Some(agent.as_str())),
        ("x-app", Some("cli")),
        (
            "anthropic-beta",
            Some("claude-code-20250219,oauth-2025-04-20,mid-conversation-output-config-2026-07-01"),
        ),
    ];
    for (name, value) in headers {
        assert_eq!(sent.header(name), value, "{name}");
    }
    let session = sent.header("x-claude-code-session-id").unwrap();
    let groups: Vec<usize> = session.split('-').map(str::len).collect();
    assert_eq!(groups, [8, 4, 4, 4, 12], "{session}");
    let body = sent.json();
    assert_eq!(
        body["system"],
        json!([
            {"type": "text", "text": billing("go")},
            {"type": "text", "text": "You are Claude Code, Anthropic's official CLI for Claude."},
            {"type": "text", "text": "Be brief."},
        ])
    );
    assert_eq!(names(&body), ["Read", "echo"]);
    assert!(!format!("{provider:?}").contains("access-1"));
}

#[tokio::test]
async fn a_key_request_has_nothing_of_it() {
    let mock = MockHttpClient::new();
    mock.push_message_stream(text("msg_1"));
    say(&mock, &tools(), &mut session(), "go").await;

    let sent = mock.last_request();
    assert_ne!(sent.header("accept"), Some("application/json"));
    assert_eq!(
        sent.header("anthropic-dangerous-direct-browser-access"),
        None
    );
    assert_ne!(sent.header("user-agent"), Some(user_agent().as_str()));
    assert_eq!(sent.header("x-claude-code-session-id"), None);
    assert_ne!(sent.header("x-app"), Some("cli"));
    assert_eq!(
        sent.header("anthropic-beta"),
        Some("mid-conversation-output-config-2026-07-01")
    );
    let body = sent.json();
    assert_eq!(body["system"], "Be brief.");
    assert_eq!(names(&body), ["read", "echo"]);
}

#[test]
fn the_fingerprint_is_that_of_claude_code() {
    // The only values that are pinned: they change with the version.
    for (text, fingerprint) in [
        ("go", ".aaf;"),
        // Index 4 is the first half of a surrogate pair.
        ("hey 😀 you there, friend!!", ".1d1;"),
    ] {
        let line = billing(text);
        assert!(line.contains(fingerprint), "{line}");
    }
}

#[test]
fn the_fingerprint_is_of_the_first_text_that_is_sent() {
    let preamble = Preamble {
        system: "",
        tools: &[],
    };
    let image = Content::Media {
        mime: "image/png".to_owned(),
        data: "aGk=".to_owned(),
    };
    let entries = [
        Entry::User(vec![Content::Text(String::new())]),
        Entry::User(vec![image, Content::Text("go".to_owned())]),
        Entry::User(vec![Content::Text("later".to_owned())]),
    ];
    let request = Request {
        preamble,
        entries: &entries,
    };
    let session = SessionId::random().unwrap();
    let params = request::login_params(DEFAULT_MODEL, request, session).unwrap();
    assert_eq!(
        serde_json::to_value(params).unwrap()["system"][0]["text"],
        billing("go")
    );
}

#[tokio::test]
async fn a_tool_of_claude_code_keeps_its_own_name_in_parts() {
    let mock = MockHttpClient::new();
    let scratch = logged_in("names");
    push_call(&mock, "t1", "Read");
    let mut journal = session();
    let provider = with_login(&mock, &scratch);
    converse(&provider, "", &tools(), &mut journal, "go").await;

    let call: Value = serde_json::from_str(&journal.0[2]).unwrap();
    let call = &call["assistant"];
    assert_eq!(call["origin"]["provider"], "anthropic-login");
    assert_eq!(call["parts"][0]["call"]["name"], "read");
    assert_eq!(call["native"]["content"][1]["name"], "Read");
    let again = mock.last_request().json();
    assert_eq!(again["messages"][1]["content"][1]["name"], "Read");
}

#[tokio::test]
async fn turns_of_the_other_credential_are_sent_as_parts() {
    let mock = MockHttpClient::new();
    let scratch = logged_in("switch");
    let mut journal = session();
    push_call(&mock, "t1", "read");
    say(&mock, &tools(), &mut journal, "with a key").await;
    push_call(&mock, "t2", "Read");
    let provider = with_login(&mock, &scratch);
    converse(&provider, "", &tools(), &mut journal, "with a login").await;
    mock.push_message_stream(text("msg_5"));
    say(&mock, &tools(), &mut journal, "with a key").await;

    let bodies = bodies(&mock);
    let call =
        |id: &str, name: &str| json!({"type": "tool_use", "id": id, "name": name, "input": {}});
    // With the login, the turn of the key: no reasoning, the names of Claude Code.
    assert_eq!(
        bodies[2]["messages"][1]["content"],
        json!([call("t1", "Read")])
    );
    // With the key again, its own turn as it came, that of the login without reasoning.
    let messages = &bodies[4]["messages"];
    assert_eq!(messages[1]["content"][0]["type"], "thinking");
    assert_eq!(messages[1]["content"][1], call("t1", "read"));
    assert_eq!(messages[5]["content"], json!([call("t2", "read")]));
}

#[tokio::test]
async fn every_login_request_starts_with_the_one_before() {
    let mock = MockHttpClient::new();
    let scratch = logged_in("prefix");
    let provider = with_login(&mock, &scratch);
    let mut journal = session();
    push_call(&mock, "t1", "Read");
    converse(&provider, "Be brief.", &tools(), &mut journal, "go").await;
    journal.append(&Entry::Effort(Effort::Low)).unwrap();
    mock.push_message_stream(text("msg_3"));
    converse(&provider, "Be brief.", &tools(), &mut journal, "again").await;

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    for pair in requests.windows(2) {
        let (mut before, mut after) = (pair[0].json(), pair[1].json());
        let (old, new) = (before["messages"].take(), after["messages"].take());
        let old = old.as_array().unwrap();
        assert_eq!(new.as_array().unwrap()[..old.len()], old[..]);
        before["diagnostics"].take();
        after["diagnostics"].take();
        assert_eq!(before.to_string(), after.to_string());
        assert_eq!(pair[0].headers, pair[1].headers);
    }
}

#[tokio::test]
async fn two_providers_send_one_refresh() {
    let mock = MockHttpClient::new();
    let scratch = Scratch::new("together");
    scratch.write(&stored("access-1", 1));
    mock.push_json(200, granted("access-2"));
    mock.push_message_stream(text("msg_1"));
    mock.push_message_stream(text("msg_2"));
    let (first, second) = (with_login(&mock, &scratch), with_login(&mock, &scratch));
    let (first, second) = tokio::join!(ask(&first), ask(&second));
    first.unwrap();
    second.unwrap();

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].uri.path(), "/v1/oauth/token");
    for request in &requests[1..] {
        assert_eq!(request.uri.path(), "/v1/messages");
        assert_eq!(request.header("authorization"), Some("Bearer access-2"));
    }
}

#[tokio::test]
async fn a_rejected_token_is_refreshed() {
    let mock = MockHttpClient::new();
    let scratch = logged_in("rejected");
    mock.push_api_error(401, ErrorType::Authentication, "revoked");
    mock.push_json(200, granted("access-2"));
    mock.push_message_stream(text("msg_1"));
    ask(&with_login(&mock, &scratch)).await.unwrap();

    assert_eq!(
        mock.last_request().header("authorization"),
        Some("Bearer access-2")
    );
    assert_eq!(scratch.entry()["access"], "access-2");
}

#[tokio::test]
async fn a_refused_refresh_says_to_log_in() {
    let mock = MockHttpClient::new();
    let scratch = Scratch::new("lost");
    let auth = stored("MARKER", 1);
    scratch.write(&auth);
    mock.push_json(400, json!({"error": "invalid_grant"}));
    let error = ask(&with_login(&mock, &scratch)).await.unwrap_err();

    let shown = everything(&error);
    assert!(shown.contains("run fi login"), "{shown}");
    assert!(!shown.contains("MARKER"), "{shown}");
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(scratch.read(), auth);
}
