//! A session: how it starts, and how a prompt is answered.

mod extended;
mod input;
mod output;
#[cfg(test)]
mod properties;
mod system;
mod toolbox;

use std::path::{Path, PathBuf};

use fi_core::{
    Cancel, Content, Effort, Entry, Events, Journal, Limits, LoopError, Outcome, Preamble,
    Provider, ToolSpec, Tools,
};
use fi_extension::Extensions;
use fi_store::{Format, Session, Store, StoreError};
use tracing::{Instrument as _, field, info_span};

pub use extended::Extended;
pub use fi_nu::NuError;
pub use system::{SystemError, Untrusted};
pub use toolbox::{Toolbox, specs};

/// Why a session could not be created.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The system prompt could not be built.
    #[error(transparent)]
    System(#[from] SystemError),
    /// The session could not be stored.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What a new session is made of.
#[derive(Debug, Clone, Copy)]
pub struct NewSession<'a> {
    /// How it is stored.
    pub format: Format,
    /// Its working directory, absolute.
    pub cwd: &'a Path,
    /// The directory of the user's own files, absolute.
    pub user: &'a Path,
    /// The directories whose projects may replace the system prompt, absolute.
    pub trust: &'a [PathBuf],
    /// Its tools.
    pub specs: &'a [ToolSpec],
    /// Its effort, stored as the first entry.
    pub effort: Effort,
}

/// Creates a session and stores its system prompt, which goes through `extensions`. Also returns
/// the `SYSTEM.md` left out of the prompt.
///
/// # Errors
///
/// When a file of the prompt cannot be read, or the session cannot be stored.
pub async fn start(
    store: Store,
    new: NewSession<'_>,
    extensions: &Extensions,
) -> Result<(Session, Option<Untrusted>), StartError> {
    // Before the session, so that a file that cannot be read leaves none.
    let (system, untrusted) = system::prompt(new.cwd, new.user, new.trust)?;
    let system = extensions.system(system).await;
    let mut session = store.create(new.format, new.cwd, &system, new.specs)?;
    session.append(&Entry::Effort(new.effort))?;
    Ok((session, untrusted))
}

/// Appends the user's message and runs the loop.
///
/// # Errors
///
/// When the provider or the store fails. What was stored before stays valid.
pub async fn prompt<P: Provider, T: Tools + Sync>(
    provider: &P,
    tools: &Extended<'_, T>,
    session: &mut Session,
    text: String,
    limits: &mut Limits,
    events: &Events,
    cancel: &Cancel,
) -> Result<Outcome, LoopError<P::Error, StoreError>> {
    let span = info_span!("prompt", session = session.id(), outcome = field::Empty);
    let answer = async {
        let text = tokio::select! {
            biased;
            // The loop stops at once.
            () = toolbox::cancelled(cancel) => text.clone(),
            changed = tools.extensions.input(text.clone()) => changed,
        };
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
    tools.extensions.end(ended.as_ref().ok().copied()).await;
    ended
}

#[cfg(test)]
mod tests {
    use std::{convert::Infallible, fs, future, process};

    use fi_core::{
        Call, Cancel, Content, Effort, Entry, Events, Journal, Limits, Outcome, Part, Provider,
        ProviderId, Request, Stop, ToolOutput, ToolSpec, Tools, Turn, Usage,
    };
    use fi_extension::{Extension, Extensions, hook};
    use fi_store::{Format, Store};
    use serde_json::value::RawValue;
    use tokio::sync::{mpsc, watch};

    use super::{Extended, NewSession, prompt, start};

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
        let user = dir.join("user");
        let new = NewSession {
            format: Format::Sqlite,
            cwd: &dir,
            user: &user,
            trust: &[],
            specs: &[],
            effort: Effort::High,
        };
        let (ends, mut ended) = mpsc::unbounded_channel();
        let extensions = Extensions(vec![Extension {
            system: hook(|system: String| async { system + " (extended)" }),
            input: hook(|text: String| async { text + " there" }),
            end: hook(move |outcome| {
                ends.send(outcome).unwrap();
                future::ready(())
            }),
            ..Extension::default()
        }]);
        let (mut session, _) = start(store, new, &extensions).await.unwrap();
        let (events, _shown) = mpsc::unbounded_channel();
        let (_cancel, cancelled) = watch::channel(false);
        let mut limits = Limits {
            turns: 9,
            context: u64::MAX,
        };
        let outcome = prompt(
            &Hello,
            &Extended {
                tools: &NoTools,
                extensions: &extensions,
            },
            &mut session,
            "hi".to_owned(),
            &mut limits,
            &events,
            &cancelled,
        )
        .await
        .unwrap();
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(ended.recv().await, Some(Some(Outcome::Done)));
        let entries = session.context().unwrap();
        let [
            Entry::Effort(Effort::High),
            Entry::User(ref sent),
            Entry::Assistant { .. },
        ] = entries[..]
        else {
            panic!("unexpected entries: {entries:?}");
        };
        assert_eq!(*sent, [Content::Text("hi there".to_owned())]);
        let directory = format!("Working directory: {} (extended)", dir.display());
        assert!(session.preamble().system.ends_with(&directory));
        fs::remove_dir_all(&dir).unwrap();
    }
}
