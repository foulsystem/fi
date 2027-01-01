// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tools that Claude only sees once it searches for them.

use super::*;

/// `mcp__demo__sum`, deferred, before `echo`, which is not.
fn tools() -> Echo {
    let mut tools = echo();
    tools.0.insert(
        0,
        ToolSpec {
            name: "mcp__demo__sum".to_owned(),
            description: "Adds two numbers.".to_owned(),
            input: raw(
                r#"{"type":"object","properties":{"a":{"type":"integer"},"b":{"type":"integer"}}}"#,
            ),
            deferred: true,
        },
    );
    tools
}

fn search(id: &str) -> Value {
    json!({"type": "server_tool_use", "id": id, "name": "tool_search_tool_bm25",
        "input": {"query": "add"}})
}

fn found(id: &str) -> Value {
    json!({"type": "tool_search_tool_result", "tool_use_id": id, "content": {
        "type": "tool_search_tool_search_result",
        "tool_references": [{"type": "tool_reference", "tool_name": "mcp__demo__sum"}],
    }})
}

fn call(id: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "echo", "input": {"n": 1_i32}})
}

fn said(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

/// The stored entry of a response with these blocks.
fn answered(blocks: &[Value], stop_reason: &str) -> Entry {
    answered_by(ID, blocks, stop_reason)
}

fn answered_by(provider: &str, blocks: &[Value], stop_reason: &str) -> Entry {
    let message = reply("msg_1", &json!(blocks), stop_reason);
    let native = serde_json::to_string(&message).unwrap();
    assistant(provider, Vec::new(), &native)
}

fn user(text: &str) -> Entry {
    Entry::User(vec![Content::Text(text.to_owned())])
}

fn results(id: &str) -> Entry {
    Entry::Results(vec![ToolResult {
        call: CallId::new(id),
        content: vec![Content::Text("1".to_owned())],
        failed: false,
    }])
}

/// The types of the blocks of each message with the role of the model.
fn kinds(entries: &[Entry]) -> Vec<Vec<String>> {
    let sent = messages(entries).unwrap();
    sent.as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "assistant")
        .map(|message| {
            let blocks = message["content"].as_array().unwrap();
            blocks
                .iter()
                .map(|block| block["type"].as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

#[tokio::test]
async fn deferred_tools_come_after_the_search_which_has_the_breakpoint() {
    let mock = MockHttpClient::new();
    mock.push_message_stream(text("msg_1"));
    say(&mock, &tools(), &mut session(), "go").await;

    let sent = &bodies(&mock)[0]["tools"];
    let [ref echo, ref search, ref sum] = sent.as_array().unwrap()[..] else {
        panic!("{sent}");
    };
    assert_eq!(echo["name"], "echo");
    assert_eq!(echo.get("defer_loading"), None);
    assert_eq!(echo.get("cache_control"), None);
    assert_eq!(
        *search,
        json!({"type": "tool_search_tool_bm25_20251119", "name": "tool_search_tool_bm25",
            "cache_control": {"type": "ephemeral", "ttl": "1h"}})
    );
    assert_eq!(sum["name"], "mcp__demo__sum");
    assert_eq!(sum["defer_loading"], true);
    assert_eq!(sum.get("cache_control"), None);
}

#[tokio::test]
async fn a_search_goes_back_as_it_came_and_a_paused_one_goes_on() {
    let mock = MockHttpClient::new();
    let paused = [said("Let me look."), search("s1")];
    let ended = [found("s1"), search("s2"), found("s2"), said("done")];
    mock.push_message_stream(reply("msg_1", &json!(paused), "pause_turn"));
    mock.push_message_stream(reply("msg_2", &json!(ended), "end_turn"));
    mock.push_message_stream(text("msg_3"));
    let mut journal = session();
    say(&mock, &tools(), &mut journal, "go").await;
    say(&mock, &tools(), &mut journal, "again").await;

    let bodies = bodies(&mock);
    let on = &bodies[1]["messages"];
    assert_eq!(on.as_array().unwrap().len(), 2);
    assert_eq!(on[1]["content"], json!(paused));
    let later = &bodies[2]["messages"];
    assert_eq!(later[1]["content"], json!(paused));
    assert_eq!(later[2]["content"], json!(ended));
}

#[test]
fn a_search_beside_a_call_waits_for_its_results_only() {
    let mixed = answered(&[search("s1"), call("t1")], "tool_use");
    let full: &[&str] = &["server_tool_use", "tool_use"];
    let lost: &[&str] = &["tool_use"];

    let mut entries = vec![user("go"), mixed, results("t1")];
    assert_eq!(kinds(&entries), [full]);

    entries.push(answered(&[found("s1"), said("done")], "end_turn"));
    entries.push(user("again"));
    assert_eq!(
        kinds(&entries),
        [full, &["tool_search_tool_result", "text"]]
    );

    // The response that would have had the result was cancelled or refused.
    for after in [
        vec![user("instead")],
        vec![Entry::Effort(Effort::High), Entry::Effort(Effort::Low)],
        vec![answered(&[said("no")], "refusal"), user("instead")],
    ] {
        entries.truncate(3);
        entries.extend(after);
        assert_eq!(kinds(&entries), [lost]);
    }
}

#[test]
fn a_response_that_was_only_a_lost_search_is_left_out() {
    let paused = answered(&[search("s1")], "pause_turn");
    let mut entries = vec![user("go"), paused];
    assert_eq!(kinds(&entries), [["server_tool_use"]]);
    entries.push(user("instead"));
    assert_eq!(kinds(&entries), Vec::<Vec<String>>::new());
}

#[test]
fn of_a_model_that_declined_only_the_searches_that_ran_go_back() {
    let taken = json!({"type": "fallback", "from": {"model": DEFAULT_MODEL},
        "to": {"model": "claude-opus-4-8"},
        "trigger": {"type": "refusal", "category": "cyber"}});
    let blocks = [
        search("s1"),
        found("s1"),
        search("s2"),
        taken,
        search("s3"),
        call("t1"),
    ];
    let entries = [user("go"), answered(&blocks, "tool_use"), results("t1")];
    let sent = messages(&entries).unwrap();
    let ids: Vec<&Value> = sent[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|block| block["type"] == "server_tool_use")
        .map(|block| &block["id"])
        .collect();
    assert_eq!(ids, ["s1", "s3"]);
}

#[tokio::test]
#[ignore = "calls the real API, which costs money: `just live`"]
async fn live_a_deferred_tool_is_found_and_a_lost_search_is_not_refused() {
    let provider = live_provider(DEFAULT_MODEL);
    let system = "MCP servers: demo. Search for their tools.";
    let mut journal = session();
    let ask = "Add 4871 and 90233 with the tool for it.";
    converse(&provider, system, &tools(), &mut journal, ask).await;
    let called = journal.context().unwrap().iter().any(|entry| {
        matches!(*entry, Entry::Assistant { ref parts, .. } if parts.iter().any(|part| {
            matches!(*part, Part::Call(ref call) if call.name == "mcp__demo__sum")
        }))
    });
    assert!(called, "{:?}", journal.0);

    let mut journal = session();
    let id = provider.id();
    let mixed = [search("srvtoolu_1"), call("toolu_1")];
    for entry in [
        user("go"),
        answered_by(id.as_str(), &mixed, "tool_use"),
        results("toolu_1"),
    ] {
        journal.append(&entry).unwrap();
    }
    converse(&provider, system, &tools(), &mut journal, "Say ok.").await;
}
