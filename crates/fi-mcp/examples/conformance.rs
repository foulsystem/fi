// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The client that `just conformance` tests: it lists the tools of the server at the URL it is
//! given, and calls them as fi does.

use std::{collections::BTreeMap, env, error::Error};

use fi_core::{Call, CallId};
use fi_extension::{Extension, Tool, ToolCall};
use fi_mcp::{Host, Name, Server, Servers};
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};
use tokio::sync::watch;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let url = env::args().next_back().ok_or("no URL")?;
    let server = BTreeMap::from([(Name::new("test")?, Server::remote(&url, Vec::new())?)]);
    let host = Host {
        env: Vec::new(),
        variable: Box::new(|_| None),
        directory: env::temp_dir(),
        logs: env::temp_dir(),
    };
    let servers = Servers::new(server, host);
    let listed = servers.list().await;
    for left in &listed.left {
        eprintln!("{left}");
    }
    let Extension { tools, .. } = servers.extension(listed.specs);
    let context: Value = match env::var("MCP_CONFORMANCE_CONTEXT") {
        Ok(context) => serde_json::from_str(&context)?,
        Err(_) => Value::Null,
    };
    if let Some(calls) = context.get("toolCalls").and_then(Value::as_array) {
        for call in calls {
            let name = call.get("name").and_then(Value::as_str).ok_or("no name")?;
            let name = format!("mcp__test__{name}");
            let tool = tools.iter().find(|tool| tool.spec.name == name);
            run(tool.ok_or(name)?, to_raw_value(&call.get("arguments"))?).await;
        }
    } else {
        // Those of the tool `add_numbers`. The others do not look at theirs.
        let arguments = to_raw_value(&json!({"a": 5_i32, "b": 3_i32}))?;
        for tool in &tools {
            run(tool, arguments.clone()).await;
        }
    }
    servers.close().await;
    Ok(())
}

async fn run(tool: &Tool, input: Box<RawValue>) {
    let (_sender, cancel) = watch::channel(false);
    let call = Call {
        id: CallId::new("1"),
        name: tool.spec.name.clone(),
        input,
    };
    let call = ToolCall {
        call,
        cancel,
        session: 1,
    };
    eprintln!("{}: {:?}", tool.spec.name, (tool.run)(call).await);
}
