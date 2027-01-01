// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    env, fs, future,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use fi_core::{
    Call, CallId, Compaction, Content, Effort, Ended, Entry, Events, Journal as _, Origin, Outcome,
    Part, Provider, ProviderId, Report, Request, Stop, ToolResult, Turn, Usage,
};
use fi_extension::Extensions;
use fi_store::{Places, Record, Session, Store, estimated_tokens};
use serde_json::value::RawValue;
use tokio::sync::{mpsc, watch};

use super::{HEADER, Limits, Sent, context_tokens, last_answered, last_sent, requested, view};
use crate::{Extended, Queue, Toolbox, User, Workspace, prompt};

const HOUR: Duration = Duration::from_hours(1);

fn raw() -> Box<RawValue> {
    RawValue::from_string("{}".to_owned()).unwrap()
}

/// A usage of `tokens` in all.
fn usage(tokens: u64) -> Usage {
    Usage {
        input: tokens - 3,
        output: 1,
        cache_read: 1,
        cache_write: 1,
        fast: false,
    }
}

fn call(id: &str) -> Part {
    Part::Call(Call {
        id: CallId::new(id),
        name: "read".to_owned(),
        input: RawValue::from_string(r#"{"path":"a.txt"}"#.to_owned()).unwrap(),
    })
}

fn assistant(parts: Vec<Part>, tokens: u64) -> Entry {
    asked("m", parts, tokens)
}

/// The response of `model`.
fn asked(model: &str, parts: Vec<Part>, tokens: u64) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("script"),
            model: model.to_owned(),
        },
        parts,
        native: raw(),
        usage: usage(tokens),
    }
}

fn text(text: &str) -> Content {
    Content::Text(text.to_owned())
}

fn result(call: &str, content: Vec<Content>, failed: bool) -> ToolResult {
    ToolResult {
        call: CallId::new(call),
        content,
        failed,
    }
}

fn compaction() -> Entry {
    Entry::Compaction(Compaction::View("an earlier view".to_owned()))
}

fn record(id: i64, seconds: u64, entry: Entry) -> Record {
    Record {
        id,
        parent: None,
        created_at: SystemTime::UNIX_EPOCH + Duration::from_secs(seconds),
        entry,
    }
}

/// Entries numbered from 1.
fn records(entries: Vec<Entry>) -> Vec<Record> {
    (1..)
        .zip(entries)
        .map(|(id, entry)| record(id, 0, entry))
        .collect()
}

/// A prompt, two rounds of calls, and the results of the last one.
fn calls() -> Vec<Entry> {
    let image = Content::Media {
        mime: "image/png".to_owned(),
        data: "AAAA".to_owned(),
    };
    vec![
        Entry::Effort(Effort::High),
        Entry::User(vec![text("read it"), text("a.txt changed")]),
        assistant(
            vec![Part::Text("I do.".to_owned()), call("a"), call("b")],
            9,
        ),
        Entry::Results(vec![
            result("a", vec![text("old output")], false),
            result("b", vec![text("old error")], true),
        ]),
        assistant(vec![call("c"), call("d")], 9),
        Entry::Results(vec![
            result("c", vec![text("status"), text("latest")], false),
            result("d", vec![image], false),
        ]),
    ]
}

#[test]
fn between_calls_the_view_has_the_latest_results_and_no_older_one() {
    let read = r#"read {"path":"a.txt"}"#;
    let expected = format!(
        "#2 user\nread it\n\n\
         #3 assistant\nI do.\n{read}\n{read} (failed)\n\n\
         #5 assistant\n{read}\n\n\
         #6 output\nstatus\nlatest\n\n\
         #5 assistant\n{read}\n\n\
         #6 output\n[image/png, not seen yet: call the tool again]\n"
    );
    let mut entries = calls();
    assert_eq!(view(&records(entries.clone()), 4096), expected);
    // Whether or not fi ended right after it compacted.
    entries.extend([compaction(), Entry::Effort(Effort::High)]);
    assert_eq!(view(&records(entries.clone()), 4096), expected);
    // Once they are answered, they are gone.
    entries.push(assistant(vec![Part::Text("Done.".to_owned())], 9));
    let answered = view(&records(entries), 4096);
    assert!(!answered.contains("output"), "{answered}");
    assert!(answered.ends_with("\nDone.\n"), "{answered}");
}

#[test]
fn a_report_that_was_answered_leaves_its_heading() {
    let report = |session, said: &str| {
        Entry::Report(Report {
            session,
            entry: 9,
            task: "Look".to_owned(),
            ended: Ended::Done,
            text: said.to_owned(),
        })
    };
    let mut entries = calls();
    entries.extend([report(7, "Found."), report(8, "Nothing.")]);
    // Neither the last results nor the reports were answered.
    let unread = view(&records(entries.clone()), 4096);
    for said in [
        "status",
        "session 7, done: Look\n\nFound.",
        "session 8, done: Look\n\nNothing.",
    ] {
        assert!(unread.contains(said), "{said}: {unread}");
    }
    entries.push(assistant(Vec::new(), 9));
    entries.push(report(7, "More."));
    let answered = view(&records(entries), 4096);
    for (said, kept) in [
        ("status", false),
        ("Found.", false),
        ("Nothing.", false),
        ("session 8, done: Look\n", true),
        ("session 7, done: Look\n\nMore.", true),
    ] {
        assert_eq!(answered.contains(said), kept, "{said}: {answered}");
    }
}

#[test]
fn a_compaction_says_which_sessions_were_started() {
    let (mut session, tools, dir) = scratch("children");
    session.append(&Entry::User(vec![text("go")])).unwrap();
    session.append(&assistant(vec![call("a")], 9)).unwrap();
    let store = Store::open(&dir).unwrap();
    let call = session.head().unwrap().unwrap();
    let mut child = store
        .create_child(call, &dir, "system", &[], &Places::default())
        .unwrap();
    child
        .append(&Entry::User(vec![text("Look\nclosely")]))
        .unwrap();
    let before = Store::open(&dir).unwrap().snapshot(session.id()).unwrap();
    let (history, children) = (&before.history, &before.children);
    let foreseen = crate::filled(before.preamble(), history, children, 200_000).compaction;
    let (events, _shown) = mpsc::unbounded_channel();
    super::now(&mut session, &tools, 200_000, &events).unwrap();
    let context = session.context().unwrap();
    let view = view_of(&context[0]);
    let listed = format!("\n- session {}: Look\n\n#1 user\n", child.id());
    assert!(view.contains(&listed), "{view}");
    assert_eq!(foreseen, Some(estimated_tokens(view.len())));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn compacting_twice_gives_what_compacting_once_gives() {
    let mut twice = records(calls());
    let mut once = records(calls());
    twice.push(record(7, 0, compaction()));
    twice.push(record(8, 0, Entry::Effort(Effort::High)));
    for history in [&mut twice, &mut once] {
        history.push(record(9, 0, assistant(vec![call("e")], 9)));
        let answer = result("e", vec![text("new")], false);
        history.push(record(10, 0, Entry::Results(vec![answer])));
    }
    assert_eq!(view(&twice, 4096), view(&once, 4096));
}

#[test]
fn a_context_passes_above_its_limit_or_the_idle_one_when_the_cache_is_cold() {
    let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    let limits = Limits {
        turns: 1,
        limit: 1000,
        idle_limit: 500,
        cache_lifetime: Duration::from_secs(60),
    };
    for (tokens, sent, passes) in [
        (1001, Some(100), true),
        (1000, Some(100), false),
        (501, Some(41), false),
        (501, Some(40), true),
        (500, Some(0), false),
        // The model was never sent the context.
        (501, None, true),
        (500, None, false),
    ] {
        let passed = limits.passed(tokens, sent.map(at), at(100));
        assert_eq!(passed, passes, "{tokens} {sent:?}");
    }
}

#[test]
fn the_requests_since_the_compaction_are_those_a_cache_may_hold() {
    let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    let user = || Entry::User(vec![text("go")]);
    let sent = |model: &str, effort, seconds| Sent {
        model: model.to_owned(),
        effort,
        fast: model == "b",
        at: at(seconds),
    };
    let mut fast = asked("b", Vec::new(), 2000);
    if let Entry::Assistant { ref mut usage, .. } = fast {
        usage.fast = true;
    }
    let mut history = vec![
        record(1, 100, user()),
        // A cache lasts from the start of the request, not from the response.
        record(2, 150, asked("a", Vec::new(), 1000)),
        record(3, 190, Entry::Effort(Effort::Low)),
        record(4, 200, user()),
        record(5, 250, fast),
        record(6, 300, user()),
    ];
    let none = HashMap::new();
    assert_eq!(requested(&history[..1], &none), Vec::new());
    assert_eq!(context_tokens(&history[..1]), None);
    let both = [sent("a", None, 100), sent("b", Some(Effort::Low), 200)];
    assert_eq!(requested(&history, &none), both);
    assert_eq!(context_tokens(&history), Some(2000));
    // A refresh starts the lifetime again.
    let refreshed = HashMap::from([(5, at(500))]);
    let later = [both[0].clone(), sent("b", Some(Effort::Low), 500)];
    assert_eq!(requested(&history, &refreshed), later);
    history.push(record(7, 350, compaction()));
    assert_eq!(requested(&history, &refreshed), Vec::new());
    assert_eq!(context_tokens(&history), None);
}

#[test]
fn the_request_to_send_again_is_that_of_the_last_response_when_the_provider_gave_it() {
    let provider = script(Vec::new());
    let user = |said: &str| Entry::User(vec![text(said)]);
    let mut entries = vec![user("go"), assistant(Vec::new(), 1000), user("more")];
    let last = |entries: &[Entry]| last_answered(&records(entries.to_vec()), &provider);
    assert!(last(&entries[..1]).is_none());
    // The last message has no response yet.
    let answered = last(&entries).unwrap();
    assert_eq!(answered.by, 2);
    assert_eq!(
        format!("{:?}", answered.entries),
        format!("{:?}", &entries[..1])
    );
    entries.push(assistant(Vec::new(), 1000));
    let answered = last(&entries).unwrap();
    assert_eq!((answered.by, answered.entries.len()), (4, 3));

    let other = Origin {
        provider: ProviderId::new("other"),
        model: "m".to_owned(),
    };
    let mut elsewhere = assistant(Vec::new(), 1000);
    if let Entry::Assistant { ref mut origin, .. } = elsewhere {
        *origin = other;
    }
    for reply in [asked("another", Vec::new(), 1000), elsewhere] {
        entries.push(reply);
        assert!(last(&entries).is_none());
        entries.pop();
    }
    entries.push(compaction());
    assert!(last(&entries).is_none());
}

#[test]
fn a_cache_is_read_by_its_model_and_by_its_effort_when_that_counts() {
    let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    let sent = [
        ("m", Effort::Low, 100),
        ("m", Effort::High, 200),
        ("other", Effort::Low, 300),
    ];
    let sent = sent.map(|(model, effort, seconds)| Sent {
        model: model.to_owned(),
        effort: Some(effort),
        fast: false,
        at: at(seconds),
    });
    for (same_effort, effort, expected) in [
        (false, Effort::Low, Some(200)),
        (false, Effort::Max, Some(200)),
        (true, Effort::Low, Some(100)),
        (true, Effort::High, Some(200)),
        (true, Effort::Max, None),
    ] {
        let provider = Script {
            turns: Mutex::default(),
            same_effort,
        };
        let last = last_sent(&sent, &provider, Some(effort));
        assert_eq!(last, expected.map(at), "{same_effort} {effort:?}");
    }
    let provider = script(Vec::new());
    assert_eq!(last_sent(&sent[2..], &provider, Some(Effort::Low)), None);
    // Fast mode has a cache of its own.
    let fast = sent.map(|sent| Sent { fast: true, ..sent });
    assert_eq!(last_sent(&fast, &provider, Some(Effort::Low)), None);
}

#[test]
fn a_change_of_effort_compacts_from_the_idle_limit_when_it_loses_the_cache() {
    for (same_effort, effort, compacts) in [
        (true, Effort::Low, true),
        (true, Effort::High, false),
        (false, Effort::Low, false),
    ] {
        let (mut session, tools, dir) = scratch("effort");
        for entry in [
            Entry::Effort(Effort::High),
            Entry::User(vec![text("go")]),
            assistant(Vec::new(), 1000),
            Entry::Effort(effort),
        ] {
            session.append(&entry).unwrap();
        }
        let provider = Script {
            turns: Mutex::default(),
            same_effort,
        };
        let limits = Limits {
            turns: 9,
            limit: 1000,
            idle_limit: 999,
            cache_lifetime: HOUR,
        };
        let (events, _shown) = mpsc::unbounded_channel();
        super::when_passed(&mut session, &tools, &provider, limits, &events).unwrap();
        let context = session.context().unwrap();
        let compacted = matches!(context[0], Entry::Compaction(_));
        assert_eq!(compacted, compacts, "{same_effort} {effort:?}");
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// Gives its turns in order.
struct Script {
    turns: Mutex<VecDeque<Turn>>,
    /// Whether its cache only holds for one effort.
    same_effort: bool,
}

fn script(turns: Vec<Turn>) -> Script {
    Script {
        turns: Mutex::new(turns.into()),
        same_effort: false,
    }
}

impl Provider for Script {
    type Error = Infallible;

    fn id(&self) -> ProviderId {
        ProviderId::new("script")
    }

    fn model(&self) -> &'static str {
        "m"
    }

    fn cache_needs_same_effort(&self) -> bool {
        self.same_effort
    }

    fn turn(
        &self,
        _: Request<'_>,
        _: &Events,
    ) -> impl Future<Output = Result<Turn, Infallible>> + Send {
        future::ready(Ok(self.turns.lock().unwrap().pop_front().unwrap()))
    }
}

/// A turn that reads `a.txt` and reports `tokens` in the context.
fn reads(id: &str, tokens: u64) -> Turn {
    Turn {
        parts: vec![call(id)],
        native: raw(),
        stop: Stop::Tools,
        usage: usage(tokens),
    }
}

fn done() -> Turn {
    Turn {
        parts: vec![Part::Text("done".to_owned())],
        native: raw(),
        stop: Stop::Done,
        usage: usage(10),
    }
}

const LINES: &str = "the first line of this file\nthe second line of this file\nthe third line of this file\n\
                     the fourth line of this file\nthe fifth line of this file\nthe sixth line of this file\n";

/// A new session with `a.txt` in its working directory, and its tools.
fn scratch(name: &str) -> (Session, Toolbox, PathBuf) {
    let dir = env::temp_dir().join(format!("fi-compact-{}-{name}", process::id()));
    drop(fs::remove_dir_all(&dir));
    let store = Store::open(&dir).unwrap();
    // Enough lines that `read` leaves them out once they are shown.
    fs::write(dir.join("a.txt"), LINES).unwrap();
    let places = Places::default();
    let session = store.create(&dir, "system", &[], &places).unwrap();
    let extensions = Arc::new(Extensions::default());
    let (fi, workspace) = (Path::new("fi"), Workspace::new(&dir, []));
    let tools = Toolbox::new(&session, fi, workspace, extensions, false, true).unwrap();
    (session, tools, dir)
}

async fn run(
    session: &mut Session,
    tools: &Toolbox,
    turns: Vec<Turn>,
    message: Option<&str>,
    limits: Limits,
) -> Outcome {
    let (events, _shown) = mpsc::unbounded_channel();
    let (_sender, cancel) = watch::channel(false);
    let extensions = Extensions::default();
    let tools = Extended {
        tools,
        extensions: &extensions,
    };
    let provider = script(turns);
    let message = message.map(|text| text.to_owned().into());
    prompt(
        &provider,
        &tools,
        session,
        message,
        limits,
        User {
            events: &events,
            cancel: &cancel,
            queue: &Queue::default(),
        },
    )
    .await
    .unwrap()
}

/// The view of a compaction.
fn view_of(entry: &Entry) -> &str {
    let Entry::Compaction(Compaction::View(ref view)) = *entry else {
        panic!("not a view: {entry:?}");
    };
    assert!(view.starts_with(HEADER), "{view}");
    view
}

#[test]
fn a_view_fills_100_kib_when_the_limit_is_above() {
    let (mut session, tools, dir) = scratch("most");
    // Five fit, with their headings.
    let long = "x".repeat(20_000);
    for _ in 0..10_u8 {
        session.append(&Entry::User(vec![text(&long)])).unwrap();
    }
    let (events, _shown) = mpsc::unbounded_channel();
    super::now(&mut session, &tools, 200_000, &events).unwrap();
    let context = session.context().unwrap();
    assert_eq!(view_of(&context[0]).matches(&long).count(), 5);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_compaction_on_demand_needs_a_response_in_the_context() {
    let (mut session, tools, dir) = scratch("demand");
    let limits = Limits {
        turns: 9,
        limit: u64::MAX,
        idle_limit: u64::MAX,
        cache_lifetime: HOUR,
    };
    let (events, _shown) = mpsc::unbounded_channel();
    session.append(&Entry::User(vec![text("go")])).unwrap();
    let compact = |session: &mut Session| super::compact(session, &tools, limits, &events);

    assert!(!compact(&mut session).unwrap());
    assert_eq!(session.context().unwrap().len(), 1);

    session.append(&assistant(vec![call("a")], 10)).unwrap();
    assert!(compact(&mut session).unwrap());
    view_of(&session.context().unwrap()[0]);

    // The view holds no response.
    assert!(!compact(&mut session).unwrap());
    fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_prompt_compacts_first_when_a_limit_is_passed() {
    // The prompt goes to the model `m`.
    for (last, limit, idle_limit, cache_lifetime, compacts) in [
        ("m", 999, 999, HOUR, true),
        ("m", 1000, 1000, Duration::ZERO, false),
        ("m", 1000, 999, Duration::ZERO, true),
        ("m", 1000, 999, HOUR, false),
        ("other", 1000, 1000, HOUR, false),
        ("other", 1000, 999, HOUR, true),
    ] {
        for message in [Some("next"), None] {
            let (mut session, tools, dir) = scratch("start");
            for entry in [
                Entry::Effort(Effort::Low),
                Entry::User(vec![text("go")]),
                asked(last, vec![call("a")], 1000),
                Entry::Results(vec![result("a", vec![text("out")], false)]),
            ] {
                session.append(&entry).unwrap();
            }
            let limits = Limits {
                turns: 9,
                limit,
                idle_limit,
                cache_lifetime,
            };
            run(&mut session, &tools, vec![done()], message, limits).await;

            let context = session.context().unwrap();
            let case = format!("{last} {limit} {idle_limit} {cache_lifetime:?} {message:?}");
            if compacts {
                // The view, the effort, the message if there is one, and the answer.
                assert_eq!(context.len(), 3 + usize::from(message.is_some()), "{case}");
                let view = view_of(&context[0]);
                assert!(view.contains("#4 output\nout\n"), "{view}");
                assert!(!view.contains("next"), "{view}");
                assert!(matches!(context[1], Entry::Effort(Effort::Low)), "{case}");
            } else {
                assert_eq!(context.len(), 5 + usize::from(message.is_some()), "{case}");
            }
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}

#[tokio::test]
async fn a_full_context_is_compacted_and_the_loop_goes_on() {
    let (mut session, tools, dir) = scratch("full");
    session.append(&Entry::Effort(Effort::High)).unwrap();
    let limits = Limits {
        turns: 9,
        limit: 999,
        idle_limit: 999,
        cache_lifetime: HOUR,
    };
    let turns = vec![reads("a", 1000), reads("b", 10), done()];

    let outcome = run(&mut session, &tools, turns, Some("go"), limits).await;

    assert_eq!(outcome, Outcome::Done);
    let context = session.context().unwrap();
    let [
        ref compacted,
        Entry::Effort(Effort::High),
        Entry::Assistant { .. },
        Entry::Results(ref again),
        Entry::Assistant { .. },
    ] = context[..]
    else {
        panic!("unexpected entries: {context:?}");
    };
    assert!(view_of(compacted).contains(LINES));
    // The model no longer sees the file, so the same `read` returns every line of it.
    assert_eq!(again[0].content[1], text(LINES));

    // The turns before a compaction and after it count together.
    let limits = Limits { turns: 3, ..limits };
    let turns = vec![reads("c", 1000), reads("d", 1000), reads("e", 1000)];
    let before = session.history(None).unwrap().len();
    let outcome = run(&mut session, &tools, turns, Some("more"), limits).await;
    assert_eq!(outcome, Outcome::MaxTurns);
    let history = session.history(None).unwrap();
    let count = |wanted: fn(&Entry) -> bool| {
        history
            .iter()
            .skip(before)
            .filter(|record| wanted(&record.entry))
            .count()
    };
    assert_eq!(count(|entry| matches!(*entry, Entry::Assistant { .. })), 3);
    assert_eq!(count(|entry| matches!(*entry, Entry::Compaction(_))), 2);
    fs::remove_dir_all(&dir).unwrap();
}
