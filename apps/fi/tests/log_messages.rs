// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The log holds neither the thinking of the model nor a message that waited. The log is that of
//! the whole process, so this test is alone in its file.

use std::{
    collections::VecDeque, env, fmt, fs, future, iter, path::Path, process, sync::Arc, sync::Mutex,
    time::Duration,
};

use fi::log::Level;
use fi_core::{
    Call, CallId, Effort, Event, Events, Outcome, Part, Provider, ProviderId, Request, Stop, Turn,
    Usage,
};
use fi_extension::Extensions;
use fi_runtime::{Extended, Limits, NewSession, Queue, Toolbox, Trust, User, When, Workspace};
use fi_store::Store;
use serde_json::{json, value::RawValue};
use tokio::sync::{mpsc, watch};

/// What must never be logged.
const MARKER: &str = "zebra-4711";

/// Thinks of the marker before each of its turns, which it gives in order.
struct Script(Mutex<VecDeque<Turn>>);

impl Provider for Script {
    type Error = fmt::Error;

    fn id(&self) -> ProviderId {
        ProviderId::new("script")
    }

    fn model(&self) -> &'static str {
        "m"
    }

    fn turn(
        &self,
        _: Request<'_>,
        events: &Events,
    ) -> impl Future<Output = Result<Turn, fmt::Error>> + Send {
        drop(events.send(Event::Thinking(MARKER.to_owned())));
        let next: Option<Turn> = self.0.lock().ok().and_then(|mut turns| turns.pop_front());
        future::ready(next.ok_or(fmt::Error))
    }
}

/// A turn whose message, as the provider sent it, holds the thinking.
#[expect(
    clippy::unwrap_used,
    reason = "the helper of a test fails by a panic, as its body does"
)]
fn turn(stop: Stop, part: Part) -> Turn {
    let native = json!({ "thinking": MARKER }).to_string();
    Turn {
        parts: vec![part],
        native: RawValue::from_string(native).unwrap(),
        stop,
        usage: Usage::default(),
    }
}

#[tokio::test]
async fn the_log_holds_no_thinking_and_no_message_that_waited() {
    let scratch = env::temp_dir().join(format!("fi-log-messages-{}", process::id()));
    drop(fs::remove_dir_all(&scratch));
    let cwd = scratch.join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    let logs = scratch.join("state/log");
    let log = fi::log::start(&logs, Level::Trace).unwrap();

    let call = Part::Call(Call {
        id: CallId::new("c"),
        name: "none".to_owned(),
        input: RawValue::from_string("{}".to_owned()).unwrap(),
    });
    let done = || turn(Stop::Done, Part::Text("done".to_owned()));
    let turns = [turn(Stop::Tools, call), done(), done()];
    let provider = Script(Mutex::new(turns.into()));
    let queue = Queue::default();
    queue.push(When::Now, MARKER.to_owned().into());
    queue.push(When::End, MARKER.to_owned().into());

    let specs = fi_runtime::tools(&Extensions::default()).unwrap().specs;
    let store = Store::open(&scratch.join("data")).unwrap();
    let user = scratch.join("config");
    let path = [("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
    let workspace = Workspace::new(&cwd, path);
    let new = NewSession {
        workspace: &workspace,
        user: &user,
        skills: &[],
        trust: &Trust::default(),
        specs: &specs,
        effort: Effort::High,
        call: None,
    };
    let extensions = Arc::new(Extensions::default());
    let (mut session, _) = fi_runtime::start(store, new, &extensions).await.unwrap();
    let (fi, shared) = (Path::new("fi"), Arc::clone(&extensions));
    let tools = Toolbox::new(&session, fi, workspace, shared, false, true).unwrap();
    let (events, mut shown) = mpsc::unbounded_channel();
    let (_cancel, cancelled) = watch::channel(false);
    let limits = Limits {
        turns: 9,
        limit: u64::MAX,
        idle_limit: u64::MAX,
        cache_lifetime: Duration::ZERO,
    };
    let ended = fi_runtime::prompt(
        &provider,
        &Extended {
            tools: &tools,
            extensions: &extensions,
        },
        &mut session,
        Some("go".to_owned().into()),
        limits,
        User {
            events: &events,
            cancel: &cancelled,
            queue: &queue,
        },
    )
    .await;
    log.write_metrics();

    assert_eq!(ended.unwrap(), Outcome::Done);
    // The marker went through, three times as thinking and twice as a message.
    let marked = iter::from_fn(|| shown.try_recv().ok())
        .filter(|event| match *event {
            Event::Thinking(ref text) | Event::Sent(ref text) => text == MARKER,
            Event::Text(_)
            | Event::Report(_)
            | Event::Call(_)
            | Event::Ran(_)
            | Event::Retry { .. }
            | Event::Usage(_)
            | Event::Compacted { .. }
            | Event::CacheMiss { .. }
            | Event::Slowed { .. }
            | Event::Fallback { .. }
            | Event::Refused { .. } => false,
        })
        .count();
    assert_eq!(marked, 5);

    let text: String = fs::read_dir(&logs)
        .unwrap()
        .map(|file| fs::read_to_string(file.unwrap().path()).unwrap())
        .collect();
    assert!(text.contains(r#""stored""#), "{text}");
    assert!(!text.contains(MARKER), "{text}");

    fs::remove_dir_all(&scratch).unwrap();
}
