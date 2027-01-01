// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The loop.

use std::time::{Instant, SystemTime};

use metrics::{counter, histogram};
use tokio::sync::watch;
use tracing::{Instrument as _, field, info_span};

use crate::{
    contract::{
        Cancel, Effect, Event, Events, Journal, Limits, LoopError, Outcome, Preamble, Provider,
        Request, Stop, Tools, Turn, UserSide,
    },
    entry::{Call, Content, Entry, Origin, Part, ToolResult},
    record::{ToolRun, Tries},
};

/// Runs turns until the model is done or something stops it.
///
/// # Errors
///
/// When the provider or the journal fails. What was stored before stays valid.
pub async fn run<P: Provider, T: Tools, J: Journal, W: Fn() -> bool>(
    provider: &P,
    tools: &T,
    journal: &mut J,
    preamble: Preamble<'_>,
    limits: &mut Limits,
    user: &UserSide<'_, W>,
) -> Result<Outcome, LoopError<P::Error, J::Error>> {
    let mut stop_signal: watch::Receiver<bool> = user.cancel.clone();
    loop {
        if limits.turns == 0 {
            return Ok(Outcome::MaxTurns);
        }
        limits.turns = limits.turns.saturating_sub(1);
        let entries = journal.context().map_err(LoopError::Journal)?;
        let tries = Tries::default();
        let request = Request {
            preamble,
            entries: &entries,
            tries: &tries,
        };
        // The turn is dropped with this statement, which ends a try still under way.
        let answered = tokio::select! {
            biased;
            _ = stop_signal.wait_for(|stop| *stop) => None,
            turn = ask(provider, request, user.events) => Some(turn),
        };
        let turn = match answered {
            Some(Ok(turn)) => turn,
            unanswered => {
                journal
                    .tries(&tries.into_vec(), false)
                    .map_err(LoopError::Journal)?;
                return match unanswered {
                    Some(Err(error)) => Err(LoopError::Provider(error)),
                    Some(Ok(_)) | None => Ok(Outcome::Cancelled),
                };
            }
        };
        let calls: Vec<Call> = turn
            .parts
            .iter()
            .filter_map(|part| match *part {
                Part::Call(ref call) => Some(call.clone()),
                Part::Text(_) => None,
            })
            .collect();
        journal
            .append(&Entry::Assistant {
                origin: Origin {
                    provider: provider.id(),
                    model: provider.model().to_owned(),
                },
                parts: turn.parts,
                native: turn.native,
                usage: turn.usage,
            })
            .map_err(LoopError::Journal)?;
        journal
            .tries(&tries.into_vec(), true)
            .map_err(LoopError::Journal)?;
        send(user.events, Event::Usage(turn.usage));
        if !calls.is_empty() {
            let mut results: Vec<ToolResult> = Vec::with_capacity(calls.len());
            let mut ran: Vec<ToolRun> = Vec::new();
            for call in calls {
                let (result, run) = answer(tools, call, turn.stop, user.events, user.cancel).await;
                results.push(result);
                ran.extend(run);
            }
            journal
                .append(&Entry::Results(results))
                .map_err(LoopError::Journal)?;
            journal.calls(&ran).map_err(LoopError::Journal)?;
        }
        if *user.cancel.borrow() {
            return Ok(Outcome::Cancelled);
        }
        match turn.stop {
            Stop::Done => return Ok(Outcome::Done),
            Stop::Length => return Ok(Outcome::Length),
            Stop::Refusal => return Ok(Outcome::Refusal),
            Stop::Tools if (user.waiting)() => return Ok(Outcome::Waiting),
            Stop::Tools if limits.turns > 0 && turn.usage.context() > limits.context => {
                return Ok(Outcome::ContextFull);
            }
            Stop::Tools | Stop::Pause => {}
        }
    }
}

/// One turn of the provider, in its span, which ends with the response, a cancelled one too. It is
/// measured unless it is cancelled.
async fn ask<P: Provider>(
    provider: &P,
    request: Request<'_>,
    events: &Events,
) -> Result<Turn, P::Error> {
    let span = info_span!(
        "turn",
        model = provider.model(),
        stop = field::Empty,
        input = field::Empty,
        output = field::Empty,
        cache_read = field::Empty,
        cache_write = field::Empty,
        failed = field::Empty,
    );
    let model: String = provider.model().to_owned();
    let start = Instant::now();
    let answered = provider
        .turn(request, events)
        .instrument(span.clone())
        .await;
    histogram!("fi_turn_seconds", "model" => model.clone()).record(start.elapsed());
    if let Ok(ref turn) = answered {
        for (kind, tokens) in [
            ("input", turn.usage.input),
            ("output", turn.usage.output),
            ("cache_read", turn.usage.cache_read),
            ("cache_write", turn.usage.cache_write),
        ] {
            counter!("fi_tokens_total", "model" => model.clone(), "kind" => kind, "purpose" => "turn")
                .increment(tokens);
        }
        span.record("stop", field::debug(turn.stop));
        span.record("input", turn.usage.input);
        span.record("output", turn.usage.output);
        span.record("cache_read", turn.usage.cache_read);
        span.record("cache_write", turn.usage.cache_write);
    }
    span.record("failed", answered.is_err());
    answered
}

/// Runs a call, or says why it did not run. Every stored call needs an answer. What is recorded
/// comes with it when a tool ran.
async fn answer<T: Tools>(
    tools: &T,
    call: Call,
    stop: Stop,
    events: &Events,
    cancel: &Cancel,
) -> (ToolResult, Option<ToolRun>) {
    let refused = |text: &str| {
        let result = ToolResult {
            call: call.id.clone(),
            content: vec![Content::Text(text.to_owned())],
            failed: true,
        };
        (result, None)
    };
    if stop != Stop::Tools {
        return refused("not run: the response was cut off");
    }
    if *cancel.borrow() {
        return refused("cancelled by user");
    }
    send(events, Event::Call(call.clone()));
    // The log takes no text from the model, which chooses the name, nor from a server, which names
    // its deferred tools.
    let tool: &str = match tools.specs().iter().find(|spec| spec.name == call.name) {
        Some(spec) if spec.deferred => "deferred",
        Some(_) => &call.name,
        None => "unknown",
    };
    let span = info_span!("tool", tool, failed = field::Empty, bytes = field::Empty);
    let started_at = SystemTime::now();
    let start = Instant::now();
    let output = tools.run(&call, cancel).instrument(span.clone()).await;
    let duration = start.elapsed();
    tools.seen(&call, &output);
    let bytes: usize = size(&output.content);
    span.record("failed", output.failed);
    span.record("bytes", bytes);
    let tool: String = tool.to_owned();
    let failed: &str = if output.failed { "true" } else { "false" };
    counter!("fi_tool_calls_total", "tool" => tool.clone(), "failed" => failed).increment(1);
    histogram!("fi_tool_seconds", "tool" => tool.clone()).record(duration);
    histogram!("fi_tool_output_bytes", "tool" => tool)
        .record(u32::try_from(bytes).unwrap_or(u32::MAX));
    send(events, Event::Ran(output.clone()));
    let run = (output.effect != Effect::Refused).then(|| ToolRun {
        call: call.id.clone(),
        tool: call.name,
        started_at,
        duration,
        failed: output.failed,
        output_bytes: u64::try_from(bytes).unwrap_or(u64::MAX),
        lines: if let Effect::Changed(lines) = output.effect {
            Some(lines)
        } else {
            None
        },
    });
    let result = ToolResult {
        call: call.id,
        content: output.content,
        failed: output.failed,
    };
    (result, run)
}

/// The bytes of what the model reads from a call.
fn size(content: &[Content]) -> usize {
    content
        .iter()
        .map(|content| match *content {
            Content::Text(ref text) => text.len(),
            Content::Media { ref data, .. } => data.len(),
        })
        .sum()
}

/// Nobody listening is not a reason to stop.
fn send(events: &Events, event: Event) {
    drop(events.send(event));
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, collections::VecDeque, convert::Infallible, future, iter, sync::Mutex};

    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use serde_json::value::RawValue;
    use tokio::sync::{mpsc, watch};
    use uuid::Uuid;

    use super::run;
    use crate::{
        Call, CallId, Cancel, Compaction, Content, Effect, Entry, Event, Events, Failure, Journal,
        Limits, Lines, LoopError, Outcome, Part, Preamble, Provider, ProviderId, Request, Stop,
        ToolOutput, ToolRun, ToolSpec, Tools, Try, Turn, Usage, UserSide,
    };

    /// Gives its turns in order, then never answers.
    struct Script(Mutex<VecDeque<Turn>>);

    impl Provider for Script {
        type Error = Infallible;
        fn id(&self) -> ProviderId {
            ProviderId::new("script")
        }
        fn model(&self) -> &'static str {
            "m"
        }
        async fn turn(&self, request: Request<'_>, _: &Events) -> Result<Turn, Infallible> {
            let mut running = request.tries.start(self.id(), false, self.model(), None);
            let next: Option<Turn> = self.0.lock().unwrap().pop_front();
            match next {
                Some(turn) => {
                    running.record.ended = Ok(turn.stop);
                    Ok(turn)
                }
                None => future::pending().await,
            }
        }
    }

    #[test]
    fn a_cache_holds_for_any_effort_and_nothing_is_fast_by_default() {
        let provider = Script(Mutex::default());
        assert!(!provider.cache_needs_same_effort());
        assert!(!provider.fast());
    }

    /// Echoes the name of the call. `cancel` cancels, as a user would while it runs, `change`
    /// changes a file, and `refuse` does not run. Keeps what it is told it ran.
    struct Echo(watch::Sender<bool>, [ToolSpec; 2], Mutex<Vec<String>>);

    /// Knows only the tools `a` and `server`, which is deferred, and runs any.
    fn echo(cancel: watch::Sender<bool>) -> Echo {
        let spec = ToolSpec {
            name: "a".to_owned(),
            description: String::new(),
            input: RawValue::from_string("{}".to_owned()).unwrap(),
            deferred: false,
        };
        let deferred = ToolSpec {
            name: "server".to_owned(),
            deferred: true,
            ..spec.clone()
        };
        Echo(cancel, [spec, deferred], Mutex::default())
    }

    impl Tools for Echo {
        fn specs(&self) -> &[ToolSpec] {
            &self.1
        }
        fn run(&self, call: &Call, _: &Cancel) -> impl Future<Output = ToolOutput> + Send {
            if call.name == "cancel" {
                self.0.send_replace(true);
            }
            let effect = match call.name.as_str() {
                "change" => Effect::Changed(Lines {
                    added: 2,
                    removed: 1,
                }),
                "refuse" => Effect::Refused,
                _ => Effect::Ran,
            };
            future::ready(ToolOutput {
                content: vec![Content::Text(call.name.clone())],
                failed: call.name == "fail",
                effect,
            })
        }
        fn seen(&self, call: &Call, output: &ToolOutput) {
            let seen = format!("{} {:?}", call.name, output.content);
            self.2.lock().unwrap().push(seen);
        }
    }

    /// The entries, and a line per record, with the entries stored before it.
    #[derive(Default)]
    struct Memory(Vec<Entry>, Vec<String>);

    impl Journal for Memory {
        type Error = Infallible;
        fn context(&self) -> Result<Vec<Entry>, Infallible> {
            Ok(self.0.clone())
        }
        fn append(&mut self, entry: &Entry) -> Result<(), Infallible> {
            self.0.push(entry.clone());
            Ok(())
        }
        fn tries(&mut self, tries: &[Try], replied: bool) -> Result<(), Infallible> {
            let ended: Vec<_> = tries.iter().map(|made| &made.ended).collect();
            let line = format!("{}: tries {replied} {ended:?}", self.0.len());
            self.1.push(line);
            Ok(())
        }
        fn calls(&mut self, calls: &[ToolRun]) -> Result<(), Infallible> {
            let ran = |run: &ToolRun| {
                assert_eq!(run.call.as_str(), run.tool);
                assert!(run.started_at.elapsed().unwrap() >= run.duration);
                let ToolRun {
                    ref tool,
                    failed,
                    output_bytes,
                    lines,
                    ..
                } = *run;
                let lines = lines.map(|lines| (lines.added, lines.removed));
                format!("{tool} {failed} {output_bytes} {lines:?}")
            };
            let ran: Vec<String> = calls.iter().map(ran).collect();
            let line = format!("{}: calls {ran:?}", self.0.len());
            self.1.push(line);
            Ok(())
        }
    }

    fn turn(stop: Stop, names: &[&str]) -> Turn {
        let call = |name: &&str| {
            Part::Call(Call {
                id: CallId::new(*name),
                name: (*name).to_owned(),
                input: RawValue::from_string("{}".to_owned()).unwrap(),
            })
        };
        Turn {
            parts: names.iter().map(call).collect(),
            native: RawValue::from_string("{}".to_owned()).unwrap(),
            stop,
            usage: Usage {
                input: 10,
                ..Usage::default()
            },
        }
    }

    async fn play(turns: Vec<Turn>, limits: &mut Limits, journal: &mut Memory) -> Outcome {
        let (cancel, cancelled) = watch::channel(false);
        let (events, _shown) = mpsc::unbounded_channel::<Event>();
        let provider = Script(Mutex::new(turns.into()));
        let preamble = Preamble {
            session: Uuid::nil(),
            system: "",
            tools: &[],
        };
        let user = UserSide {
            events: &events,
            cancel: &cancelled,
            waiting: || false,
        };
        run(&provider, &echo(cancel), journal, preamble, limits, &user)
            .await
            .unwrap()
    }

    /// One line per entry: `assistant`, or the texts of the results.
    fn story(journal: &Memory) -> Vec<String> {
        let line = |entry: &Entry| match *entry {
            Entry::Assistant { .. } => "assistant".to_owned(),
            Entry::Results(ref results) => format!(
                "{:?}",
                results.iter().map(|r| &r.content).collect::<Vec<_>>()
            )
            .replace("[Text(\"", "")
            .replace("\")]", ""),
            Entry::User(_) | Entry::Effort(_) | Entry::Compaction(_) | Entry::Report(_) => {
                "other".to_owned()
            }
        };
        journal.0.iter().map(line).collect()
    }

    const FREE: Limits = Limits {
        turns: 9,
        context: 1000,
    };

    #[tokio::test]
    async fn runs_calls_in_order_until_the_model_is_done() {
        let mut journal = Memory::default();
        let turns = vec![
            turn(Stop::Tools, &["a", "b"]),
            turn(Stop::Pause, &[]),
            turn(Stop::Done, &[]),
        ];
        assert_eq!(
            play(turns, &mut FREE.clone(), &mut journal).await,
            Outcome::Done
        );
        assert_eq!(
            story(&journal),
            ["assistant", "[a, b]", "assistant", "assistant"]
        );
    }

    #[tokio::test]
    async fn a_call_is_measured_under_a_known_name() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _guard = metrics::set_default_local_recorder(&recorder);
        let turns = vec![
            turn(Stop::Tools, &["a", "secret", "server"]),
            turn(Stop::Done, &[]),
        ];
        let outcome = play(turns, &mut FREE.clone(), &mut Memory::default()).await;
        assert_eq!(outcome, Outcome::Done);
        let sizes: Vec<(String, DebugValue)> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|metric| metric.0.key().name() == "fi_tool_output_bytes")
            .map(|(key, _, _, value)| {
                (
                    key.key().labels().map(metrics::Label::value).collect(),
                    value,
                )
            })
            .collect();
        let size =
            |tool: &str, bytes: f64| (tool.to_owned(), DebugValue::Histogram(vec![bytes.into()]));
        // The echo of a name is as long as the name.
        assert_eq!(
            sizes,
            [
                size("a", 1.0_f64),
                size("unknown", 6.0_f64),
                size("deferred", 6.0_f64)
            ]
        );
    }

    #[tokio::test]
    async fn a_context_at_its_limit_is_not_full() {
        let mut limits = Limits {
            turns: 2,
            context: 10,
        };
        let turns = vec![turn(Stop::Tools, &["a"]), turn(Stop::Done, &[])];
        let outcome = play(turns, &mut limits, &mut Memory::default()).await;
        assert_eq!(outcome, Outcome::Done);
    }

    #[tokio::test]
    async fn turns_are_not_given_back_after_a_compaction() {
        let mut journal = Memory::default();
        let mut limits = Limits {
            turns: 2,
            context: 5,
        };
        let first = play(vec![turn(Stop::Tools, &["a"])], &mut limits, &mut journal).await;
        journal
            .0
            .push(Entry::Compaction(Compaction::View(String::new())));
        let second = play(vec![turn(Stop::Tools, &["b"])], &mut limits, &mut journal).await;
        assert_eq!((first, second), (Outcome::ContextFull, Outcome::MaxTurns));
    }

    #[tokio::test]
    async fn the_tools_learn_of_each_call_that_ran() {
        let (cancel, cancelled) = watch::channel(false);
        let (events, _shown) = mpsc::unbounded_channel::<Event>();
        // The second call is cancelled before it runs.
        let turns = vec![turn(Stop::Tools, &["cancel", "b"])];
        let provider = Script(Mutex::new(turns.into()));
        let preamble = Preamble {
            session: Uuid::nil(),
            system: "",
            tools: &[],
        };
        let tools = echo(cancel);
        let user = UserSide {
            events: &events,
            cancel: &cancelled,
            waiting: || false,
        };
        run(
            &provider,
            &tools,
            &mut Memory::default(),
            preamble,
            &mut FREE.clone(),
            &user,
        )
        .await
        .unwrap();
        assert_eq!(*tools.2.lock().unwrap(), [r#"cancel [Text("cancel")]"#]);
    }

    #[tokio::test]
    async fn the_event_of_a_call_carries_what_the_model_reads() {
        let (cancel, cancelled) = watch::channel(false);
        let (events, mut shown) = mpsc::unbounded_channel::<Event>();
        let turns = vec![turn(Stop::Tools, &["a"]), turn(Stop::Done, &[])];
        let provider = Script(Mutex::new(turns.into()));
        let preamble = Preamble {
            session: Uuid::nil(),
            system: "",
            tools: &[],
        };
        let user = UserSide {
            events: &events,
            cancel: &cancelled,
            waiting: || false,
        };
        let mut journal = Memory::default();
        let mut limits = FREE;
        run(
            &provider,
            &echo(cancel),
            &mut journal,
            preamble,
            &mut limits,
            &user,
        )
        .await
        .unwrap();
        let ran: Vec<ToolOutput> = iter::from_fn(|| shown.try_recv().ok())
            .filter_map(|event| {
                if let Event::Ran(output) = event {
                    Some(output)
                } else {
                    None
                }
            })
            .collect();
        let read = ToolOutput {
            content: vec![Content::Text("a".to_owned())],
            failed: false,
            effect: Effect::Ran,
        };
        assert_eq!(ran, [read]);
    }

    #[tokio::test]
    async fn a_cancel_answers_every_call() {
        let mut journal = Memory::default();
        let turns = vec![turn(Stop::Tools, &["cancel", "b"])];
        assert_eq!(
            play(turns, &mut FREE.clone(), &mut journal).await,
            Outcome::Cancelled
        );
        assert_eq!(
            story(&journal),
            ["assistant", "[cancel, cancelled by user]"]
        );
    }

    #[tokio::test]
    async fn a_cancel_during_a_response_stores_nothing() {
        let (cancel, cancelled) = watch::channel(true);
        let (events, _shown) = mpsc::unbounded_channel::<Event>();
        let (provider, mut journal) = (Script(Mutex::default()), Memory::default());
        let preamble = Preamble {
            session: Uuid::nil(),
            system: "",
            tools: &[],
        };
        let tools = echo(cancel);
        let user = UserSide {
            events: &events,
            cancel: &cancelled,
            waiting: || false,
        };
        let outcome = run(
            &provider,
            &tools,
            &mut journal,
            preamble,
            &mut FREE.clone(),
            &user,
        )
        .await;
        assert_eq!((outcome.unwrap(), journal.0.len()), (Outcome::Cancelled, 0));
    }

    #[tokio::test]
    async fn tries_follow_their_reply_and_calls_their_results() {
        let mut journal = Memory::default();
        let turns = vec![
            turn(Stop::Tools, &["a", "change", "refuse", "fail"]),
            turn(Stop::Done, &[]),
        ];
        play(turns, &mut FREE.clone(), &mut journal).await;
        assert_eq!(
            journal.1,
            [
                "1: tries true [Ok(Tools)]",
                r#"2: calls ["a false 1 None", "change false 6 Some((2, 1))", "fail true 4 None"]"#,
                "3: tries true [Ok(Done)]",
            ]
        );
    }

    #[tokio::test]
    async fn a_call_that_did_not_run_is_not_recorded() {
        for stop in [Stop::Length, Stop::Tools] {
            let mut journal = Memory::default();
            let names: &[&str] = if stop == Stop::Tools {
                &["cancel", "b"]
            } else {
                &["a"]
            };
            play(vec![turn(stop, names)], &mut FREE.clone(), &mut journal).await;
            let ran = if stop == Stop::Tools {
                r#"2: calls ["cancel false 6 None"]"#
            } else {
                "2: calls []"
            };
            assert_eq!(journal.1.last().unwrap(), ran);
        }
    }

    /// Fails each request, or cancels while it waits for it, as a user would.
    struct Silent(Option<watch::Sender<bool>>);

    #[derive(Debug, thiserror::Error)]
    #[error("refused")]
    struct Refused;

    impl Provider for Silent {
        type Error = Refused;
        fn id(&self) -> ProviderId {
            ProviderId::new("silent")
        }
        fn model(&self) -> &'static str {
            "m"
        }
        async fn turn(&self, request: Request<'_>, _: &Events) -> Result<Turn, Refused> {
            let mut running = request.tries.start(self.id(), false, self.model(), None);
            if let Some(ref cancel) = self.0 {
                cancel.send_replace(true);
                future::pending::<()>().await;
            }
            running.record.ended = Err(Failure::Connection);
            Err(Refused)
        }
    }

    #[tokio::test]
    async fn the_tries_of_a_turn_without_a_reply_are_recorded() {
        for cancels in [false, true] {
            let (cancel, cancelled) = watch::channel(false);
            let (events, _shown) = mpsc::unbounded_channel::<Event>();
            let provider = Silent(cancels.then(|| cancel.clone()));
            let mut journal = Memory::default();
            let preamble = Preamble {
                session: Uuid::nil(),
                system: "",
                tools: &[],
            };
            let user = UserSide {
                events: &events,
                cancel: &cancelled,
                waiting: || false,
            };
            let outcome = run(
                &provider,
                &echo(cancel),
                &mut journal,
                preamble,
                &mut FREE.clone(),
                &user,
            )
            .await;
            let (ended, record) = if cancels {
                (matches!(outcome, Ok(Outcome::Cancelled)), "Err(Cancelled)")
            } else {
                let failed = matches!(outcome, Err(LoopError::Provider(Refused)));
                (failed, "Err(Connection)")
            };
            assert!(ended);
            assert_eq!(journal.1, [format!("0: tries false [{record}]")]);
        }
    }

    #[tokio::test]
    async fn a_waiting_message_ends_the_loop_after_the_results_of_calls() {
        // How the loop ends with a message that waits, and how often it asked for one.
        async fn ask(turns: Vec<Turn>, limits: Limits) -> (Outcome, u32) {
            let (cancel, cancelled) = watch::channel(false);
            let (events, _shown) = mpsc::unbounded_channel::<Event>();
            let asked = Cell::new(0);
            let user = UserSide {
                events: &events,
                cancel: &cancelled,
                waiting: || {
                    asked.set(asked.get() + 1);
                    true
                },
            };
            let provider = Script(Mutex::new(turns.into()));
            let preamble = Preamble {
                session: Uuid::nil(),
                system: "",
                tools: &[],
            };
            let mut journal = Memory::default();
            let mut limits = limits;
            let tools = echo(cancel);
            let outcome = run(
                &provider,
                &tools,
                &mut journal,
                preamble,
                &mut limits,
                &user,
            )
            .await
            .unwrap();
            (outcome, asked.get())
        }
        // Neither the last turn nor a full context comes before it.
        let spent = Limits {
            turns: 1,
            context: 5,
        };
        let pause = || turn(Stop::Pause, &[]);
        let calls = vec![pause(), turn(Stop::Tools, &["a"])];
        assert_eq!(ask(calls, FREE).await, (Outcome::Waiting, 1));
        let calls = vec![turn(Stop::Tools, &["a"])];
        assert_eq!(ask(calls, spent).await, (Outcome::Waiting, 1));
        // A cancel does.
        let cancelled = vec![turn(Stop::Tools, &["cancel"])];
        assert_eq!(ask(cancelled, FREE).await, (Outcome::Cancelled, 0));
        for (stop, outcome) in [
            (Stop::Done, Outcome::Done),
            (Stop::Length, Outcome::Length),
            (Stop::Refusal, Outcome::Refusal),
        ] {
            assert_eq!(ask(vec![turn(stop, &[])], FREE).await, (outcome, 0));
        }
    }

    #[tokio::test]
    async fn a_response_cut_off_does_not_run_its_calls() {
        let mut journal = Memory::default();
        assert_eq!(
            play(
                vec![turn(Stop::Length, &["a"])],
                &mut FREE.clone(),
                &mut journal
            )
            .await,
            Outcome::Length
        );
        assert_eq!(
            story(&journal),
            ["assistant", "[not run: the response was cut off]"]
        );
    }
}
