// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The servers of `mcp.toml`, in a fi with the feature `mcp` and in one without.
#![expect(
    clippy::unwrap_used,
    reason = "the helpers of a test fail by a panic, as its body does"
)]

use std::{fs, path::PathBuf};

use fi_core::ToolSpec;
use fi_store::{Places, Store};
use serde_json::{Value, json, value::RawValue};

use super::{Sandbox, called, done, result};

#[cfg(feature = "mcp")]
mod present;

/// The names of the MCP tools of a request.
fn tools(request: &str) -> Vec<String> {
    let request: Value = serde_json::from_str(request).unwrap();
    let tools = request.get("tools").and_then(Value::as_array).unwrap();
    tools
        .iter()
        .map(|tool| tool.get("name").unwrap().as_str().unwrap().to_owned())
        .filter(|name| name.starts_with("mcp__"))
        .collect()
}

/// Writes `mcp.toml`, and returns its path.
fn describe(sandbox: &Sandbox, text: &str) -> PathBuf {
    let path = sandbox.root.join("config/fi/mcp.toml");
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_session_goes_on_with_the_tool_of_a_server_that_is_gone() {
    let sandbox = Sandbox::new("mcp-gone");
    let spec = ToolSpec {
        name: "mcp__a__hello".to_owned(),
        description: "says hello".to_owned(),
        input: RawValue::from_string(r#"{"type":"object"}"#.to_owned()).unwrap(),
        deferred: true,
    };
    let store = Store::open(&sandbox.root.join("data/fi")).unwrap();
    let created = store.create(&sandbox.work, "system", &[spec], &Places::default());
    drop(created.unwrap());

    let replies = [called("a", "mcp__a__hello", &json!({})), done()];
    let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["-c", "go"]), &replies);
    assert_eq!(code, Some(0_i32), "{said}");
    assert_eq!(tools(&requests[0]), ["mcp__a__hello"]);
    let (answer, failed) = result(&requests[1], "a");
    assert!(failed && answer.contains("mcp__a__hello"), "{answer}");
    sandbox.remove();
}

#[cfg(not(feature = "mcp"))]
#[test]
fn a_fi_without_mcp_says_so_when_there_are_servers() {
    let sandbox = Sandbox::new("mcp-absent");
    let ask = || {
        let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["go"]), &[done()]);
        assert_eq!(code, Some(0_i32), "{said}");
        assert_eq!(tools(&requests[0]), [""; 0]);
        said
    };
    let said = ask();
    assert!(!said.contains("MCP"), "{said}");
    let path = describe(&sandbox, "[a]\ncommand = 'nowhere'");
    let said = ask();
    let why = format!(
        "not used: {}: this fi was built without MCP",
        path.display()
    );
    assert!(said.contains(&why), "{said}");
    sandbox.remove();
}
