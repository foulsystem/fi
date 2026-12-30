// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `fi` without a prompt, in a terminal: what the UI asks for is done on one provider, and on one
//! toolbox and session until `/new`.

mod shell;

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::{Duration, SystemTime},
};

use fi_anthropic::Anthropic;
use fi_core::{Cost, Effort, Entry, Event, Outcome};
use fi_runtime::{Extended, Limits, Message, Queue, Toolbox, Trust, User, When};
use fi_store::{Session, Store, StoreError};
use fi_tui::{Command, Footer, Update};
use ignore::WalkBuilder;
use tokio::{
    sync::{
        mpsc::{self, UnboundedReceiver, UnboundedSender},
        watch,
    },
    task,
};

use self::shell::Shell;
use crate::{CANCELLED, FiError, Place, config, described, interrupt, stops, trust};

/// Said when the UI asks for what has to wait, before it knows that fi works.
const BUSY: &str = "fi is working: press Esc to stop it first";

/// How many files the UI is told about at most.
const MOST_FILES: usize = 100_000;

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
    cwd: PathBuf,
    /// The session, whose cost the footer shows.
    session: i64,
    /// A connection that the session does not have, to read what it costs.
    costs: Store,
    /// How long the provider keeps its cache, from the start of a request.
    cache_lifetime: Duration,
    /// When what the next request is sent after was last stored.
    stored: SystemTime,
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

    /// Shows the stored conversation of `session`, as far as it is in its context, and until when
    /// the cache of its last request lasts.
    fn show(&mut self, session: &Session) -> Result<(), StoreError> {
        let history = session.history(None)?;
        self.footer.cache = fi_runtime::requested(&history)
            .and_then(|start| start.checked_add(self.cache_lifetime));
        let shown = history
            .iter()
            .rposition(|record| matches!(record.entry, Entry::Compaction(_)))
            .unwrap_or(0);
        let entries = history
            .into_iter()
            .skip(shown)
            .map(|record| (record.created_at, record.entry))
            .collect();
        self.say(Update::Entries(entries));
        Ok(())
    }

    /// Lists the files of the working directory for the UI, off this thread, which answers it
    /// meanwhile.
    fn files(&self) {
        let Some(ref updates) = self.updates else {
            return;
        };
        // Weak, so that a long walk does not keep the UI open.
        let updates = updates.downgrade();
        let cwd = self.cwd.clone();
        task::spawn_blocking(move || {
            let names = files(&cwd, || updates.upgrade().is_some());
            if let Some(updates) = updates.upgrade() {
                drop(updates.send(Update::Files(names)));
            }
        });
    }

    /// Shows how a command of the user ended.
    fn ran(&mut self, ran: Update) {
        self.say(ran);
        // It may have changed the branch.
        self.footer();
    }

    fn waiting(&self, queue: &Queue, shell: &Shell) {
        let queued = queue.waiting();
        let queued = queued.iter().map(|&(when, ref text)| (when, text.as_str()));
        let (now, end): (Vec<_>, Vec<_>) = queued
            .chain(shell.held())
            .partition(|&(when, _)| when == When::Now);
        let texts =
            |list: Vec<(When, &str)>| list.into_iter().map(|(_, text)| text.to_owned()).collect();
        self.say(Update::Waiting {
            now: texts(now),
            end: texts(end),
        });
    }

    /// Puts the messages that wait to be sent back in the prompt, and with `held` those that wait
    /// for a command.
    fn take_back(&self, queue: &Queue, shell: &mut Shell, held: bool) {
        let mut messages: Vec<String> = Vec::new();
        let mut commands = Vec::new();
        for message in queue.take() {
            messages.push(message.text);
            commands.extend(message.commands);
        }
        shell.give_back(commands);
        if held {
            messages.extend(shell.unhold());
        }
        if !messages.is_empty() {
            self.say(Update::Restore(messages.join("\n\n")));
        }
        self.waiting(queue, shell);
    }

    fn event(&mut self, event: Event, queue: &Queue, shell: &Shell) {
        match event {
            // What a request is sent after.
            Event::Sent(_) | Event::Ran(_) | Event::Compacted { .. } => {
                self.stored = SystemTime::now();
            }
            // The request of this response was sent after what was stored before it.
            Event::Usage(_) => {
                self.footer.cache = self.stored.checked_add(self.cache_lifetime);
                self.stored = SystemTime::now();
            }
            Event::Text(_)
            | Event::Call(_)
            | Event::Thinking(_)
            | Event::Retry { .. }
            | Event::CacheMiss { .. } => {}
        }
        let sent = matches!(event, Event::Sent(_));
        // A command may have changed the branch, and a response has a cost.
        let changed = matches!(event, Event::Ran(_) | Event::Usage(_));
        self.say(Update::Event(event));
        if sent {
            self.waiting(queue, shell);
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
    toolbox: Arc<Toolbox>,
    limits: Limits,
    queue: Queue,
    shell: Shell,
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
            cache_lifetime: start.limits.cache_lifetime,
            stored: SystemTime::now(),
        },
        place: start.place,
        provider: start.provider,
        session: start.session,
        toolbox: Arc::new(start.toolbox),
        limits: start.limits,
        queue: Queue::default(),
        shell: Shell::default(),
        commands,
        signalled: signalled.clone(),
    };
    let served = app.serve(start.go_on).await;
    let id: i64 = app.session.id();
    // Ends the UI, before an error is written: it would be lost on the screen of the UI.
    app.link.updates = None;
    app.shell.close().await;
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
        self.link.show(&self.session)?;
        self.link.footer();
        if go_on && self.work(None).await == Flow::End {
            return Ok(());
        }
        loop {
            if let Some((_, message)) = self.shell.next(&self.toolbox) {
                self.link.waiting(&self.queue, &self.shell);
                if self.work(Some(message)).await == Flow::End {
                    return Ok(());
                }
                continue;
            }
            let command = tokio::select! {
                biased;
                () = stopped(&mut self.signalled) => return Ok(()),
                ran = self.shell.ended() => {
                    self.link.ran(ran);
                    continue;
                }
                command = self.commands.recv() => command,
            };
            match command {
                Some(Command::Send(text)) => self.say(When::Now, text),
                Some(Command::SendAtEnd(text)) => self.say(When::End, text),
                Some(Command::Shell { command, told }) => self.shell.run(command, told),
                Some(Command::StopShell) => self.shell.stop(),
                Some(Command::Files) => self.link.files(),
                Some(Command::TakeBack) => {
                    self.link.take_back(&self.queue, &mut self.shell, true);
                }
                // The work it was meant for has ended.
                Some(Command::Stop) => {}
                Some(Command::Effort(effort)) => self.link.effort(effort),
                Some(Command::Compact) => self.compact(),
                Some(Command::New) => self.new_session().await,
                Some(Command::Quit) | None => return Ok(()),
            }
        }
    }

    /// Keeps a message until it is sent, which is at once unless a command runs.
    fn say(&mut self, when: When, text: String) {
        self.shell.say(when, text);
        self.link.waiting(&self.queue, &self.shell);
    }

    /// Answers `message`, or goes on without one, while taking what the UI asks for.
    async fn work(&mut self, message: Option<Message>) -> Flow {
        let Self {
            ref place,
            provider,
            ref mut session,
            ref toolbox,
            limits,
            ref queue,
            ref mut shell,
            ref mut link,
            ref mut commands,
            ref mut signalled,
        } = *self;
        // As `-c` does: the effort, and results for calls that a failed prompt left without one.
        if message.is_some()
            && let Err(error) = fi_runtime::resume(session, None, Some(link.footer.effort))
        {
            link.say(Update::Error(described(&error)));
            shell.give_back(message.map_or_else(Vec::new, |message| message.commands));
            return Flow::Continue;
        }
        // Those of the message, until it is stored.
        let mut unstored = message
            .as_ref()
            .map_or_else(Vec::new, |message| message.commands.clone());
        link.stored = SystemTime::now();
        link.say(Update::Working(true));
        let (cancel, cancelled) = watch::channel(false);
        let (events, mut happened) = mpsc::unbounded_channel();
        let tools: Extended<'_, Toolbox> = Extended {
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
            let answer = fi_runtime::prompt(provider, &tools, session, message, limits, user);
            tokio::pin!(answer);
            loop {
                while let Some((when, message)) = shell.next(toolbox) {
                    queue.push(when, message);
                    link.waiting(queue, shell);
                }
                tokio::select! {
                    biased;
                    () = stopped(signalled), if flow == Flow::Continue => {
                        flow = Flow::End;
                        cancel.send_replace(true);
                        shell.cancel();
                        // The terminal is given back while the command is being stopped.
                        link.updates = None;
                    }
                    Some(event) = happened.recv() => {
                        if matches!(event, Event::Sent(_)) {
                            unstored.clear();
                        }
                        link.event(event, queue, shell);
                    }
                    ran = shell.ended() => link.ran(ran),
                    command = commands.recv(), if flow == Flow::Continue => {
                        flow = asked_while_working(command, link, shell, queue, &cancel);
                    }
                    ended = &mut answer => break ended,
                }
            }
        };
        while let Ok(event) = happened.try_recv() {
            if matches!(event, Event::Sent(_)) {
                unstored.clear();
            }
            link.event(event, queue, shell);
        }
        let done = matches!(ended, Ok(Outcome::Done));
        if done {
            link.say(Update::Finished);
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
        // Once answered, what waits for a command is still sent after it.
        link.take_back(queue, shell, !done);
        shell.give_back(unstored);
        link.footer();
        flow
    }

    /// Compacts the session now.
    fn compact(&mut self) {
        let (events, mut happened) = mpsc::unbounded_channel();
        let compacted = fi_runtime::compact(&mut self.session, &self.toolbox, self.limits, &events);
        while let Ok(event) = happened.try_recv() {
            self.link.event(event, &self.queue, &self.shell);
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
        let said = match self.fresh().await {
            Ok((session, toolbox, said)) => {
                let held = self.shell.unhold();
                if !held.is_empty() {
                    self.link.say(Update::Restore(held.join("\n\n")));
                }
                self.shell.close().await;
                self.link.waiting(&self.queue, &self.shell);
                self.link.session = session.id();
                self.session = session;
                self.toolbox = Arc::new(toolbox);
                said
            }
            Err(error) => return self.link.say(Update::Error(described(&error))),
        };
        match self.link.show(&self.session) {
            Ok(()) => {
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

/// Does what the UI asks for while fi works.
fn asked_while_working(
    command: Option<Command>,
    link: &mut Link,
    shell: &mut Shell,
    queue: &Queue,
    cancel: &watch::Sender<bool>,
) -> Flow {
    match command {
        Some(Command::Send(text)) => {
            shell.say(When::Now, text);
            link.waiting(queue, shell);
        }
        Some(Command::SendAtEnd(text)) => {
            shell.say(When::End, text);
            link.waiting(queue, shell);
        }
        Some(Command::Shell { command, told }) => shell.run(command, told),
        Some(Command::StopShell) => shell.stop(),
        Some(Command::Files) => link.files(),
        Some(Command::TakeBack) => link.take_back(queue, shell, true),
        Some(Command::Stop) => {
            cancel.send_replace(true);
        }
        Some(Command::Effort(effort)) => link.effort(effort),
        Some(Command::Compact | Command::New) => link.say(Update::Notice(BUSY.to_owned())),
        Some(Command::Quit) | None => {
            cancel.send_replace(true);
            // The call of the model may wait for the shell.
            shell.cancel();
            return Flow::End;
        }
    }
    Flow::Continue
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
        // Set when the conversation is shown.
        cache: None,
    }
}

/// The files of `dir` that are not ignored, hidden ones included and `.git` not, as paths relative
/// to it. Stops once nobody `wants` them.
fn files(dir: &Path, wanted: impl Fn() -> bool) -> Vec<String> {
    let mut files: Vec<String> = WalkBuilder::new(dir)
        .hidden(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build()
        .take_while(|_| wanted())
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| !kind.is_dir()))
        .filter_map(|entry| {
            let path = entry.path().strip_prefix(dir).ok()?;
            path.to_str().map(str::to_owned)
        })
        .take(MOST_FILES)
        .collect();
    files.sort_unstable();
    files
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

    use super::{branch, files};

    #[test]
    fn the_files_are_those_that_git_would_not_ignore() {
        let directory = TempDir::new().unwrap();
        let dir = directory.path();
        for sub in [".git", "src", "target"] {
            fs::create_dir(dir.join(sub)).unwrap();
        }
        for file in [".git/HEAD", "src/a.rs", "target/out", ".env", "b"] {
            fs::write(dir.join(file), "").unwrap();
        }
        fs::write(dir.join(".gitignore"), "target\n").unwrap();
        assert_eq!(files(dir, || true), [".env", ".gitignore", "b", "src/a.rs"]);
        assert_eq!(files(dir, || false), [""; 0]);
    }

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
