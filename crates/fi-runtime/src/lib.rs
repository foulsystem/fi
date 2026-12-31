// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A session: how it starts or is resumed, and how a prompt is answered.

mod compact;
mod extended;
mod git;
mod input;
mod inspect;
mod messages;
mod output;
#[cfg(test)]
mod properties;
#[cfg(test)]
mod scratch;
mod side;
mod skills;
mod system;
mod toolbox;
mod trust;

use std::path::{Path, PathBuf};

use fi_core::{
    Content, Effort, Entry, Journal, LoopError, Outcome, Part, Preamble, Provider, ToolResult,
    ToolSpec, UserSide,
};
use fi_extension::Extensions;
use fi_store::{Record, Session, Store, StoreError};
use tracing::{Instrument as _, field, info_span};

pub use compact::{
    Answered, Limits, Sent, compact, context_tokens, last_answered, last_sent, requested,
};
pub use extended::Extended;
pub use fi_nu::{Cell, NuError, Table, TableError};
pub use git::{Changed, Hunk, Kind, Line, Review, ReviewError, Sign, Workspace, remote_of};
pub use inspect::{Filled, Found, Share, context, filled, tables};
pub use messages::{Message, Queue, User, UserCommand, When};
pub use side::side_question;
pub use skills::SkillError;
pub use system::{LeftOut, Loaded, SystemError};
pub use toolbox::{ToolList, Toolbox, tools};
pub use trust::{Trust, TrustError, Undecided, undecided};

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
    /// Its working directory, and the variables with which git is asked about it.
    pub workspace: &'a Workspace,
    /// The directory of the user's own files, absolute.
    pub user: &'a Path,
    /// The user's places of skills, absolute, the one that wins first.
    pub skills: &'a [PathBuf],
    /// What says which files of the project go into the system prompt.
    pub trust: &'a Trust,
    /// Its tools.
    pub specs: &'a [ToolSpec],
    /// Its effort, stored as the first entry.
    pub effort: Effort,
    /// The number of the entry with the call that starts it, when it is a child.
    pub call: Option<i64>,
}

/// Creates a session and stores its system prompt, which goes through `extensions`, in the project
/// that git says its directory is of. A project with no language tag yet gets those of most of its
/// files. Also returns what the prompt was made of.
///
/// # Errors
///
/// When a file of the prompt cannot be read, or the session cannot be stored.
pub async fn start(
    store: Store,
    new: NewSession<'_>,
    extensions: &Extensions,
) -> Result<(Session, Loaded), StartError> {
    // Before the session, so that a file that cannot be read leaves none.
    let cwd = new.workspace.directory();
    let (system, loaded) = system_prompt(cwd, new.user, new.skills, new.trust, extensions).await?;
    let places = new.workspace.places().await;
    let mut session = match new.call {
        Some(call) => store.create_child(call, cwd, &system, new.specs, &places)?,
        None => store.create(cwd, &system, new.specs, &places)?,
    };
    session.append(&Entry::Effort(new.effort))?;
    tag_languages(&mut session, new.workspace).await?;
    Ok((session, loaded))
}

/// The system prompt of a session in `cwd`, which goes through `extensions`, and what it was
/// made of. `user`, `skills` and `trust` are those of [`NewSession`].
///
/// # Errors
///
/// When a file of the prompt cannot be read.
pub async fn system_prompt(
    cwd: &Path,
    user: &Path,
    skills: &[PathBuf],
    trust: &Trust,
    extensions: &Extensions,
) -> Result<(String, Loaded), SystemError> {
    let (system, loaded) = system::prompt(cwd, user, skills, trust)?;
    Ok((extensions.system(system).await, loaded))
}

/// Makes a session of another agent one of fi, with its system prompt and tools, as those of a
/// new session in `workspace`.
///
/// # Errors
///
/// When it cannot be stored.
pub async fn adopt(
    session: &mut Session,
    system: &str,
    specs: &[ToolSpec],
    workspace: &Workspace,
) -> Result<(), StoreError> {
    session.adopt(system, specs)?;
    tag_languages(session, workspace).await
}

/// Gives the project of `session` the languages of most of the files of `workspace`, when it has
/// none.
async fn tag_languages(session: &mut Session, workspace: &Workspace) -> Result<(), StoreError> {
    if !session.has_language()? {
        session.add_languages(&workspace.languages().await)?;
    }
    Ok(())
}

/// Why a session could not be resumed.
#[derive(Debug, thiserror::Error)]
pub enum ResumeError {
    /// There is no prompt, and no entry waits for the model.
    #[error("nothing to resume: give a prompt")]
    Nothing,
    /// The session could not be read or written.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Makes a resumed session ready for [`prompt`], from its entry `from` if one is given. `effort`
/// is that of the new prompt, and none without a prompt.
///
/// # Errors
///
/// When there is no prompt and nothing to resume, or the session has no entry `from`: nothing
/// changed then. When the session cannot be read or written.
pub fn resume(
    session: &mut Session,
    from: Option<i64>,
    effort: Option<Effort>,
) -> Result<(), ResumeError> {
    // Read before the branch, so that a refusal leaves the head where it is.
    let path: Vec<Record> = session.history(from)?;
    let mut back = path.iter().rev().map(|record| &record.entry);
    // An effort is stored before its prompt, and fi may have ended between the two.
    let mut last: Option<&Entry> =
        back.find(|entry| from.is_some() || !matches!(**entry, Entry::Effort(_)));
    // fi may have ended between a compaction and the response to it: what came before decides.
    if matches!(last, Some(&Entry::Compaction(_))) {
        last = back.find(|entry| !matches!(**entry, Entry::Effort(_) | Entry::Compaction(_)));
    }
    let unanswered: Vec<ToolResult> = if let Some(last) = last
        && let Entry::Assistant { ref parts, .. } = *last
    {
        parts.iter().filter_map(interrupted).collect()
    } else {
        Vec::new()
    };
    let waits = !unanswered.is_empty()
        || matches!(
            last,
            Some(Entry::User(_) | Entry::Results(_) | Entry::Report(_))
        );
    if effort.is_none() && !waits {
        return Err(ResumeError::Nothing);
    }
    if from.is_some() {
        session.branch(from)?;
    }
    if !unanswered.is_empty() {
        session.append(&Entry::Results(unanswered))?;
    }
    if let Some(effort) = effort {
        let context: Vec<Entry> = session.context()?;
        let current: Option<Effort> = context.iter().rev().find_map(|entry| {
            if let Entry::Effort(current) = *entry {
                Some(current)
            } else {
                None
            }
        });
        if current != Some(effort) {
            session.append(&Entry::Effort(effort))?;
        }
    }
    Ok(())
}

/// The result of a call whose process ended before storing one.
fn interrupted(part: &Part) -> Option<ToolResult> {
    match *part {
        Part::Call(ref call) => Some(ToolResult {
            call: call.id.clone(),
            content: vec![Content::Text("interrupted, outcome unknown".to_owned())],
            failed: true,
        }),
        Part::Text(_) => None,
    }
}

/// Appends the user's message, if there is one, with the notes of the files that changed since the
/// model saw them, and runs the loop. The messages of `user.queue` are sent while it runs, at the
/// [`When`] of each: one entry each, and the turns of `limits` start again. While a child works, it
/// waits for its report once the model is done, unless the queue is [`Queue::returning`]. The model
/// goes on with a report in the turns that are left. Without a message, these are what the last
/// prompt of `user.queue` left. The session is compacted before a message or a report if its context
/// passed a limit of `limits`, and each time the loop finds it full.
///
/// # Errors
///
/// When the provider or the store fails. What was stored before stays valid.
pub async fn prompt<P: Provider>(
    provider: &P,
    tools: &Extended<'_, Toolbox>,
    session: &mut Session,
    message: Option<Message>,
    limits: Limits,
    user: User<'_>,
) -> Result<Outcome, LoopError<P::Error, StoreError>> {
    let span = info_span!("prompt", session = session.id(), outcome = field::Empty);
    let answer = async {
        // Before the message and what is stored ahead of it.
        tools.tools.look().await;
        // The base of a review: the files as they are when a message starts the work of fi.
        if message.is_some() {
            tools.tools.keep().await;
        }
        // Before the message, which is then no part of the view.
        compact::when_passed(session, tools.tools, provider, limits, user.events)
            .map_err(LoopError::Journal)?;
        // Before the message, which the model answers last.
        messages::tell(session, tools.tools, user).map_err(LoopError::Journal)?;
        let turns = match message {
            Some(_) => limits.turns,
            None => user.queue.turns(limits.turns),
        };
        if let Some(mut message) = message {
            message.text = messages::input(tools.extensions, &message.text, user.cancel).await;
            messages::store(session, tools.tools, user.events, message, true)
                .map_err(LoopError::Journal)?;
        }
        // The loop writes to the session while it reads the preamble.
        let system: String = session.preamble().system.to_owned();
        let specs: Vec<ToolSpec> = session.preamble().tools.to_vec();
        let preamble = Preamble {
            session: session.preamble().session,
            system: &system,
            tools: &specs,
        };
        let mut left = fi_core::Limits {
            turns,
            context: limits.limit,
        };
        let side = UserSide {
            events: user.events,
            cancel: user.cancel,
            waiting: || user.queue.interrupts(),
        };
        let send = async |session: &mut Session, when: When, turns: &mut u32| {
            messages::send(session, tools, provider, limits, user, when, turns)
                .await
                .map_err(LoopError::Journal)
        };
        loop {
            let outcome =
                fi_core::run(provider, tools, session, preamble, &mut left, &side).await?;
            match outcome {
                Outcome::ContextFull => {
                    compact::now(session, tools.tools, limits.limit, user.events)
                        .map_err(LoopError::Journal)?;
                }
                Outcome::Waiting => {
                    send(session, When::Now, &mut left.turns).await?;
                }
                Outcome::Done => {
                    while !send(session, When::Now, &mut left.turns).await?
                        && !send(session, When::End, &mut left.turns).await?
                    {
                        if let Some(ended) = user.queue.wait(user.cancel).await {
                            user.queue.keep_turns(left.turns);
                            return Ok(ended);
                        }
                    }
                }
                Outcome::Length | Outcome::Refusal | Outcome::Cancelled | Outcome::MaxTurns => {
                    return Ok(outcome);
                }
            }
        }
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
    use std::{
        convert::Infallible,
        fs, future,
        path::{Path, PathBuf},
        process,
        sync::Arc,
        time::Duration,
    };

    use fi_core::{
        Call, CallId, Compaction, Content, Effort, Entry, Events, Journal, Origin, Outcome, Part,
        Provider, ProviderId, Request, Stop, ToolResult, Turn, Usage,
    };
    use fi_extension::{Extension, Extensions, hook};
    use fi_store::{Places, Session, Store, StoreError};
    use serde_json::value::RawValue;
    use tokio::sync::{mpsc, watch};

    use super::{
        Extended, Limits, NewSession, Queue, ResumeError, Toolbox, Trust, User, Workspace, adopt,
        git::tests::Repositories, prompt, resume, start,
    };

    /// Nine turns, and nothing compacted.
    const LIMITS: Limits = Limits {
        turns: 9,
        limit: u64::MAX,
        idle_limit: u64::MAX,
        cache_lifetime: Duration::ZERO,
    };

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

    /// The tools of `session`. No test here makes a call.
    fn toolbox(session: &Session, dir: &Path) -> Toolbox {
        Toolbox::new(
            session,
            Path::new("fi"),
            Workspace::new(dir, []),
            Arc::default(),
            false,
            true,
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_prompt_stores_the_effort_the_message_and_the_answer() {
        let dir = std::env::temp_dir().join(format!("fi-runtime-{}", process::id()));
        let store = Store::open(&dir).unwrap();
        let user = dir.join("user");
        let new = NewSession {
            workspace: &Workspace::new(&dir, []),
            user: &user,
            skills: &[],
            trust: &Trust::default(),
            specs: &[],
            effort: Effort::High,
            call: None,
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
        let outcome = prompt(
            &Hello,
            &Extended {
                tools: &toolbox(&session, &dir),
                extensions: &extensions,
            },
            &mut session,
            Some("hi".to_owned().into()),
            LIMITS,
            User {
                events: &events,
                cancel: &cancelled,
                queue: &Queue::default(),
            },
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

    /// A session without entries, the only one of its directory, so that they get 1, 2 and so on.
    fn empty(name: &str) -> (Session, PathBuf) {
        let dir = std::env::temp_dir().join(format!("fi-runtime-{}-{name}", process::id()));
        drop(fs::remove_dir_all(&dir));
        let store = Store::open(&dir).unwrap();
        let (cwd, places) = (Path::new("/tmp"), Places::default());
        let session = store.create(cwd, "system", &[], &places).unwrap();
        (session, dir)
    }

    fn user() -> Entry {
        Entry::User(vec![Content::Text("go".to_owned())])
    }

    #[tokio::test]
    async fn an_adopted_session_gets_the_prompt_and_the_languages_of_a_new_one() {
        let (mut session, dir) = empty("adopted");
        let repositories = Repositories::new("adopted");
        repositories.repository("app", &["main.rs"]);

        adopt(&mut session, "adopted", &[], &repositories.workspace("app"))
            .await
            .unwrap();

        assert_eq!(session.preamble().system, "adopted");
        assert!(session.has_language().unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A response with one call for each of `calls`, after some text.
    fn assistant(calls: &[&str]) -> Entry {
        let raw = || RawValue::from_string("{}".to_owned()).unwrap();
        let mut parts = vec![Part::Text("t".to_owned())];
        parts.extend(calls.iter().map(|id| {
            Part::Call(Call {
                id: CallId::new(*id),
                name: "nu".to_owned(),
                input: raw(),
            })
        }));
        Entry::Assistant {
            origin: Origin {
                provider: ProviderId::new("hello"),
                model: "m".to_owned(),
            },
            parts,
            native: raw(),
            usage: Usage::default(),
        }
    }

    fn interrupted(calls: &[&str]) -> Entry {
        let result = |id: &&str| ToolResult {
            call: CallId::new(*id),
            content: vec![Content::Text("interrupted, outcome unknown".to_owned())],
            failed: true,
        };
        Entry::Results(calls.iter().map(result).collect())
    }

    fn json(entries: &[Entry]) -> String {
        serde_json::to_string(entries).unwrap()
    }

    fn context(session: &Session) -> String {
        json(&session.context().unwrap())
    }

    fn append(session: &mut Session, entries: &[Entry]) {
        for entry in entries {
            session.append(entry).unwrap();
        }
    }

    #[test]
    fn without_a_prompt_only_what_waits_for_the_model_goes_on() {
        let (mut session, dir) = empty("waits");
        for (entry, waits) in [
            (Entry::Effort(Effort::High), false),
            (user(), true),
            (assistant(&[]), false),
            (Entry::Results(Vec::new()), true),
            (Entry::Effort(Effort::Low), true),
        ] {
            append(&mut session, &[entry]);
            let before = context(&session);
            let resumed = resume(&mut session, None, None);
            assert_eq!(resumed.is_ok(), waits, "{before}");
            assert!(matches!(resumed, Ok(()) | Err(ResumeError::Nothing)));
            assert_eq!(context(&session), before);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_compaction_leaves_what_waited_before_it_waiting() {
        let compaction = || Entry::Compaction(Compaction::View("view".to_owned()));
        for (name, before, waits) in [
            ("compacted-user", user(), true),
            ("compacted-results", Entry::Results(Vec::new()), true),
            ("compacted-answer", assistant(&[]), false),
        ] {
            // Ended before the effort that follows a compaction, and after it.
            let (mut session, dir) = empty(name);
            append(&mut session, &[before, compaction()]);
            for effort in [None, Some(Entry::Effort(Effort::High))] {
                append(&mut session, effort.as_slice());
                let stored = context(&session);
                // From the head, and from the compaction, which is entry 2.
                for from in [None, Some(2)] {
                    let resumed = resume(&mut session, from, None);
                    assert_eq!(resumed.is_ok(), waits, "{name} {from:?}");
                    assert!(matches!(resumed, Ok(()) | Err(ResumeError::Nothing)));
                }
                if !waits {
                    assert_eq!(context(&session), stored);
                }
            }
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn calls_without_a_result_get_one_before_the_new_effort() {
        for (name, effort, after) in [
            ("cut", None, None),
            (
                "cut-prompt",
                Some(Effort::Low),
                Some(Entry::Effort(Effort::Low)),
            ),
        ] {
            let (mut session, dir) = empty(name);
            let cut = [Entry::Effort(Effort::High), user(), assistant(&["a", "b"])];
            append(&mut session, &cut);

            resume(&mut session, None, effort).unwrap();

            let mut expected = cut.to_vec();
            expected.push(interrupted(&["a", "b"]));
            expected.extend(after);
            assert_eq!(context(&session), json(&expected));
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn an_effort_is_stored_when_it_differs_from_the_last() {
        let (mut session, dir) = empty("effort");
        let mut expected = vec![Entry::Effort(Effort::High), user(), assistant(&[])];
        append(&mut session, &expected);
        for (effort, stored) in [
            (Effort::High, false),
            (Effort::Low, true),
            (Effort::Low, false),
            (Effort::High, true),
        ] {
            resume(&mut session, None, Some(effort)).unwrap();
            expected.extend(stored.then_some(Entry::Effort(effort)));
            assert_eq!(context(&session), json(&expected));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_branch_is_resumed_from_its_entry_and_a_refused_one_moves_nothing() {
        let (mut session, dir) = empty("from");
        let entries = [
            Entry::Effort(Effort::High),
            user(),
            assistant(&["a"]),
            interrupted(&["a"]),
            assistant(&[]),
        ];
        append(&mut session, &entries);

        for nothing in [1, 5] {
            let refused = resume(&mut session, Some(nothing), None);
            assert!(matches!(refused, Err(ResumeError::Nothing)), "{refused:?}");
        }
        let refused = resume(&mut session, Some(99), Some(Effort::Low));
        assert!(
            matches!(
                refused,
                Err(ResumeError::Store(StoreError::NoEntry { entry: 99, .. }))
            ),
            "{refused:?}"
        );
        assert_eq!(context(&session), json(&entries));

        resume(&mut session, Some(3), None).unwrap();
        assert_eq!(context(&session), json(&entries[..4]));

        resume(&mut session, Some(2), Some(Effort::Low)).unwrap();
        let mut expected = entries[..2].to_vec();
        expected.push(Entry::Effort(Effort::Low));
        assert_eq!(context(&session), json(&expected));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn without_a_message_the_loop_goes_on_and_end_still_runs() {
        let (mut session, dir) = empty("resumed-prompt");
        append(&mut session, &[Entry::Effort(Effort::High), user()]);
        let (ends, mut ended) = mpsc::unbounded_channel();
        let extensions = Extensions(vec![Extension {
            input: hook(|_: String| -> future::Ready<String> { panic!("there is no message") }),
            end: hook(move |outcome| {
                ends.send(outcome).unwrap();
                future::ready(())
            }),
            ..Extension::default()
        }]);
        let (events, _shown) = mpsc::unbounded_channel();
        let (_cancel, cancelled) = watch::channel(false);
        let tools = Extended {
            tools: &toolbox(&session, &dir),
            extensions: &extensions,
        };
        let outcome = prompt(
            &Hello,
            &tools,
            &mut session,
            None,
            LIMITS,
            User {
                events: &events,
                cancel: &cancelled,
                queue: &Queue::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(ended.recv().await, Some(Some(Outcome::Done)));
        let entries = session.context().unwrap();
        assert!(
            matches!(
                entries[..],
                [Entry::Effort(_), Entry::User(_), Entry::Assistant { .. }]
            ),
            "{entries:?}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
