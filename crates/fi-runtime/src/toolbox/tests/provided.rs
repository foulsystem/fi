// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tools that extensions provide.

use std::{fs, path::Path, sync::Arc, time::Duration};

use fi_core::{Call, Content, Effect, Effort, ToolOutput, ToolSpec, Tools as _};
use fi_extension::{Extension, Extensions, Tool, ToolCall, hook};
use fi_store::{Places, Store};
use serde_json::{json, value::RawValue};
use tokio::{sync::watch, time};

use super::{Scratch, call, nu, shown::shown};
use crate::{
    Extended, NewSession, Trust, Workspace,
    git::tests::Repositories,
    output::saved_at,
    toolbox::{Toolbox, cancelled, reply, tools},
};

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: "provided".to_owned(),
        input: RawValue::from_string(r#"{"type":"object"}"#.to_owned()).unwrap(),
        deferred: false,
    }
}

/// The extension `name` with the tool `tool`, which says what it got.
fn provides(name: &'static str, tool: &str) -> Extension {
    let says = |asked: ToolCall| async move {
        let ToolCall { call, session, .. } = asked;
        reply(format!("{} {} in {session}", call.name, call.input), false)
    };
    Extension {
        name,
        tools: vec![Tool::new(spec(tool), says)],
        ..Extension::default()
    }
}

/// The names of `specs`, with a star for those that an extension provides.
fn names(specs: &[ToolSpec]) -> Vec<String> {
    let star = |spec: &ToolSpec| {
        if spec.description == "provided" {
            "*"
        } else {
            ""
        }
    };
    specs
        .iter()
        .map(|spec| format!("{}{}", spec.name, star(spec)))
        .collect()
}

fn text(output: &ToolOutput) -> &str {
    let [Content::Text(ref text)] = output.content[..] else {
        panic!("not one text: {:?}", output.content);
    };
    text
}

#[test]
fn provided_tools_come_after_those_of_fi_or_in_their_place() {
    let list = tools(&Extensions(vec![provides("a", "web")])).unwrap();
    assert_eq!(names(&list.specs), ["nu", "read", "edit", "write", "web*"]);
    assert_eq!(list.clashes, [""; 0]);

    let extensions = Extensions(vec![
        provides("a", "edit"),
        provides("b", "web"),
        provides("c", "web"),
        provides("d", "edit"),
        provides("e", "Read"),
        provides("f", "Web"),
    ]);
    let list = tools(&extensions).unwrap();
    assert_eq!(
        names(&list.specs),
        ["nu", "Read*", "edit*", "write", "web*"]
    );
    assert_eq!(
        list.clashes,
        [
            "a replaces the tool `edit`",
            "tool not used: `web` of c: b has one",
            "tool not used: `edit` of d: a has one",
            "e replaces the tool `Read`",
            "tool not used: `Web` of f: b has one",
        ]
    );
}

#[tokio::test]
async fn a_new_session_stores_the_provided_tools() {
    let scratch = Scratch::new("provided-stored");
    let extensions = Extensions(vec![provides("a", "web")]);
    let workspace = Workspace::new(&scratch.0.join("cwd"), []);
    let new = NewSession {
        workspace: &workspace,
        user: &scratch.0.join("user"),
        skills: &[],
        trust: &Trust::default(),
        specs: &tools(&extensions).unwrap().specs,
        effort: Effort::High,
        call: None,
    };
    let store = Store::open(&scratch.0.join("data")).unwrap();
    let (session, _) = crate::start(store, new, &extensions).await.unwrap();
    let stored = names(session.preamble().tools);
    assert_eq!(stored, ["nu", "read", "edit", "write", "web*"]);
}

#[tokio::test]
async fn a_provided_tool_gets_its_call_and_session_through_the_hooks() {
    let scratch = Scratch::new("provided-hooks");
    let changes = Extension {
        tool_call: hook(|call: Call| async {
            let input = RawValue::from_string(r#"{"q":2}"#.to_owned()).unwrap();
            Ok(Call { input, ..call })
        }),
        tool_result: hook(|(_, output): (Call, ToolOutput)| async move {
            reply(format!("<{}>", text(&output)), false)
        }),
        ..provides("a", "web")
    };
    let session = scratch.session();
    let extensions = Arc::new(Extensions(vec![changes]));
    let workspace = Workspace::new(&scratch.0.join("cwd"), []);
    let shared = Arc::clone(&extensions);
    let toolbox = Toolbox::new(&session, Path::new("fi"), workspace, shared, false, true).unwrap();
    let extended = Extended {
        tools: &toolbox,
        extensions: &extensions,
    };
    let (_sender, cancel) = watch::channel(false);
    let output = extended.run(&call("c", "web", r#"{"q":1}"#), &cancel).await;
    let said = format!(r#"<web {{"q":2}} in {}>"#, session.id());
    assert_eq!(text(&output), said);
}

#[tokio::test]
async fn a_provided_tool_learns_of_a_cancel_and_leaves_the_shell_free() {
    let scratch = Scratch::new("provided-cancel");
    let waits = |asked: ToolCall| async move {
        cancelled(&asked.cancel).await;
        reply("stopped".to_owned(), true)
    };
    let tools = scratch.extended(Extension {
        tools: vec![Tool::new(spec("wait"), waits)],
        ..Extension::default()
    });
    let (sender, cancel) = watch::channel(false);
    let call = call("c", "wait", "{}");
    let user = async {
        let free = time::timeout(Duration::from_secs(20), nu(&tools, "1")).await;
        assert_eq!(free.unwrap(), (false, "1\n".to_owned()));
        sender.send_replace(true);
    };
    let (output, ()) = tokio::join!(tools.run(&call, &cancel), user);
    assert_eq!((text(&output), output.effect), ("stopped", Effect::Ran));
}

#[tokio::test]
async fn a_long_text_of_a_provided_tool_is_cut_and_saved() {
    let scratch = Scratch::new("provided-long");
    let says = |asked: ToolCall| async move {
        let length = asked
            .call
            .input
            .get()
            .trim_matches(['{', '}', '"', ':', '1']);
        reply("x".repeat(length.parse().unwrap()), false)
    };
    let tools = scratch.extended(Extension {
        tools: vec![Tool::new(spec("long"), says)],
        ..Extension::default()
    });
    let (_sender, cancel) = watch::channel(false);
    let whole = tools
        .run(&call("c", "long", r#"{"8192":1}"#), &cancel)
        .await;
    assert_eq!(text(&whole), "x".repeat(8192));
    let long = tools
        .run(&call("c", "long", r#"{"8193":1}"#), &cancel)
        .await;
    let path = saved_at(text(&long)).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "x".repeat(8193));
}

#[tokio::test]
async fn an_image_of_a_provided_tool_is_one_the_api_takes() {
    let scratch = Scratch::new("provided-image");
    let media = |mime: &str, data: &str| Content::Media {
        mime: mime.to_owned(),
        data: data.to_owned(),
    };
    // A GIF of 1 x 1 px, and the start of an SVG.
    let (gif, svg) = ("R0lGODdhAQABAAAAAA==", "PHN2Zz4=");
    let content = vec![media("image/png", gif), media("image/svg+xml", svg)];
    let shows = move |_| {
        let mut output = reply(String::new(), false);
        output.content.clone_from(&content);
        async move { output }
    };
    let tools = scratch.extended(Extension {
        tools: vec![Tool::new(spec("show"), shows)],
        ..Extension::default()
    });
    let (_sender, cancel) = watch::channel(false);
    let output = tools.run(&call("c", "show", "{}"), &cancel).await;
    let [ref image, Content::Text(ref why)] = *output.content else {
        panic!("{output:?}");
    };
    assert_eq!(*image, media("image/gif", gif));
    assert!(why.starts_with("image left out: not a PNG"), "{why}");
}

#[tokio::test]
async fn a_provided_tool_does_not_run_without_a_json_object() {
    let scratch = Scratch::new("provided-json");
    let tools = scratch.extended(provides("a", "web"));
    let (_sender, cancel) = watch::channel(false);
    for (input, why) in [
        (r#"{"INVALID_JSON":"{"}"#, "not valid JSON"),
        ("1", "not a JSON object"),
    ] {
        let output = tools.run(&call("c", "web", input), &cancel).await;
        assert!(output.failed);
        assert!(text(&output).contains(why), "{output:?}");
    }
}

#[tokio::test]
async fn nothing_is_learned_from_a_tool_that_replaces_one_of_fi() {
    let scratch = Scratch::new("provided-learn");
    let input = json!({"path": "a", "content": "one\n"}).to_string();
    let (_sender, cancel) = watch::channel(false);
    for (extension, learned) in [
        (Extension::default(), true),
        (provides("a", "write"), false),
    ] {
        let tools = scratch.extended(extension);
        let before = format!("{:?}", shown(&tools));
        let call = call("c", "write", &input);
        let output = tools.run(&call, &cancel).await;
        assert!(!output.failed, "{output:?}");
        tools.seen(&call, &output);
        assert_eq!(format!("{:?}", shown(&tools)) != before, learned);
    }
}

#[tokio::test]
async fn git_is_asked_after_a_provided_tool() {
    let scratch = Repositories::new("provided");
    scratch.repository("app", &["a"]);
    let store = Store::open(&scratch.0.join("data")).unwrap();
    let app = scratch.0.join("app");
    let session = store
        .create(&app, "system", &[], &Places::default())
        .unwrap();
    // Also after one that takes the place of the `read` of fi, which changes nothing.
    let extensions = Arc::new(Extensions(vec![provides("a", "read")]));
    let (fi, workspace) = (Path::new("fi"), scratch.workspace("app"));
    let tools = Toolbox::new(&session, fi, workspace, extensions, false, true).unwrap();
    let (_sender, cancel) = watch::channel(false);
    tools.run(&call("c", "read", "{}"), &cancel).await;
    assert_eq!(
        session.checkout().current().unwrap().subject,
        "first commit"
    );
}
