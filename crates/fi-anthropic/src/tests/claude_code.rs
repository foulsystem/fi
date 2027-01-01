// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Requests with a subscription login.

use super::*;
use crate::{
    Login,
    claude_code::{billing, user_agent},
    login::tests::{LATER, Scratch, everything, granted, stored},
};

fn logged_in(name: &str) -> Scratch {
    let scratch = Scratch::new(name);
    scratch.write(&stored("access-1", LATER));
    scratch
}

/// Puts the placeholder back where the checksum of the request is, and returns the checksum: it
/// differs from one request to the next, and the server leaves that block out of the cache.
fn unsealed(body: &mut Value) -> String {
    let mut text = body["system"][0]["text"].as_str().unwrap().to_owned();
    // A request with a key has none.
    let Some(at) = text.find("cch=").map(|at| at + "cch=".len()) else {
        return String::new();
    };
    let digits = text.get(at..at + 5).unwrap().to_owned();
    text.replace_range(at..at + 5, "00000");
    body["system"][0]["text"] = json!(text);
    digits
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
            deferred: false,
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
        session: SESSION,
        system: "",
        tools: &[],
    };
    let entries = [Entry::User(vec![Content::Text("go".to_owned())])];
    let (events, _shown) = mpsc::unbounded_channel::<Event>();
    let request = Request {
        preamble,
        entries: &entries,
        tries: &Tries::default(),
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
    let headers: [(&str, Option<&str>); 10] = [
        ("authorization", Some("Bearer access-1")),
        ("x-api-key", None),
        ("accept", Some("application/json")),
        ("anthropic-dangerous-direct-browser-access", Some("true")),
        ("user-agent", Some(agent.as_str())),
        ("x-app", Some("cli")),
        ("x-claude-code-request-class", Some("main")),
        ("x-claude-1p-request-class", Some("main")),
        (
            "x-claude-code-session-id",
            Some("6f1c2b3a-0d4e-4f5a-8b6c-7d8e9fa0b1c2"),
        ),
        (
            "anthropic-beta",
            Some(
                "claude-code-20250219,oauth-2025-04-20,server-side-fallback-2026-07-01,mid-conversation-output-config-2026-07-01",
            ),
        ),
    ];
    for (name, value) in headers {
        assert_eq!(sent.header(name), value, "{name}");
    }
    let mut body = sent.json();
    let digits = unsealed(&mut body);
    assert_ne!(digits, "00000");
    let cached = json!({"type": "ephemeral", "ttl": "1h"});
    assert_eq!(
        body["system"],
        json!([
            {"type": "text", "text": billing("go")},
            {"type": "text", "text": "You are Claude Code, Anthropic's official CLI for Claude."},
            {"type": "text", "text": "Be brief.", "cache_control": cached},
        ])
    );
    assert_eq!(names(&body), ["Read", "echo"]);
    // Only the last tool, since the point covers those before it.
    assert_eq!(body["tools"][0].get("cache_control"), None);
    assert_eq!(body["tools"][1]["cache_control"], cached);
    assert!(!format!("{provider:?}").contains("access-1"));
}

#[tokio::test]
async fn messages_between_turns_keep_each_request_a_prefix_of_the_next() {
    let scratch = logged_in("between");
    for login in [false, true] {
        let mock = MockHttpClient::new();
        let provider = if login {
            with_login(&mock, &scratch)
        } else {
            Anthropic::new(mock.client(), DEFAULT_MODEL)
        };
        let thought = json!({"type": "thinking", "thinking": "I see.", "signature": "signed"});
        let call = json!([thought, {"type": "tool_use", "id": "t1", "name": "echo", "input": {}}]);
        let answer = json!([thought, {"type": "text", "text": "done"}]);
        mock.push_message_stream(reply("msg_1", &call, "tool_use"));
        mock.push_message_stream(reply("msg_2", &answer, "end_turn"));
        mock.push_message_stream(text("msg_3"));
        let tools = echo();
        let preamble = Preamble {
            session: SESSION,
            system: "Be brief.",
            tools: tools.specs(),
        };
        let (events, _shown) = mpsc::unbounded_channel::<Event>();
        let (_cancel, cancelled) = watch::channel(false);
        let mut limits = Limits {
            turns: 9,
            context: u64::MAX,
        };
        let mut journal = session();
        let message = |text: &str| Entry::User(vec![Content::Text(text.to_owned())]);
        journal.append(&message("go")).unwrap();
        // A message waits after the call, two are sent, and one after the answer.
        for (waits, ends) in [(true, Outcome::Waiting), (false, Outcome::Done)] {
            let user = UserSide {
                events: &events,
                cancel: &cancelled,
                waiting: || waits,
            };
            let outcome = fi_core::run(
                &provider,
                &tools,
                &mut journal,
                preamble,
                &mut limits,
                &user,
            )
            .await
            .unwrap();
            assert_eq!(outcome, ends);
            if waits {
                journal.append(&message("one")).unwrap();
                journal.append(&message("two")).unwrap();
            }
        }
        converse(&provider, "Be brief.", &tools, &mut journal, "three").await;

        let requests = bodies(&mock);
        assert_eq!(requests.len(), 3);
        for body in &requests {
            assert_eq!(
                body["thinking"],
                json!({"type": "adaptive", "display": "summarized"})
            );
        }
        for pair in requests.windows(2) {
            let (mut before, mut after) = (pair[0].clone(), pair[1].clone());
            let (old, new) = (before["messages"].take(), after["messages"].take());
            let old = old.as_array().unwrap();
            assert_eq!(new.as_array().unwrap()[..old.len()], old[..]);
            before["diagnostics"].take();
            after["diagnostics"].take();
            unsealed(&mut before);
            unsealed(&mut after);
            assert_eq!(before.to_string(), after.to_string());
        }
        let sent = requests[2]["messages"].to_string();
        for said in ["I see.", "one", "two", "three"] {
            assert!(sent.contains(said), "{said}: {sent}");
        }
    }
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
        Some("server-side-fallback-2026-07-01,mid-conversation-output-config-2026-07-01")
    );
    let body = sent.json();
    assert_eq!(body["system"].as_array().unwrap().len(), 1);
    assert_eq!(body["system"][0]["text"], "Be brief.");
    assert_eq!(names(&body), ["read", "echo"]);
}

#[test]
fn the_fingerprint_is_that_of_claude_code() {
    // The only values that are pinned: they change with the version.
    for (text, fingerprint) in [
        ("go", ".79a;"),
        // Index 4 is the first half of a surrogate pair.
        ("hey 😀 you there, friend!!", ".7f8;"),
    ] {
        let line = billing(text);
        assert!(line.contains(fingerprint), "{line}");
    }
}

#[test]
fn the_fingerprint_is_of_the_first_text_that_is_sent() {
    let preamble = Preamble {
        session: SESSION,
        system: "",
        tools: &[],
    };
    let image = Content::Media {
        mime: "image/png".to_owned(),
        data: "aGk=".to_owned(),
    };
    let user = |text: &str| Entry::User(vec![Content::Text(text.to_owned())]);
    let view = |text: &str| Entry::Compaction(Compaction::View(text.to_owned()));
    // A text of less than 5 characters has the fingerprint of an empty one.
    let first = "the first";
    for entries in [
        [
            user(""),
            Entry::User(vec![image, Content::Text(first.to_owned())]),
            user("later"),
        ],
        [view(""), view(first), user("later")],
    ] {
        let request = Request {
            preamble,
            entries: &entries,
            tries: &Tries::default(),
        };
        let params = request::params(
            Credential::Login,
            DEFAULT_MODEL,
            CacheLifetime::OneHour,
            request,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(params).unwrap()["system"][0]["text"],
            billing(first),
            "{entries:?}"
        );
    }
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
async fn every_tool_of_fi_streams_its_input_and_keeps_its_name() {
    let mock = MockHttpClient::new();
    let scratch = logged_in("four");
    let names_of_fi = ["nu", "read", "edit", "write"];
    let sent = ["nu", "Read", "Edit", "Write"];
    let tools = Echo(
        names_of_fi
            .map(|name| ToolSpec {
                name: name.to_owned(),
                description: String::new(),
                input: raw(r#"{"type":"object"}"#),
                deferred: false,
            })
            .into(),
    );
    let calls: Vec<Value> = sent
        .iter()
        .map(|name| json!({"type": "tool_use", "id": name, "name": name, "input": {}}))
        .collect();
    let eager = |body: &Value| {
        let tools = body["tools"].as_array().unwrap();
        tools
            .iter()
            .all(|tool| tool["eager_input_streaming"] == true)
    };
    for (provider, expected) in [
        (with_login(&mock, &scratch), sent),
        (Anthropic::new(mock.client(), DEFAULT_MODEL), names_of_fi),
    ] {
        mock.push_message_stream(reply("msg_1", &json!(calls), "tool_use"));
        mock.push_message_stream(text("msg_2"));
        let mut journal = session();
        converse(&provider, "", &tools, &mut journal, "go").await;

        let body = mock.last_request().json();
        assert_eq!(names(&body), expected);
        assert!(eager(&body), "{body}");
    }
    // What the login answered comes back under the names of fi.
    let mut journal = session();
    mock.push_message_stream(reply("msg_3", &json!(calls), "tool_use"));
    mock.push_message_stream(text("msg_4"));
    converse(&with_login(&mock, &scratch), "", &tools, &mut journal, "go").await;
    let stored: Value = serde_json::from_str(&journal.0[2]).unwrap();
    let parts = stored["assistant"]["parts"].as_array().unwrap();
    let back: Vec<&Value> = parts.iter().map(|part| &part["call"]["name"]).collect();
    assert_eq!(back, names_of_fi);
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
        unsealed(&mut before);
        unsealed(&mut after);
        assert_eq!(before.to_string(), after.to_string());
        // Each attempt has its own identifier.
        let [mut first, mut second] = [pair[0].headers.clone(), pair[1].headers.clone()];
        assert_ne!(first.remove("x-client-request-id"), None);
        assert_ne!(
            pair[0].headers["x-client-request-id"],
            pair[1].headers["x-client-request-id"]
        );
        second.remove("x-client-request-id");
        assert_eq!(first, second);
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
