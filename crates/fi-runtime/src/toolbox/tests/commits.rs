// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! When git is asked what is checked out, which the entries say.

use std::{fs, path::Path, sync::Arc, time::Duration};

use fi_core::{Effort, Journal as _, Outcome, Part, Stop, Tools as _};
use fi_extension::Extensions;
use fi_store::{Places, Session, Store};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::{Script, call, turn};
use crate::{
    Extended, Limits, NewSession, Queue, User, Workspace,
    git::tests::{Repositories, asked, hanging},
    toolbox::Toolbox,
};

/// The subject and dirtiness of what is checked out.
fn current(session: &Session) -> (String, bool) {
    let commit = session.checkout().current().unwrap();
    (commit.subject, commit.dirty)
}

async fn run(tools: &Toolbox, name: &str, input: Value) {
    let (_sender, cancel) = watch::channel(false);
    let output = tools
        .run(&call("c", name, &input.to_string()), &cancel)
        .await;
    assert!(!output.failed, "{output:?}");
}

#[tokio::test]
async fn git_is_asked_after_each_call_that_may_have_changed_it() {
    let scratch = Repositories::new("calls");
    scratch.repository("app", &["a"]);
    let app = scratch.0.join("app");
    let store = Store::open(&scratch.0.join("data")).unwrap();
    let session = store
        .create(&app, "system", &[], &Places::default())
        .unwrap();
    let (fi, workspace) = (Path::new("fi"), scratch.workspace("app"));
    let tools = Toolbox::new(&session, fi, workspace, Arc::default(), false, true).unwrap();

    run(&tools, "write", json!({"path": "a", "content": "two\n"})).await;
    assert_eq!(current(&session), ("first commit".to_owned(), true));
    scratch.git("app", &["commit", "--quiet", "--all", "-m", "second"]);
    // `read` changes nothing.
    run(&tools, "read", json!({"path": "a"})).await;
    assert_eq!(current(&session), ("first commit".to_owned(), true));
    let edits = json!([{"old": "two", "new": "three"}]);
    run(&tools, "edit", json!({"path": "a", "edits": edits})).await;
    assert_eq!(current(&session), ("second".to_owned(), true));
    let command = "^git commit --quiet --all -m third";
    run(&tools, "nu", json!({"command": command})).await;
    assert_eq!(current(&session), ("third".to_owned(), false));
}

/// Starts a session in `workspace`, whose data and user directories are in `scratch`, and answers
/// one prompt.
async fn answer(scratch: &Path, workspace: &Workspace) -> Session {
    let store = Store::open(&scratch.join("data")).unwrap();
    let user = scratch.join("user");
    let new = NewSession {
        workspace,
        user: &user,
        skills: &[],
        trust: &crate::Trust::default(),
        specs: &[],
        effort: Effort::High,
    };
    let extensions = Arc::new(Extensions::default());
    let (mut session, _) = crate::start(store, new, &extensions).await.unwrap();
    let fi = Path::new("fi");
    let tools = Toolbox::new(&session, fi, workspace.clone(), Arc::default(), false, true).unwrap();
    let done = turn(Stop::Done, vec![Part::Text("done".to_owned())]);
    let provider = Script(std::sync::Mutex::new([done].into()));
    let (events, _shown) = mpsc::unbounded_channel();
    let (_sender, cancel) = watch::channel(false);
    let limits = Limits {
        turns: 9,
        limit: u64::MAX,
        idle_limit: u64::MAX,
        cache_lifetime: Duration::ZERO,
    };
    let user = User {
        events: &events,
        cancel: &cancel,
        queue: &Queue::default(),
    };
    let extended = Extended {
        tools: &tools,
        extensions: &extensions,
    };
    let text = Some("go".to_owned());
    let outcome = crate::prompt(&provider, &extended, &mut session, text, limits, user).await;
    assert_eq!(outcome.unwrap(), Outcome::Done);
    session
}

#[tokio::test]
async fn a_session_knows_its_languages_and_its_commit_from_the_first_message() {
    let scratch = Repositories::new("first");
    scratch.repository("app", &["a.rs"]);
    let session = answer(&scratch.0, &scratch.workspace("app")).await;
    assert!(session.has_language().unwrap());
    assert_eq!(current(&session), ("first commit".to_owned(), false));
}

#[tokio::test]
async fn with_a_git_that_hangs_the_prompt_is_answered() {
    let scratch = Repositories::new("hung");
    fs::create_dir(scratch.0.join("app")).unwrap();
    let workspace = hanging(&scratch.0.join("app"));
    let session = answer(&scratch.0, &workspace).await;
    assert_eq!(session.checkout().current(), None);
    assert_eq!(session.context().unwrap().len(), 3);
    assert_eq!(asked(&scratch.0.join("app")), 1);
}
