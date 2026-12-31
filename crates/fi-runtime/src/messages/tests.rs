// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    collections::VecDeque,
    env, fs, future, iter,
    path::{Path, PathBuf},
    process,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use fi_core::{
    Call, CallId, Content, Ended, Entry, Event, Events, Journal as _, Outcome, Part, Provider,
    ProviderId, Report, Request, Stop, Turn, Usage,
};
use fi_extension::{Extension, Extensions, hook};
use fi_store::{Places, Session, Store};
use serde_json::value::RawValue;
use tokio::sync::{mpsc, watch};

use super::{Message, Queue, User, When};
use crate::{Extended, Limits, Toolbox, Workspace, prompt};

/// Nine turns, and nothing compacted.
const LIMITS: Limits = Limits {
    turns: 9,
    limit: u64::MAX,
    idle_limit: u64::MAX,
    cache_lifetime: Duration::ZERO,
};

#[derive(Debug, thiserror::Error)]
#[error("the provider failed")]
struct Failed;

/// What happens during one request.
#[derive(Default)]
struct Step {
    /// What the user sends while the response comes.
    sends: Vec<(When, &'static str)>,
    /// Whether the user cancels then.
    cancels: bool,
    /// A file of the working directory that changes then, and its new text.
    changes: Option<(&'static str, &'static str)>,
    /// None makes the request fail.
    turn: Option<Turn>,
}

fn texts(messages: Vec<Message>) -> Vec<String> {
    messages.into_iter().map(|message| message.text).collect()
}

/// A turn that ends with `stop`. `Stop::Tools` comes with a `read` of `path`.
fn turn(stop: Stop, path: &str) -> Turn {
    let part = if stop == Stop::Tools {
        Part::Call(Call {
            id: CallId::new("c"),
            name: "read".to_owned(),
            input: RawValue::from_string(format!(r#"{{"path":"{path}"}}"#)).unwrap(),
        })
    } else {
        Part::Text("done".to_owned())
    };
    Turn {
        parts: vec![part],
        native: RawValue::from_string("{}".to_owned()).unwrap(),
        stop,
        usage: Usage {
            input: 10,
            ..Usage::default()
        },
    }
}

fn step(stop: Stop) -> Step {
    Step {
        turn: Some(turn(stop, "a.txt")),
        ..Step::default()
    }
}

fn answers() -> Step {
    step(Stop::Done)
}

fn calls() -> Step {
    step(Stop::Tools)
}

/// A scripted provider, and the side of the user while it answers.
struct Script {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<Vec<Entry>>>,
    queue: Arc<Queue>,
    cancel: watch::Sender<bool>,
    cwd: PathBuf,
}

impl Provider for Script {
    type Error = Failed;

    fn id(&self) -> ProviderId {
        ProviderId::new("script")
    }

    fn model(&self) -> &'static str {
        "m"
    }

    fn turn(
        &self,
        request: Request<'_>,
        _: &Events,
    ) -> impl Future<Output = Result<Turn, Failed>> + Send {
        self.requests.lock().unwrap().push(request.entries.to_vec());
        let step = self.steps.lock().unwrap().pop_front().unwrap();
        for (when, text) in step.sends {
            self.queue.push(when, text.to_owned().into());
        }
        if step.cancels {
            self.cancel.send(true).unwrap();
        }
        if let Some((file, text)) = step.changes {
            fs::write(self.cwd.join(file), text).unwrap();
        }
        future::ready(step.turn.ok_or(Failed))
    }
}

/// What a prompt did.
struct Ran {
    /// None when it failed.
    outcome: Option<Outcome>,
    entries: Vec<Entry>,
    requests: Vec<Vec<Entry>>,
    /// The texts of `Event::Sent`.
    sent: Vec<String>,
}

/// A new session with `a.txt` in its working directory, and its tools.
fn scratch(name: &str) -> (Session, Toolbox, PathBuf) {
    let dir = env::temp_dir().join(format!("fi-messages-{}-{name}", process::id()));
    drop(fs::remove_dir_all(&dir));
    let store = Store::open(&dir).unwrap();
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    let places = Places::default();
    let session = store.create(&dir, "system", &[], &places).unwrap();
    let extensions = Arc::new(Extensions::default());
    let (fi, workspace) = (Path::new("fi"), Workspace::new(&dir, []));
    let tools = Toolbox::new(&session, fi, workspace, extensions, false, true).unwrap();
    (session, tools, dir)
}

/// Prompts `go`. `cancel` is what the extensions cancel with, too.
async fn run(
    name: &str,
    steps: Vec<Step>,
    extensions: Extensions,
    queue: &Arc<Queue>,
    cancel: watch::Sender<bool>,
    limits: Limits,
) -> Ran {
    let (mut session, toolbox, cwd) = scratch(name);
    let cancelled = cancel.subscribe();
    let provider = Script {
        steps: Mutex::new(steps.into()),
        requests: Mutex::default(),
        queue: Arc::clone(queue),
        cancel,
        cwd,
    };
    let (events, mut shown) = mpsc::unbounded_channel();
    let tools = Extended {
        tools: &toolbox,
        extensions: &extensions,
    };
    let user = User {
        events: &events,
        cancel: &cancelled,
        queue,
    };
    let outcome = prompt(
        &provider,
        &tools,
        &mut session,
        Some("go".to_owned().into()),
        limits,
        user,
    )
    .await
    .ok();
    Ran {
        outcome,
        entries: session.context().unwrap(),
        requests: provider.requests.into_inner().unwrap(),
        sent: iter::from_fn(|| shown.try_recv().ok())
            .filter_map(|event| {
                if let Event::Sent(text) = event {
                    Some(text)
                } else {
                    None
                }
            })
            .collect(),
    }
}

/// A run that nobody cancels, without extensions.
async fn plain(name: &str, steps: Vec<Step>, limits: Limits) -> Ran {
    let queue = Arc::default();
    let cancel = watch::Sender::new(false);
    run(name, steps, Extensions::default(), &queue, cancel, limits).await
}

/// Sends `messages` while the first call runs.
fn during_a_call(queue: &Arc<Queue>, messages: &'static [(When, &'static str)]) -> Extensions {
    let queue = Arc::clone(queue);
    let sent = AtomicBool::new(false);
    Extensions(vec![Extension {
        tool_call: hook(move |call| {
            if !sent.swap(true, Ordering::Relaxed) {
                for &(when, text) in messages {
                    queue.push(when, text.to_owned().into());
                }
            }
            future::ready(Ok(call))
        }),
        ..Extension::default()
    }])
}

/// One line per entry: its kind, or the text of the user.
fn shape(entries: &[Entry]) -> Vec<&str> {
    entries
        .iter()
        .map(|entry| match *entry {
            Entry::User(ref content) => match content[..] {
                [Content::Text(ref text), ..] => text.as_str(),
                _ => panic!("a message without a text"),
            },
            Entry::Assistant { .. } => "assistant",
            Entry::Results(_) => "results",
            Entry::Effort(_) => "effort",
            Entry::Compaction(_) => "compaction",
            Entry::Report(_) => "report",
        })
        .collect()
}

/// How many contents each message of the user has.
fn sizes(entries: &[Entry]) -> Vec<usize> {
    entries
        .iter()
        .filter_map(|entry| match *entry {
            Entry::User(ref content) => Some(content.len()),
            Entry::Assistant { .. }
            | Entry::Results(_)
            | Entry::Effort(_)
            | Entry::Compaction(_)
            | Entry::Report(_) => None,
        })
        .collect()
}

#[tokio::test]
async fn messages_for_now_follow_the_results_of_the_call_that_runs() {
    let queue = Arc::default();
    let extensions = during_a_call(&queue, &[(When::Now, "first"), (When::Now, "second")]);
    let steps = vec![calls(), answers()];
    let cancel = watch::Sender::new(false);
    let ran = run("now", steps, extensions, &queue, cancel, LIMITS).await;

    assert_eq!(ran.outcome, Some(Outcome::Done));
    let expected = ["go", "assistant", "results", "first", "second", "assistant"];
    assert_eq!(shape(&ran.entries), expected);
    assert_eq!(shape(&ran.requests[1]), expected[..5]);
    assert_eq!(ran.sent, ["go", "first", "second"]);
}

#[tokio::test]
async fn messages_for_the_end_wait_until_the_model_is_done_and_each_gets_an_answer() {
    let queue = Arc::default();
    let extensions = during_a_call(&queue, &[(When::End, "first"), (When::End, "second")]);
    let steps = vec![calls(), answers(), answers(), answers()];
    let cancel = watch::Sender::new(false);
    let ran = run("end", steps, extensions, &queue, cancel, LIMITS).await;

    assert_eq!(ran.outcome, Some(Outcome::Done));
    assert_eq!(
        shape(&ran.entries),
        [
            "go",
            "assistant",
            "results",
            "assistant",
            "first",
            "assistant",
            "second",
            "assistant"
        ]
    );
}

#[tokio::test]
async fn a_message_sent_during_the_last_response_starts_a_turn_and_one_for_now_goes_first() {
    let first = Step {
        sends: vec![(When::End, "later"), (When::Now, "more")],
        ..answers()
    };
    let ran = plain("last", vec![first, answers(), answers()], LIMITS).await;

    assert_eq!(
        shape(&ran.entries),
        ["go", "assistant", "more", "assistant", "later", "assistant"]
    );
}

#[tokio::test]
async fn after_a_stop_the_messages_can_be_taken_back() {
    let both = || vec![(When::End, "later"), (When::Now, "more")];
    let one_turn = Limits { turns: 1, ..LIMITS };
    let cases = [
        (
            "cancelled",
            Step {
                sends: both(),
                cancels: true,
                ..answers()
            },
            LIMITS,
            Some(Outcome::Cancelled),
        ),
        (
            "failed",
            Step {
                sends: both(),
                ..Step::default()
            },
            LIMITS,
            None,
        ),
        (
            "length",
            Step {
                sends: both(),
                ..step(Stop::Length)
            },
            LIMITS,
            Some(Outcome::Length),
        ),
        (
            "refusal",
            Step {
                sends: both(),
                ..step(Stop::Refusal)
            },
            LIMITS,
            Some(Outcome::Refusal),
        ),
        // A message for now would have started the count again.
        (
            "turns",
            Step {
                sends: vec![(When::End, "later")],
                ..calls()
            },
            one_turn,
            Some(Outcome::MaxTurns),
        ),
    ];
    for (name, step, limits, outcome) in cases {
        let waiting: Vec<&str> = if name == "turns" {
            vec!["later"]
        } else {
            vec!["more", "later"]
        };
        let queue = Arc::default();
        let cancel = watch::Sender::new(false);
        let ran = run(
            name,
            vec![step],
            Extensions::default(),
            &queue,
            cancel,
            limits,
        )
        .await;

        assert_eq!(ran.outcome, outcome, "{name}");
        assert_eq!(ran.sent, ["go"], "{name}");
        assert_eq!(sizes(&ran.entries), [1], "{name}");
        assert_eq!(texts(queue.take()), waiting, "{name}");
        assert!(queue.take().is_empty(), "{name}");
    }
}

#[tokio::test]
async fn a_cancel_while_a_message_is_changed_stores_it_as_written_and_leaves_the_rest() {
    let queue: Arc<Queue> = Arc::default();
    let cancel = watch::Sender::new(false);
    let stop = cancel.clone();
    let extensions = Extensions(vec![Extension {
        input: hook(move |text: String| {
            let stop = stop.clone();
            async move {
                if text == "second" {
                    stop.send(true).unwrap();
                    future::pending::<()>().await;
                }
                text.to_uppercase()
            }
        }),
        ..Extension::default()
    }]);
    let first = Step {
        sends: vec![
            (When::Now, "first"),
            (When::Now, "second"),
            (When::Now, "third"),
        ],
        ..answers()
    };
    let ran = run("changed", vec![first], extensions, &queue, cancel, LIMITS).await;

    assert_eq!(ran.outcome, Some(Outcome::Cancelled));
    assert_eq!(ran.sent, ["GO", "FIRST", "second"]);
    assert_eq!(shape(&ran.entries), ["GO", "assistant", "FIRST", "second"]);
    assert_eq!(texts(queue.take()), ["third"]);
}

#[tokio::test]
async fn a_message_taken_back_while_it_is_changed_is_not_stored() {
    let queue: Arc<Queue> = Arc::default();
    let taken = Arc::new(Mutex::new(Vec::new()));
    let extensions = Extensions(vec![Extension {
        input: hook({
            let queue = Arc::clone(&queue);
            let taken = Arc::clone(&taken);
            move |text: String| {
                if text == "more" {
                    taken.lock().unwrap().extend(texts(queue.take()));
                }
                future::ready(text)
            }
        }),
        ..Extension::default()
    }]);
    let first = Step {
        sends: vec![(When::Now, "more")],
        ..answers()
    };
    let cancel = watch::Sender::new(false);
    let ran = run("taken", vec![first], extensions, &queue, cancel, LIMITS).await;

    assert_eq!(ran.outcome, Some(Outcome::Done));
    assert_eq!(shape(&ran.entries), ["go", "assistant"]);
    assert_eq!(*taken.lock().unwrap(), ["more"]);
}

#[test]
fn waiting_messages_are_listed_and_not_taken() {
    let queue = Queue::default();
    queue.push(When::End, "last".to_owned().into());
    queue.push(When::Now, "first".to_owned().into());

    let waiting = [
        (When::Now, "first".to_owned()),
        (When::End, "last".to_owned()),
    ];
    assert_eq!(queue.waiting(), waiting);
    assert_eq!(texts(queue.take()), ["first", "last"]);
    assert_eq!(queue.waiting(), []);
}

/// That of a child that is done.
fn report(session: i64) -> Report {
    Report {
        session,
        entry: 1,
        task: "look".to_owned(),
        ended: Ended::Done,
        text: "Found.".to_owned(),
    }
}

#[tokio::test]
async fn a_queue_waits_for_each_child_and_the_user_does_not_take_its_report() {
    let queue = Queue::default();
    let (cancel, cancelled) = watch::channel(false);
    assert_eq!(queue.wait(&cancelled).await, Some(Outcome::Done));

    queue.child_works();
    let told = async {
        assert!(!queue.interrupts());
        queue.report(report(2));
    };
    let (waited, ()) = tokio::join!(biased; queue.wait(&cancelled), told);
    assert_eq!(waited, None);
    assert!(queue.interrupts());
    assert_eq!(texts(queue.take()), [""; 0]);
    assert_eq!(queue.take_reports(), [report(2)]);

    queue.child_works();
    for when in [When::Now, When::End] {
        queue.push(when, "more".to_owned().into());
        assert_eq!(queue.wait(&cancelled).await, None);
        assert_eq!(texts(queue.take()), ["more"]);
    }
    queue.report(report(2));
    assert_eq!(queue.take_reports(), [report(2)]);
    assert_eq!(queue.wait(&cancelled).await, Some(Outcome::Done));

    queue.owe(vec![report(3)]);
    cancel.send_replace(true);
    assert_eq!(queue.wait(&cancelled).await, Some(Outcome::Cancelled));
    assert_eq!(queue.take_reports(), [report(3)]);
}

#[tokio::test]
async fn a_returning_queue_does_not_wait_and_is_woken_by_a_child_that_was_not_stopped() {
    let report = |session, ended| Report {
        session,
        entry: 1,
        task: "look".to_owned(),
        ended,
        text: String::new(),
    };
    let queue = Queue::returning();
    assert_eq!(queue.turns(9), 9);
    queue.keep_turns(2);
    assert_eq!(queue.turns(9), 2);
    let (_cancel, cancelled) = watch::channel(false);
    queue.child_works();
    queue.child_works();
    assert_eq!(queue.wait(&cancelled).await, Some(Outcome::Done));

    queue.report(report(2, Ended::Stopped));
    let woken = tokio::time::timeout(Duration::from_millis(20), queue.woken()).await;
    assert!(woken.is_err());
    let told = async { queue.report(report(3, Ended::Interrupted)) };
    tokio::join!(biased; queue.woken(), told);
    // A prompt has both to send.
    assert_eq!(queue.wait(&cancelled).await, None);
    let sessions: Vec<i64> = queue.take_reports().iter().map(|one| one.session).collect();
    assert_eq!(sessions, [2, 3]);
}

#[test]
fn a_message_that_cannot_be_stored_keeps_its_place() {
    let queue = Queue::default();
    queue.push(When::Now, "first".to_owned().into());
    queue.push(When::Now, "second".to_owned().into());
    let first = queue.first(When::Now).unwrap();
    let stored = queue.remove_stored(When::Now, &first, |_| Err(Failed));

    assert!(stored.is_err());
    assert_eq!(texts(queue.take()), ["first", "second"]);
}

#[tokio::test]
async fn an_answer_to_a_message_has_all_its_turns() {
    let second = Step {
        sends: vec![(When::Now, "more")],
        ..calls()
    };
    let steps = vec![calls(), second, calls(), answers()];
    let ran = plain("count", steps, Limits { turns: 2, ..LIMITS }).await;

    assert_eq!(ran.outcome, Some(Outcome::Done));
    assert_eq!(ran.requests.len(), 4);
}

#[tokio::test]
async fn a_full_context_is_compacted_once_before_the_message_which_stays_in_full() {
    let message = "a message that is far longer than the limit of the view";
    let first = Step {
        sends: vec![(When::Now, message)],
        ..calls()
    };
    let limits = Limits {
        limit: 5,
        idle_limit: 5,
        ..LIMITS
    };
    let ran = plain("full", vec![first, answers()], limits).await;

    assert_eq!(ran.outcome, Some(Outcome::Done));
    assert_eq!(shape(&ran.requests[1]), ["compaction", message]);
    assert_eq!(shape(&ran.entries), ["compaction", message, "assistant"]);
}

#[tokio::test]
async fn the_notes_of_changed_files_go_with_the_last_message_of_a_group_once() {
    // The file is read by the first call, and changes before the messages are stored.
    let second = Step {
        sends: vec![(When::Now, "first"), (When::Now, "second")],
        changes: Some(("a.txt", "changed\n")),
        turn: Some(turn(Stop::Tools, "b.txt")),
        ..Step::default()
    };
    let third = Step {
        sends: vec![(When::Now, "third")],
        turn: Some(turn(Stop::Tools, "b.txt")),
        ..Step::default()
    };
    let steps = vec![calls(), second, third, answers()];
    let ran = plain("notes", steps, LIMITS).await;

    // The note of one file: what says so, and its new text.
    assert_eq!(sizes(&ran.entries), [1, 1, 3, 1]);
}

#[tokio::test]
async fn a_report_goes_before_the_message_or_after_the_results_of_the_call_that_ran() {
    let queue = Arc::new(Queue::default());
    queue.owe(vec![report(2)]);
    queue.child_works();
    let child = Arc::clone(&queue);
    let extensions = Extensions(vec![Extension {
        tool_call: hook(move |call| {
            child.report(report(3));
            future::ready(Ok(call))
        }),
        ..Extension::default()
    }]);
    let cancel = watch::Sender::new(false);
    let steps = vec![calls(), answers()];
    let ran = run("reports", steps, extensions, &queue, cancel, LIMITS).await;
    assert_eq!(ran.outcome, Some(Outcome::Done));
    let entries = [
        "report",
        "go",
        "assistant",
        "results",
        "report",
        "assistant",
    ];
    assert_eq!(shape(&ran.entries), entries);
}
