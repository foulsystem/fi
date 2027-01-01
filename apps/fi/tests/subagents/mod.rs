// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The binary with sessions that work for another one, and without.
#![expect(
    clippy::indexing_slicing,
    reason = "the helpers of a test fail by a panic, as its body does"
)]

use std::fs;

use fi_store::{Places, Store};
use serde_json::Value;

use super::{Sandbox, done};

#[cfg(feature = "subagents")]
pub(crate) mod present;

/// The names of the tools of a request.
fn tools(request: &str) -> Vec<String> {
    let request: Value = serde_json::from_str(request).unwrap();
    let tools = request["tools"].as_array().unwrap().iter();
    tools
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

pub(crate) fn set(sandbox: &Sandbox, enabled: bool) {
    let dir = sandbox.root.join("config/fi/extensions");
    fs::create_dir_all(&dir).unwrap();
    let text = format!("enabled = {enabled}");
    fs::write(dir.join("subagents.toml"), text).unwrap();
}

#[test]
fn a_session_has_no_delegate_unless_asked() {
    let sandbox = Sandbox::new("no-delegate");
    let ask = || {
        let (code, said, requests) = sandbox.answered(&mut sandbox.fi(&["go"]), &[done()]);
        assert_eq!(code, Some(0_i32), "{said}");
        (said, tools(&requests[0]))
    };
    let (said, own) = ask();
    assert!(!said.contains("subagents"), "{said}");
    assert!(!own.contains(&"delegate".to_owned()));
    set(&sandbox, false);
    assert_eq!(ask().1, own);
    set(&sandbox, true);
    let (said, mut asked) = ask();
    if cfg!(feature = "subagents") {
        assert_eq!(asked.pop().unwrap(), "delegate");
    } else {
        assert!(said.contains("built without subagents"), "{said}");
    }
    assert_eq!(asked, own);
    sandbox.remove();
}

#[test]
fn a_session_with_children_goes_on_without_them() {
    let sandbox = Sandbox::new("children-off");
    sandbox.session();
    let store = || Store::open(&sandbox.root.join("data/fi")).unwrap();
    let call = store().caller(1).unwrap().entry;
    let child = store().create_child(call, &sandbox.work, "system", &[], &Places::default());
    drop(child.unwrap());

    let (code, said, _) = sandbox.answered(&mut sandbox.fi(&["-c", "more"]), &[done()]);
    assert_eq!(code, Some(0_i32), "{said}");
    assert!(said.contains("session 1,"), "{said}");
    sandbox.remove();
}
