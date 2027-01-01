// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The client that `just conformance` tests: it lists the tools of the server at the URL it is
//! given, calls them as fi does, and logs in when it is told to, as a user would.

use std::{collections::BTreeMap, env, error::Error};

use fi_core::{Call, CallId, Content, ToolOutput};
use fi_extension::{Extension, Tool, ToolCall};
use fi_mcp::{App, Client, Host, Name, Server, Servers, Value as Setting};
use reqwest::redirect::Policy;
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};
use tokio::sync::watch;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The name of the server.
const SERVER: &str = "test";
/// What the suite knows its client by.
const APP: App = App {
    document: "https://conformance-test.local/client-metadata.json",
    redirect: "http://localhost:3000/callback",
};
/// How often a user would log in before they give up.
const LOGINS: usize = 3;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let url = env::args().next_back().ok_or("no URL")?;
    let context: Value = match env::var("MCP_CONFORMANCE_CONTEXT") {
        Ok(context) => serde_json::from_str(&context)?,
        Err(_) => Value::Null,
    };
    let text = |key| context.get(key).and_then(Value::as_str).map(str::to_owned);
    let client = text("client_id").map(|id| Client {
        id,
        secret: text("client_secret").map(Setting::Literal),
    });
    let server = Server::remote(&url, Vec::new(), client)?;
    let scratch = tempfile::tempdir()?;
    let host = Host {
        env: Vec::new(),
        variable: Box::new(|_| None),
        directory: scratch.path().to_owned(),
        logs: scratch.path().to_owned(),
        logins: scratch.path().to_owned(),
    };
    let servers = Servers::new(BTreeMap::from([(Name::new(SERVER)?, server)]), host);

    let mut listed = servers.list().await;
    for _ in 0..LOGINS {
        let Some(scopes) = asked(&listed.left.join("\n")) else {
            break;
        };
        login(&servers, &scopes).await?;
        listed = servers.list().await;
    }
    for left in &listed.left {
        eprintln!("{left}");
    }
    let Extension { tools, .. } = servers.extension(listed.specs);
    if let Some(calls) = context.get("toolCalls").and_then(Value::as_array) {
        for call in calls {
            let name = call.get("name").and_then(Value::as_str).ok_or("no name")?;
            let name = format!("mcp__{SERVER}__{name}");
            let tool = tools.iter().find(|tool| tool.spec.name == name);
            let arguments = to_raw_value(&call.get("arguments"))?;
            run(&servers, tool.ok_or(name)?, &arguments).await?;
        }
    } else {
        // Those of the tool `add_numbers`. The others do not look at theirs.
        let arguments = to_raw_value(&json!({"a": 5_i32, "b": 3_i32}))?;
        for tool in &tools {
            run(&servers, tool, &arguments).await?;
        }
    }
    servers.close().await;
    Ok(())
}

/// Calls `tool`, again after each login that its output asks for.
async fn run(servers: &Servers, tool: &Tool, input: &RawValue) -> Result<()> {
    for _ in 0..=LOGINS {
        let (_sender, cancel) = watch::channel(false);
        let call = Call {
            id: CallId::new("1"),
            name: tool.spec.name.clone(),
            input: input.to_owned(),
        };
        let call = ToolCall {
            call,
            cancel,
            session: 1,
        };
        let output: ToolOutput = (tool.run)(call).await;
        eprintln!("{}: {output:?}", tool.spec.name);
        let text = output.content.first().and_then(|content| match *content {
            Content::Text(ref text) if output.failed => Some(text),
            Content::Text(_) | Content::Media { .. } => None,
        });
        let Some(scopes) = text.and_then(|text| asked(text)) else {
            break;
        };
        login(servers, &scopes).await?;
    }
    Ok(())
}

/// The scopes of the login that `text` tells the user to do.
fn asked(text: &str) -> Option<Vec<String>> {
    let (_, arguments) = text.split_once(&format!("fi mcp login {SERVER}"))?;
    let scopes = arguments.split(" --scope ").skip(1);
    Some(scopes.map(|scope| scope.trim().to_owned()).collect())
}

/// Logs in without a browser: the authorization server of the suite allows it at once.
async fn login(servers: &Servers, scopes: &[String]) -> Result<()> {
    let login = servers.login(SERVER, scopes, APP).await?;
    eprintln!("login with {scopes:?} at {}", login.url());
    let browser = reqwest::Client::builder()
        .redirect(Policy::none())
        .build()?;
    let answer = browser.get(login.url()).send().await?;
    let redirect = answer.headers().get("location").ok_or("no redirect")?;
    login.finish(redirect.to_str()?).await?;
    Ok(())
}
