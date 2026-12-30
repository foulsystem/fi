// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! When the base of a review is taken.

use std::{path::Path, sync::Arc, sync::Mutex, time::Duration};

use fi_core::{Content, Entry, Journal as _, Outcome, Part, Stop, Turn};
use fi_store::{Places, Session, Store};
use serde_json::json;
use tokio::sync::{mpsc, watch};

use super::{Script, call, turn};
use crate::{
    Extended, Limits, Message, Queue, Review, User, When, git::tests::Repositories,
    toolbox::Toolbox,
};

/// A call that writes the file `name`, and the answer after its result.
fn writes(name: &str) -> [Turn; 2] {
    let input = json!({"path": name, "content": "new\n"}).to_string();
    [
        turn(Stop::Tools, vec![Part::Call(call(name, "write", &input))]),
        turn(Stop::Done, vec![Part::Text("done".to_owned())]),
    ]
}

/// Answers `message`, or goes on without one, with `turns`.
async fn answer(
    tools: &Toolbox,
    session: &mut Session,
    message: Option<&str>,
    queue: &Queue,
    turns: impl IntoIterator<Item = Turn>,
) {
    let provider = Script(Mutex::new(turns.into_iter().collect()));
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
        queue,
    };
    let extended = Extended {
        tools,
        extensions: &Arc::default(),
    };
    let message = message.map(|text| Message::from(text.to_owned()));
    let outcome = crate::prompt(&provider, &extended, session, message, limits, user).await;
    assert_eq!(outcome.unwrap(), Outcome::Done);
}

/// The paths of the files a review shows.
async fn reviewed(tools: &Toolbox) -> Vec<String> {
    let Review::Changes(files) = tools.review().await.unwrap() else {
        panic!("no changes");
    };
    files.into_iter().map(|file| file.path).collect()
}

#[tokio::test]
async fn only_a_message_that_starts_the_work_moves_the_base() {
    let scratch = Repositories::new("base");
    scratch.repository("app", &["a"]);
    let store = Store::open(&scratch.0.join("data")).unwrap();
    let app = scratch.0.join("app");
    let mut session = store
        .create(&app, "system", &[], &Places::default())
        .unwrap();
    let (fi, workspace) = (Path::new("fi"), scratch.workspace("app"));
    let tools = Toolbox::new(&session, fi, workspace, Arc::default(), false, true).unwrap();
    assert_eq!(tools.review().await.unwrap(), Review::NoBase);

    // The second message is sent while fi works.
    let queue = Queue::default();
    queue.push(When::Now, Message::from("more".to_owned()));
    let [first, _] = writes("first");
    let turns = [first].into_iter().chain(writes("second"));
    answer(&tools, &mut session, Some("go"), &queue, turns).await;
    assert_eq!(reviewed(&tools).await, ["first", "second"]);

    // As a prompt that was interrupted goes on.
    let waits = Entry::User(vec![Content::Text("again".to_owned())]);
    session.append(&waits).unwrap();
    let queue = Queue::default();
    answer(&tools, &mut session, None, &queue, writes("third")).await;
    assert_eq!(reviewed(&tools).await, ["first", "second", "third"]);

    answer(&tools, &mut session, Some("next"), &queue, writes("fourth")).await;
    assert_eq!(reviewed(&tools).await, ["fourth"]);
}
