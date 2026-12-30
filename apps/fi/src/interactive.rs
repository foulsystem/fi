// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `fi` without a prompt, in a terminal: what the UI asks for is done on one provider, and on one
//! toolbox and session until `/new`.

use std::{
    fs,
    io::{self, Write as _},
    path::Path,
    process::ExitCode,
};

use fi_anthropic::Anthropic;
use fi_core::{Cost, Effort, Event, Journal as _};
use fi_runtime::{Extended, Limits, Queue, Toolbox, Trust, User, When};
use fi_store::{Session, Store};
use fi_tui::{Command, Footer, Update};
use tokio::{
    sync::{
        mpsc::{self, UnboundedReceiver, UnboundedSender},
        watch,
    },
    task,
};

use crate::{CANCELLED, FiError, Place, config, described, interrupt, stops, trust};

/// Said when the UI asks for what has to wait, before it knows that fi works.
const BUSY: &str = "fi is working: press Esc to stop it first";

/// What the UI starts with.
pub(crate) struct Interactive<'a> {
    pub(crate) place: Place,
    pub(crate) provider: &'a Anthropic,
    pub(crate) model: String,
    pub(crate) session: Session,
    pub(crate) toolbox: Toolbox,
    pub(crate) limits: Limits,
    /// The effort of the next prompt.
    pub(crate) effort: Effort,
    /// Whether the session was interrupted, and goes on at once.
    pub(crate) go_on: bool,
}

/// The side of the UI, as fi writes to it.
struct Link {
    /// `None` once the UI has to end.
    updates: Option<UnboundedSender<Update>>,
    /// What the footer shows now.
    footer: Footer,
    /// The working directory, whose branch the footer shows.
    cwd: std::path::PathBuf,
    /// The session, whose cost the footer shows.
    session: i64,
    /// A connection that the session does not have, to read what it costs.
    costs: Store,
}

impl Link {
    fn say(&self, update: Update) {
        if let Some(ref updates) = self.updates {
            // A UI that is gone says so by its commands, which end.
            drop(updates.send(update));
        }
    }

    /// Shows the footer, with the branch and the cost as they are now.
    fn footer(&mut self) {
        self.footer.branch = branch(&self.cwd);
        match self.costs.cost(self.session) {
            Ok(cost) => self.footer.cost = cost,
            Err(error) => self.say(Update::Error(described(&error))),
        }
        self.say(Update::Footer(self.footer.clone()));
    }

    /// Takes the effort the UI chose. The footer is said again: one said meanwhile had the old one.
    fn effort(&mut self, effort: Effort) {
        self.footer.effort = effort;
        self.footer();
    }

    fn waiting(&self, queue: &Queue) {
        let (now, end): (Vec<_>, Vec<_>) = queue
            .waiting()
            .into_iter()
            .partition(|&(when, _)| when == When::Now);
        let texts = |list: Vec<(When, String)>| list.into_iter().map(|(_, text)| text).collect();
        self.say(Update::Waiting {
            now: texts(now),
            end: texts(end),
        });
    }

    /// Puts the messages that wait back in the prompt.
    fn take_back(&self, queue: &Queue) {
        let messages: Vec<String> = queue.take();
        if !messages.is_empty() {
            self.say(Update::Restore(messages.join("\n\n")));
        }
        self.waiting(queue);
    }

    fn event(&mut self, event: Event, queue: &Queue) {
        let sent = matches!(event, Event::Sent(_));
        // A command may have changed the branch, and a response has a cost.
        let changed = matches!(event, Event::Ran(_) | Event::Usage(_));
        self.say(Update::Event(event));
        if sent {
            self.waiting(queue);
        }
        if changed {
            self.footer();
        }
    }
}

/// Whether fi goes on once a command of the UI is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    End,
}

struct App<'a> {
    place: Place,
    provider: &'a Anthropic,
    session: Session,
    toolbox: Toolbox,
    limits: Limits,
    queue: Queue,
    link: Link,
    commands: UnboundedReceiver<Command>,
    /// `true` once a signal asks fi to stop.
    signalled: watch::Receiver<bool>,
}

/// Runs the UI until the user quits or a signal asks to stop, then says how to go on.
pub(crate) async fn run(start: Interactive<'_>) -> Result<ExitCode, FiError> {
    let costs = Store::open(&start.place.data)?;
    let (signal, signalled) = watch::channel(false);
    // Before the UI takes the terminal, so that a `kill` meanwhile gives it back.
    tokio::spawn(interrupt(stops(true).map_err(FiError::Signals)?, signal));
    let (updates, shown) = mpsc::unbounded_channel();
    let (asked, commands) = mpsc::unbounded_channel();
    // It blocks, and has a runtime of its own.
    let ui = task::spawn_blocking(move || fi_tui::run(shown, asked));
    let mut app = App {
        link: Link {
            updates: Some(updates),
            footer: footer(
                &start.place.cwd,
                start.model,
                start.effort,
                start.limits,
                start.provider.subscription(),
            ),
            cwd: start.place.cwd.clone(),
            session: start.session.id(),
            costs,
        },
        place: start.place,
        provider: start.provider,
        session: start.session,
        toolbox: start.toolbox,
        limits: start.limits,
        queue: Queue::default(),
        commands,
        signalled: signalled.clone(),
    };
    let served = app.serve(start.go_on).await;
    let id: i64 = app.session.id();
    // Ends the UI, before an error is written: it would be lost on the screen of the UI.
    app.link.updates = None;
    ui.await.map_err(FiError::Crashed)??;
    served?;
    // The terminal may be gone.
    drop(writeln!(io::stderr(), "fi -s {id} to go on"));
    let code = if *signalled.borrow() {
        ExitCode::from(CANCELLED)
    } else {
        ExitCode::SUCCESS
    };
    Ok(code)
}

/// Waits for a signal that asks fi to stop.
async fn stopped(signalled: &mut watch::Receiver<bool>) {
    // The sender lives as long as fi.
    drop(signalled.wait_for(|stop| *stop).await);
}

impl App<'_> {
    /// Shows the session, then does what the UI asks for until it ends.
    async fn serve(&mut self, go_on: bool) -> Result<(), FiError> {
        self.link.footer();
        self.link.say(Update::Entries(self.session.context()?));
        if go_on && self.work(None).await == Flow::End {
            return Ok(());
        }
        loop {
            let command = tokio::select! {
                biased;
                () = stopped(&mut self.signalled) => return Ok(()),
                command = self.commands.recv() => command,
            };
            match command {
                Some(Command::Send(text) | Command::SendAtEnd(text)) => {
                    if self.work(Some(text)).await == Flow::End {
                        return Ok(());
                    }
                }
                Some(Command::TakeBack) => self.link.take_back(&self.queue),
                // The work it was meant for has ended.
                Some(Command::Stop) => {}
                Some(Command::Effort(effort)) => self.link.effort(effort),
                Some(Command::Compact) => self.compact(),
                Some(Command::New) => self.new_session().await,
                Some(Command::Quit) | None => return Ok(()),
            }
        }
    }

    /// Answers `text`, or goes on without one, while taking what the UI asks for.
    async fn work(&mut self, text: Option<String>) -> Flow {
        let Self {
            ref place,
            provider,
            ref mut session,
            ref toolbox,
            limits,
            ref queue,
            ref mut link,
            ref mut commands,
            ref mut signalled,
        } = *self;
        // As `-c` does: the effort, and results for calls that a failed prompt left without one.
        if text.is_some()
            && let Err(error) = fi_runtime::resume(session, None, Some(link.footer.effort))
        {
            link.say(Update::Error(described(&error)));
            return Flow::Continue;
        }
        link.say(Update::Working(true));
        let (cancel, cancelled) = watch::channel(false);
        let (events, mut happened) = mpsc::unbounded_channel();
        let tools = Extended {
            tools: toolbox,
            extensions: &place.extensions,
        };
        let user = User {
            events: &events,
            cancel: &cancelled,
            queue,
        };
        let mut flow = Flow::Continue;
        let ended = {
            let answer = fi_runtime::prompt(provider, &tools, session, text, limits, user);
            tokio::pin!(answer);
            loop {
                tokio::select! {
                    biased;
                    () = stopped(signalled), if flow == Flow::Continue => {
                        flow = Flow::End;
                        cancel.send_replace(true);
                        // The terminal is given back while the command is being stopped.
                        link.updates = None;
                    }
                    Some(event) = happened.recv() => link.event(event, queue),
                    command = commands.recv(), if flow == Flow::Continue => match command {
                        Some(Command::Send(text)) => {
                            queue.push(When::Now, text);
                            link.waiting(queue);
                        }
                        Some(Command::SendAtEnd(text)) => {
                            queue.push(When::End, text);
                            link.waiting(queue);
                        }
                        Some(Command::TakeBack) => link.take_back(queue),
                        Some(Command::Stop) => {
                            cancel.send_replace(true);
                        }
                        Some(Command::Effort(effort)) => link.effort(effort),
                        Some(Command::Compact | Command::New) => {
                            link.say(Update::Notice(BUSY.to_owned()));
                        }
                        Some(Command::Quit) | None => {
                            flow = Flow::End;
                            cancel.send_replace(true);
                        }
                    },
                    ended = &mut answer => break ended,
                }
            }
        };
        while let Ok(event) = happened.try_recv() {
            link.event(event, queue);
        }
        link.say(Update::Working(false));
        match ended {
            Ok(outcome) => {
                if let Some((_, why)) = crate::why(outcome) {
                    link.say(Update::Notice(why.to_owned()));
                }
            }
            Err(error) => link.say(Update::Error(described(&error))),
        }
        link.take_back(queue);
        link.footer();
        flow
    }

    /// Compacts the session now.
    fn compact(&mut self) {
        let (events, mut happened) = mpsc::unbounded_channel();
        let compacted = fi_runtime::compact(&mut self.session, &self.toolbox, self.limits, &events);
        while let Ok(event) = happened.try_recv() {
            self.link.event(event, &self.queue);
        }
        match compacted {
            Ok(true) => {}
            Ok(false) => self
                .link
                .say(Update::Notice("nothing to compact".to_owned())),
            Err(error) => self.link.say(Update::Error(described(&error))),
        }
    }

    /// Starts a new session. The current one stays if that fails.
    async fn new_session(&mut self) {
        let shown = match self.fresh().await {
            Ok((session, toolbox, said)) => {
                self.link.session = session.id();
                self.session = session;
                self.toolbox = toolbox;
                self.session.context().map(|entries| (entries, said))
            }
            Err(error) => return self.link.say(Update::Error(described(&error))),
        };
        match shown {
            Ok((entries, said)) => {
                self.link.say(Update::Entries(entries));
                let new = format!("session {}", self.session.id());
                for notice in std::iter::once(new).chain(said) {
                    self.link.say(Update::Notice(notice));
                }
                self.link.footer();
            }
            Err(error) => self.link.say(Update::Error(described(&error))),
        }
    }

    /// A new session, its toolbox, and what was left out of it.
    async fn fresh(&self) -> Result<(Session, Toolbox, Vec<String>), FiError> {
        let mut said: Vec<String> = Vec::new();
        let loaded: Trust;
        let trust: &Trust = if let Some(ref trust) = self.place.trust {
            trust
        } else {
            loaded = self.load_trust(&mut said)?;
            &loaded
        };
        let store = crate::open_store(&self.place.data)?;
        let effort = self.link.footer.effort;
        let workspace = self.place.workspace();
        let (session, left) = self.place.start(store, &workspace, trust, effort).await?;
        said.extend(left.into_iter().map(crate::left_out));
        let toolbox = self.place.toolbox(&session, workspace, false)?;
        Ok((session, toolbox, said))
    }

    /// What `trust.json` says, for a UI that did not start a session. The user cannot be asked any
    /// more, so what would be asked is added to `said`, as without a terminal.
    fn load_trust(&self, said: &mut Vec<String>) -> Result<Trust, FiError> {
        let path = self.place.user.join(trust::FILE);
        let home = config::home();
        let mut trust: Trust = trust::load(&path, home.as_deref())?;
        let skills = crate::skill_places(&self.place.user);
        if let Some(undecided) = fi_runtime::undecided(&self.place.cwd, &skills, &trust) {
            let mut line: Vec<u8> = Vec::new();
            trust::settle(
                &mut trust,
                &undecided,
                &path,
                home.as_deref(),
                None::<io::Empty>,
                &mut line,
            )
            .map_err(FiError::Ask)?;
            said.push(String::from_utf8_lossy(&line).trim_end().to_owned());
        }
        Ok(trust)
    }
}

/// The footer of a UI that starts in `cwd`.
fn footer(cwd: &Path, model: String, effort: Effort, limits: Limits, subscription: bool) -> Footer {
    let inside_home = config::home().and_then(|home| cwd.strip_prefix(home).ok());
    let directory: String = match inside_home {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => cwd.display().to_string(),
    };
    Footer {
        directory,
        // Read each time it is shown.
        branch: None,
        model,
        effort,
        limit: limits.limit,
        // Read each time it is shown.
        cost: Cost::default(),
        subscription,
    }
}

/// The branch of the git repository of `dir`, as its `HEAD` says it.
fn branch(dir: &Path) -> Option<String> {
    let mut git = dir
        .ancestors()
        .map(|ancestor| ancestor.join(".git"))
        .find(|git| git.exists())?;
    // A linked worktree and a submodule have a file that names the directory.
    if git.is_file() {
        let link = fs::read_to_string(&git).ok()?;
        let target = link.strip_prefix("gitdir: ")?.trim_end();
        git = git.parent()?.join(target);
    }
    let head = fs::read_to_string(git.join("HEAD")).ok()?;
    let branch = head.trim_end().strip_prefix("ref: refs/heads/");
    Some(branch.unwrap_or("detached").to_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::branch;

    #[test]
    fn the_branch_is_the_one_of_head() {
        let directory = TempDir::new().unwrap();
        let repo = directory.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir(repo.join("sub")).unwrap();
        let head = |text: &str| fs::write(repo.join(".git/HEAD"), text).unwrap();
        head("ref: refs/heads/feat/tui\n");
        assert_eq!(branch(&repo.join("sub")).as_deref(), Some("feat/tui"));
        head("0123456789012345678901234567890123456789\n");
        assert_eq!(branch(&repo).as_deref(), Some("detached"));

        let tree = directory.path().join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join(".git"), "gitdir: ../repo/.git\n").unwrap();
        assert_eq!(branch(&tree).as_deref(), Some("detached"));
    }
}
