//! The loop.

use tokio::sync::watch;

use crate::{
    contract::{
        Cancel, Event, Events, Journal, Limits, LoopError, Outcome, Preamble, Provider, Request,
        Stop, Tools,
    },
    entry::{Call, Content, Entry, Origin, Part, ToolResult},
};

/// Runs turns until the model is done or something stops it.
///
/// # Errors
///
/// When the provider or the journal fails. What was stored before stays valid.
pub async fn run<P: Provider, T: Tools, J: Journal>(
    provider: &P,
    tools: &T,
    journal: &mut J,
    preamble: Preamble<'_>,
    limits: &mut Limits,
    events: &Events,
    cancel: &Cancel,
) -> Result<Outcome, LoopError<P::Error, J::Error>> {
    let mut stop_signal: watch::Receiver<bool> = cancel.clone();
    loop {
        if limits.turns == 0 {
            return Ok(Outcome::MaxTurns);
        }
        limits.turns = limits.turns.saturating_sub(1);
        let entries = journal.context().map_err(LoopError::Journal)?;
        let request = Request {
            preamble,
            entries: &entries,
        };
        let turn = tokio::select! {
            biased;
            _ = stop_signal.wait_for(|stop| *stop) => return Ok(Outcome::Cancelled),
            turn = provider.turn(request, events) => turn.map_err(LoopError::Provider)?,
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
        send(events, Event::Usage(turn.usage));
        if !calls.is_empty() {
            let mut results: Vec<ToolResult> = Vec::with_capacity(calls.len());
            for call in calls {
                results.push(answer(tools, call, turn.stop, events, cancel).await);
            }
            journal
                .append(&Entry::Results(results))
                .map_err(LoopError::Journal)?;
        }
        if *cancel.borrow() {
            return Ok(Outcome::Cancelled);
        }
        match turn.stop {
            Stop::Done => return Ok(Outcome::Done),
            Stop::Length => return Ok(Outcome::Length),
            Stop::Refusal => return Ok(Outcome::Refusal),
            Stop::Tools if limits.turns > 0 && turn.usage.context() > limits.context => {
                return Ok(Outcome::ContextFull);
            }
            Stop::Tools | Stop::Pause => {}
        }
    }
}

/// Runs a call, or says why it did not run. Every stored call needs an answer.
async fn answer<T: Tools>(
    tools: &T,
    call: Call,
    stop: Stop,
    events: &Events,
    cancel: &Cancel,
) -> ToolResult {
    let refused = |text: &str| ToolResult {
        call: call.id.clone(),
        content: vec![Content::Text(text.to_owned())],
        failed: true,
    };
    if stop != Stop::Tools {
        return refused("not run: the response was cut off");
    }
    if *cancel.borrow() {
        return refused("cancelled by user");
    }
    send(events, Event::Call(call.clone()));
    let output = tools.run(&call, cancel).await;
    send(
        events,
        Event::Ran {
            failed: output.failed,
        },
    );
    ToolResult {
        call: call.id,
        content: output.content,
        failed: output.failed,
    }
}

/// Nobody listening is not a reason to stop.
fn send(events: &Events, event: Event) {
    drop(events.send(event));
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, convert::Infallible, future, sync::Mutex};

    use serde_json::value::RawValue;
    use tokio::sync::{mpsc, watch};
    use uuid::Uuid;

    use super::run;
    use crate::{
        Call, CallId, Cancel, Compaction, Content, Entry, Event, Events, Journal, Limits, Outcome,
        Part, Preamble, Provider, ProviderId, Request, Stop, ToolOutput, ToolSpec, Tools, Turn,
        Usage,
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
        async fn turn(&self, _: Request<'_>, _: &Events) -> Result<Turn, Infallible> {
            let next: Option<Turn> = self.0.lock().unwrap().pop_front();
            match next {
                Some(turn) => Ok(turn),
                None => future::pending().await,
            }
        }
    }

    /// Echoes the name of the call. `cancel` cancels, as a user would while it runs.
    struct Echo(watch::Sender<bool>);

    impl Tools for Echo {
        fn specs(&self) -> &[ToolSpec] {
            &[]
        }
        fn run(&self, call: &Call, _: &Cancel) -> impl Future<Output = ToolOutput> + Send {
            if call.name == "cancel" {
                self.0.send_replace(true);
            }
            future::ready(ToolOutput {
                content: vec![Content::Text(call.name.clone())],
                failed: false,
            })
        }
    }

    #[derive(Default)]
    struct Memory(Vec<Entry>);

    impl Journal for Memory {
        type Error = Infallible;
        fn context(&self) -> Result<Vec<Entry>, Infallible> {
            Ok(self.0.clone())
        }
        fn append(&mut self, entry: &Entry) -> Result<(), Infallible> {
            self.0.push(entry.clone());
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
        run(
            &provider,
            &Echo(cancel),
            journal,
            preamble,
            limits,
            &events,
            &cancelled,
        )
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
            Entry::User(_) | Entry::Effort(_) | Entry::Compaction(_) => "other".to_owned(),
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
        let tools = Echo(cancel);
        let outcome = run(
            &provider,
            &tools,
            &mut journal,
            preamble,
            &mut FREE.clone(),
            &events,
            &cancelled,
        )
        .await;
        assert_eq!((outcome.unwrap(), journal.0.len()), (Outcome::Cancelled, 0));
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
