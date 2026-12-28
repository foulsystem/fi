//! A session: how it starts, and how a prompt is answered.

mod output;
#[cfg(test)]
mod properties;
mod rtk;
mod toolbox;

use std::path::Path;

use fi_core::{
    Cancel, Content, Effort, Entry, Events, Journal, Limits, LoopError, Outcome, Preamble,
    Provider, ToolSpec, Tools,
};
use fi_store::{Format, Session, Store, StoreError};
use tracing::{Instrument as _, field, info_span};

pub use fi_nu::NuError;
pub use toolbox::{Toolbox, specs};

/// The system prompt, without what differs between sessions.
const PROMPT: &str = include_str!("prompt.md");

/// Creates a session, stored in `format`: its system prompt, its tools, its effort as the first
/// entry.
///
/// # Errors
///
/// When the session cannot be stored.
pub fn start(
    store: Store,
    format: Format,
    cwd: &Path,
    specs: &[ToolSpec],
    effort: Effort,
) -> Result<Session, StoreError> {
    // Nothing that changes, such as a date: it would cost the cache.
    let system = format!("{PROMPT}\nWorking directory: {}", cwd.display());
    let mut session = store.create(format, cwd, &system, specs)?;
    session.append(&Entry::Effort(effort))?;
    Ok(session)
}

/// Appends the user's message and runs the loop.
///
/// # Errors
///
/// When the provider or the store fails. What was stored before stays valid.
pub async fn prompt<P: Provider, T: Tools>(
    provider: &P,
    tools: &T,
    session: &mut Session,
    text: String,
    limits: &mut Limits,
    events: &Events,
    cancel: &Cancel,
) -> Result<Outcome, LoopError<P::Error, StoreError>> {
    let span = info_span!("prompt", session = session.id(), outcome = field::Empty);
    let answer = async {
        session
            .append(&Entry::User(vec![Content::Text(text)]))
            .map_err(LoopError::Journal)?;
        // The loop writes to the session while it reads the preamble.
        let system: String = session.preamble().system.to_owned();
        let specs: Vec<ToolSpec> = session.preamble().tools.to_vec();
        let preamble = Preamble {
            session: session.preamble().session,
            system: &system,
            tools: &specs,
        };
        fi_core::run(provider, tools, session, preamble, limits, events, cancel).await
    };
    let ended = answer.instrument(span.clone()).await;
    match ended {
        Ok(ref outcome) => span.record("outcome", field::debug(outcome)),
        // Never the text of an error: the API may quote the request in it.
        Err(_) => span.record("outcome", "Failed"),
    };
    ended
}

#[cfg(test)]
mod tests {
    use std::{convert::Infallible, fs, future, process};

    use fi_core::{
        Call, Cancel, Effort, Entry, Events, Journal, Limits, Outcome, Part, Provider, ProviderId,
        Request, Stop, ToolOutput, ToolSpec, Tools, Turn, Usage,
    };
    use fi_store::{Format, Store};
    use serde_json::value::RawValue;
    use tokio::sync::{mpsc, watch};

    use super::{prompt, start};

    /// Answers once, without a call.
    struct Hello;

    impl Provider for Hello {
        type Error = Infallible;

        fn id(&self) -> ProviderId {
            ProviderId::new("hello")
        }

        fn model(&self) -> &'static str {
            "m"
        }

        fn turn(
            &self,
            _: Request<'_>,
            _: &Events,
        ) -> impl Future<Output = Result<Turn, Infallible>> + Send {
            future::ready(Ok(Turn {
                parts: vec![Part::Text("hello".to_owned())],
                native: RawValue::from_string("{}".to_owned()).unwrap(),
                stop: Stop::Done,
                usage: Usage::default(),
            }))
        }
    }

    struct NoTools;

    impl Tools for NoTools {
        fn specs(&self) -> &[ToolSpec] {
            &[]
        }

        fn run(&self, _: &Call, _: &Cancel) -> impl Future<Output = ToolOutput> + Send {
            future::pending()
        }
    }

    #[tokio::test]
    async fn a_prompt_stores_the_effort_the_message_and_the_answer() {
        let dir = std::env::temp_dir().join(format!("fi-runtime-{}", process::id()));
        let store = Store::open(&dir).unwrap();
        let mut session = start(store, Format::Sqlite, &dir, &[], Effort::High).unwrap();
        let (events, _shown) = mpsc::unbounded_channel();
        let (_cancel, cancelled) = watch::channel(false);
        let mut limits = Limits {
            turns: 9,
            context: u64::MAX,
        };
        let outcome = prompt(
            &Hello,
            &NoTools,
            &mut session,
            "hi".to_owned(),
            &mut limits,
            &events,
            &cancelled,
        )
        .await
        .unwrap();
        assert_eq!(outcome, Outcome::Done);
        assert!(matches!(
            session.context().unwrap()[..],
            [
                Entry::Effort(Effort::High),
                Entry::User(_),
                Entry::Assistant { .. }
            ]
        ));
        let directory = format!("Working directory: {}", dir.display());
        assert!(session.preamble().system.ends_with(&directory));
        fs::remove_dir_all(&dir).unwrap();
    }
}
