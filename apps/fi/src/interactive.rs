// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `fi` without a prompt, in a terminal: what the UI asks for is done on one provider, and on one
//! toolbox and session until `/new` or `/resume`.

mod agents;
mod refresh;
mod review;
mod shell;
mod side;

use std::{
    fs, future,
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::{Duration, SystemTime},
};

use fi_anthropic::{Anthropic, AnthropicError};
use fi_core::{Catalog as _, Cost, Effort, Event, Journal as _, Model, Outcome, Provider as _};
use fi_extension::Extensions;
use fi_runtime::{
    Extended, Found, Limits, Loaded, Message, Queue, Sent, TableError, Toolbox, Trust, User, When,
};
use fi_store::{Aside, Session, Store, StoreError};
use fi_tui::{
    Command, ContextRow, Footer, ModelRow, SessionRow, SideNews, TableCell, TableData, TreeEntry,
    Update,
};
use ignore::WalkBuilder;
use tokio::{
    sync::{
        mpsc::{self, UnboundedReceiver, UnboundedSender},
        oneshot, watch,
    },
    task::{self, JoinError, JoinSet},
};

use self::{
    agents::Watched,
    refresh::{Refreshed, Refreshes, due},
    shell::Shell,
};
use crate::{
    CANCELLED, FiError, Kept, Place, Stored, capped, carry_on, config, described, interrupt, kept,
    mcp, models, open_store, stops, subagents::Subagents, trust,
};

/// Said when the UI asks for what has to wait, before it knows that fi works.
const BUSY: &str = "fi is working: press Esc to stop it first";

/// How many files the UI is told about at most.
const MOST_FILES: usize = 100_000;

/// What the provider answers when asked for its models.
type Listed = Result<Vec<Model>, AnthropicError>;

/// The tables among the results of a session.
type Read = Result<Vec<Found>, TableError>;

/// What the UI starts with.
pub(crate) struct Interactive {
    pub(crate) place: Place,
    /// It asks for the model of `session`.
    pub(crate) provider: Anthropic,
    /// The configured model, which a new session has.
    pub(crate) model: String,
    pub(crate) session: Session,
    pub(crate) toolbox: Toolbox,
    pub(crate) limits: Limits,
    /// The effort of the next prompt.
    pub(crate) effort: Effort,
    /// What it loaded, when it is new.
    pub(crate) loaded: Option<Loaded>,
    /// What to say of the MCP servers that gave no tools.
    pub(crate) left: Vec<String>,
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
    /// A connection that the session does not have, for what is not of the current one.
    store: Store,
    /// As configured: those of a prompt also depend on its model.
    limits: Limits,
    /// The size of the context as of the last response, which another model has to read anew.
    context: Option<u64>,
    /// The next request of the last prompt, `at` the time when what it is sent after was stored.
    next: Sent,
    /// The requests with the context, whose caches may still hold it.
    sent: Vec<Sent>,
    /// The provider, as asked for its models and side questions: a copy, since the loop has the
    /// other one.
    beside: Anthropic,
    /// The question for the models, while it is not answered.
    listing: JoinSet<Listed>,
    /// The question for what changed in the files, while it is not answered.
    reviewing: JoinSet<review::Found>,
    /// The results that are read for their tables, while they are.
    reading: JoinSet<Read>,
    /// The side questions that have not ended.
    asking: JoinSet<side::Asked>,
    /// Dropping it stops the last side question.
    aside: Option<oneshot::Sender<()>>,
    refreshes: Refreshes,
    /// What is open of the agents.
    watched: Option<Watched>,
}

impl Link {
    /// Shows nothing yet of `session`, which runs in `cwd` and asks `provider`.
    fn new(
        updates: UnboundedSender<Update>,
        store: Store,
        cwd: &Path,
        session: i64,
        provider: &Anthropic,
        limits: Limits,
        effort: Effort,
    ) -> Self {
        let model = provider.model().to_owned();
        Self {
            updates: Some(updates),
            footer: footer(cwd, model.clone(), effort, limits, provider.subscription()),
            cwd: cwd.to_owned(),
            session,
            store,
            limits,
            context: None,
            next: Sent {
                model,
                effort: Some(effort),
                fast: false,
                at: SystemTime::now(),
            },
            sent: Vec::new(),
            beside: provider.clone(),
            listing: JoinSet::new(),
            reviewing: JoinSet::new(),
            reading: JoinSet::new(),
            asking: JoinSet::new(),
            aside: None,
            refreshes: Refreshes::new(provider.cache()),
            watched: None,
        }
    }

    fn say(&self, update: Update) {
        if let Some(ref updates) = self.updates {
            // A UI that is gone says so by its commands, which end.
            drop(updates.send(update));
        }
    }

    /// Says `update`, or why there is none.
    fn answer(&self, update: Result<Update, StoreError>) {
        self.say(update.unwrap_or_else(|error| Update::Error(described(&error))));
    }

    /// The limits of a prompt to `model`.
    fn limits(&self, model: &str) -> Limits {
        capped(self.limits, &self.store, model).unwrap_or_else(|error| {
            self.say(Update::Error(described(&error)));
            self.limits
        })
    }

    /// When `model` was last sent what its cache still needs for the next prompt.
    fn last_sent(&self, model: &str) -> Option<SystemTime> {
        let provider = self.asking(model);
        fi_runtime::last_sent(&self.sent, &provider, Some(self.footer.effort))
    }

    /// The provider as the next prompt to `model` asks it.
    fn asking(&self, model: &str) -> Anthropic {
        let mut provider = self.beside.clone();
        provider.set_model(model);
        provider.set_fast(self.footer.fast);
        provider
    }

    /// How long until the cache of the last request has to be refreshed. None when it is not to be,
    /// as when the next prompt does not read it.
    fn refresh_wait(&self) -> Option<Duration> {
        let last = self.sent.last()?;
        if self.last_sent(&self.footer.model) != Some(last.at) {
            return None;
        }
        self.refreshes.wait(last.at, SystemTime::now())
    }

    /// Refreshes the cache of the last request, if it is time to.
    fn refresh(&mut self) {
        // The clock of the wait stands still while the computer sleeps.
        if self.refresh_wait() != Some(Duration::ZERO) {
            return;
        }
        let Some(before) = self.sent.last().map(|sent| sent.at) else {
            return;
        };
        let provider = self.asking(&self.footer.model);
        match self.store.snapshot(self.session) {
            Ok(snapshot) => match fi_runtime::last_answered(&snapshot.history, &provider) {
                Some(answered) => self.refreshes.start(provider, snapshot, answered, before),
                None => self.refreshes.end(),
            },
            Err(error) => {
                self.refreshes.end();
                self.say(Update::Error(described(&error)));
            }
        }
    }

    /// Stores what a refresh cost. After one that did not keep the cache, it is left to expire.
    fn refreshed(&mut self, refreshed: Result<Refreshed, JoinError>) {
        let refreshed = match refreshed {
            Ok(refreshed) => refreshed,
            Err(error) => {
                self.refreshes.end();
                return self.say(Update::Error(described(&error)));
            }
        };
        let stored =
            self.store
                .side_tries(self.session, Aside::Refresh(refreshed.by), &refreshed.tries);
        if let Err(error) = stored {
            self.say(Update::Error(described(&error)));
        }
        match refreshed.at() {
            Some(at) => {
                let before = refreshed.before;
                // A compaction may have come meanwhile, or another response.
                if let Some(sent) = self.sent.iter_mut().rfind(|sent| sent.at == before) {
                    sent.at = at;
                }
            }
            None => self.refreshes.end(),
        }
        self.footer();
    }

    /// Says that a prompt is being answered by `model`, at the effort chosen last.
    fn start(&mut self, model: &str) {
        self.next = Sent {
            model: model.to_owned(),
            effort: Some(self.footer.effort),
            fast: self.footer.fast,
            at: SystemTime::now(),
        };
        self.say(Update::Working(true));
    }

    /// Shows the footer, with the branch, the limits, the cache and the cost as they are now.
    fn footer(&mut self) {
        self.footer.branch = branch(&self.cwd);
        let limits = self.limits(&self.footer.model);
        self.footer.limit = limits.limit;
        self.footer.idle_limit = limits.idle_limit;
        let sent = self.last_sent(&self.footer.model);
        self.footer.cache = sent.and_then(|sent| sent.checked_add(limits.cache_lifetime));
        match self.store.cost(self.session) {
            Ok(cost) => self.footer.cost = cost,
            Err(error) => self.say(Update::Error(described(&error))),
        }
        match self.store.quota(self.session) {
            Ok(quota) => self.footer.quota = quota,
            Err(error) => self.say(Update::Error(described(&error))),
        }
        self.say(Update::Footer(self.footer.clone()));
    }

    /// Shows how many of the `children` work for this session.
    fn children(&mut self, children: Option<&Subagents>) {
        self.footer.children = children.map(|children| children.unfinished(self.session));
        self.footer();
    }

    /// Waits until something that runs beside the session is ready, and shows it.
    async fn heard(&mut self) {
        tokio::select! {
            biased;
            Some(listed) = self.listing.join_next() => self.listed(listed),
            Some(found) = self.reviewing.join_next() => self.say(review::update(found)),
            Some(read) = self.reading.join_next() => self.read(read),
            Some(asked) = self.asking.join_next() => self.answered(asked),
            Some(refreshed) = self.refreshes.next() => self.refreshed(refreshed),
            () = due(self.watched.as_ref().map(Watched::wait)) => self.look(),
        }
    }

    /// Shows `watched` of the agents, and nothing else of them from now on.
    fn watch(&mut self, watched: Option<Watched>) {
        self.watched = watched;
        self.look();
    }

    /// Reads again what is open of the agents.
    fn look(&mut self) {
        let Some(ref mut watched) = self.watched else {
            return;
        };
        match watched.read(&self.store, self.session) {
            Ok(Some(update)) => self.say(update),
            Ok(None) => {}
            Err(error) => {
                // It would fail again and again.
                self.watched = None;
                self.say(Update::Error(described(&error)));
            }
        }
    }

    /// Asks the `children` of this session to stop, and does not wait for it.
    fn stop_children(&self, children: Option<&Subagents>) {
        let Some(children) = children.cloned() else {
            return;
        };
        let session = self.session;
        if children.unfinished(session) == 0 {
            return self.say(Update::Notice("no agent works".to_owned()));
        }
        tokio::spawn(async move { children.stop(session).await });
    }

    /// Takes the effort the UI chose. The footer is said again: one said meanwhile had the old one.
    fn effort(&mut self, effort: Effort) {
        self.footer.effort = effort;
        self.footer();
    }

    /// Shows the stored conversation of `session`, as far as it is in its context.
    fn show(&mut self, session: &Session) -> Result<(), StoreError> {
        let history = session.history(None)?;
        self.sent = fi_runtime::requested(&history, &session.refreshed()?);
        self.refreshes.end();
        self.context = fi_runtime::context_tokens(&history);
        let entries = fi_runtime::context(&history)
            .iter()
            .map(|record| (record.created_at, record.entry.clone()))
            .collect();
        self.say(Update::Entries(entries));
        Ok(())
    }

    /// Takes the model the UI chose for the next prompt, and says what that costs. One without fast
    /// mode turns it off.
    fn model(&mut self, model: String) {
        let fast = self.footer.fast && fast_times(&model).is_some();
        self.choose(model, fast);
    }

    /// Turns fast mode on or off from the next prompt on, and says what that costs.
    fn fast(&mut self) {
        let model = self.footer.model.clone();
        if !self.footer.fast && fast_times(&model).is_none() {
            let prices = Anthropic::PRICES.iter();
            let others: Vec<&str> = prices
                .filter(|price| price.fast_times.is_some())
                .map(|price| price.model)
                .collect();
            let others = others.join(", ");
            let said = format!("{model} has no fast mode: choose one of {others} with /model");
            return self.say(Update::Notice(said));
        }
        self.choose(model, !self.footer.fast);
    }

    /// Takes `model` for the next prompt, in fast mode if `fast`, and says what that costs.
    fn choose(&mut self, model: String, fast: bool) {
        let was = std::mem::replace(&mut self.footer.fast, fast);
        let speed = match fast_times(&model) {
            Some(times) if fast => format!(" in fast mode, at {times} times the price,"),
            _ if was => " at standard speed".to_owned(),
            _ => String::new(),
        };
        let said = self.chosen(&model, &speed).map(Update::Notice);
        self.answer(said);
        self.footer.model = model;
        self.footer();
    }

    /// What is said as `model` is chosen, with its `speed`: what its cache does not hold has to be
    /// written to it, after a compaction if that is too much.
    fn chosen(&self, model: &str, speed: &str) -> Result<String, StoreError> {
        let listed = self.store.models(Anthropic::NAME)?;
        let name = listed.iter().find(|listed| listed.id == model);
        let name = name.map_or(model, |listed| &listed.name);
        let said = format!("{name}{speed} from the next prompt on");
        let Some(context) = self.context else {
            return Ok(said);
        };
        let limits = self.limits(model);
        let lifetime = limits.cache_lifetime;
        let sent = self.last_sent(model);
        let compacted = if limits.passed(context, sent, SystemTime::now()) {
            let snapshot = self.store.snapshot(self.session)?;
            let (history, children) = (&snapshot.history, &snapshot.children);
            fi_runtime::filled(snapshot.preamble(), history, children, limits.limit).compaction
        } else {
            None
        };
        let (first, tokens) = if let Some(tokens) = compacted {
            ("fi compacts the context first, then ", tokens)
        } else {
            let cached = if sent.is_some() {
                self.store.cached(
                    self.session,
                    Anthropic::NAME,
                    model,
                    self.footer.fast,
                    lifetime,
                )?
            } else {
                0
            };
            let tokens = context.saturating_sub(cached);
            if cached > 0 && tokens < 1000 {
                return Ok(format!("{said}: its cache still holds"));
            }
            ("", tokens)
        };
        let thousands = (tokens.saturating_add(500) / 1000).max(1);
        let said = format!("{said}: {first}it has to write about {thousands}k tokens to its cache");
        let price =
            self.store
                .cache_write(Anthropic::NAME, model, self.footer.fast, tokens, lifetime)?;
        Ok(match price {
            Some(price) => format!("{said}, {price}"),
            None => said,
        })
    }

    /// Shows the stored models, and asks the provider for them unless it is being asked.
    fn list_models(&mut self) {
        if self.listing.is_empty() {
            let catalog = self.beside.clone();
            self.listing.spawn(async move { catalog.models().await });
        }
        self.models(true);
    }

    /// Stores the models the provider answered with, and shows them.
    fn listed(&self, answer: Result<Listed, JoinError>) {
        let failed: Option<String> = match answer {
            Ok(Ok(models)) => {
                let stored = self.store.set_models(Anthropic::NAME, &models);
                stored.err().map(|error| described(&error))
            }
            Ok(Err(error)) => Some(described(&error)),
            Err(error) => Some(described(&error)),
        };
        if let Some(failed) = failed {
            self.say(Update::Notice(failed));
        }
        self.models(false);
    }

    /// Shows the stored models that fi can use.
    fn models(&self, loading: bool) {
        let models = self.store.models(Anthropic::NAME).map(|listed| {
            let usable = listed
                .iter()
                .filter(|model| Anthropic::usable(&model.details));
            let models = usable
                .map(|model| {
                    let [name, id, context, input, output, _] = models::row(model);
                    let current = id == self.footer.model;
                    ModelRow {
                        id,
                        name,
                        context,
                        input,
                        output,
                        current,
                    }
                })
                .collect();
            Update::Models { models, loading }
        });
        self.answer(models);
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

    /// Asks `toolbox` what changed in the files, unless that is asked already. The answer is
    /// waited for as those of the commands are.
    fn review(&mut self, toolbox: &Toolbox) {
        if self.reviewing.is_empty() {
            self.reviewing.spawn(toolbox.review());
        }
    }

    /// Asks a side question of the session, at `effort` unless a prompt runs.
    fn ask(&mut self, id: u64, text: String, effort: Option<Effort>) {
        let Some(ref updates) = self.updates else {
            return;
        };
        let snapshot = match self.store.snapshot(self.session) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let news = SideNews::Failed(described(&error));
                return self.say(Update::Side { id, news });
            }
        };
        let provider = self.asking(&self.footer.model);
        let question = side::Question {
            session: self.session,
            snapshot,
            id,
            text,
            provider,
            effort,
        };
        let (stop, stopped) = oneshot::channel();
        self.aside = Some(stop);
        self.asking
            .spawn(side::ask(question, updates.downgrade(), stopped));
    }

    /// Stores what a side question cost, and says how it ended.
    fn answered(&mut self, asked: Result<side::Asked, JoinError>) {
        let asked = match asked {
            Ok(asked) => asked,
            Err(error) => return self.say(Update::Error(described(&error))),
        };
        if let Err(error) = self
            .store
            .side_tries(asked.session, Aside::Question, &asked.tries)
        {
            self.say(Update::Error(described(&error)));
        }
        if let Some(answer) = asked.answer {
            let news = match answer {
                Ok(answer) => SideNews::Answer(answer),
                Err(error) => SideNews::Failed(described(&error)),
            };
            self.say(Update::Side { id: asked.id, news });
        }
        self.footer();
    }

    /// Stops the side question and the refresh under way, and stores what they cost.
    async fn stop_asking(&mut self) {
        self.aside = None;
        while let Some(asked) = self.asking.join_next().await {
            self.answered(asked);
        }
        if let Some(refreshed) = self.refreshes.stop().await {
            self.refreshed(refreshed);
        }
    }

    /// Says what fills the context.
    fn context(&self) {
        let limit = self.limits(&self.footer.model).limit;
        let update = self.store.snapshot(self.session).map(|snapshot| {
            let (history, children) = (&snapshot.history, &snapshot.children);
            let filled = fi_runtime::filled(snapshot.preamble(), history, children, limit);
            let rows = filled.rows.into_iter().map(|share| ContextRow {
                name: share.name,
                tokens: share.tokens,
                entries: share.entries,
            });
            Update::Context {
                rows: rows.collect(),
                compaction: filled.compaction,
            }
        });
        self.answer(update);
    }

    /// Reads the results for their tables, off this thread, unless that is being done already.
    fn tables(&mut self) {
        if !self.reading.is_empty() {
            return;
        }
        match self.store.snapshot(self.session) {
            Ok(snapshot) => {
                self.reading.spawn_blocking(move || {
                    fi_runtime::tables(&snapshot.history, &snapshot.directory)
                });
            }
            Err(error) => self.say(Update::Error(described(&error))),
        }
    }

    /// Shows the tables that were read.
    fn read(&self, read: Result<Read, JoinError>) {
        let update = match read {
            Ok(Ok(found)) if found.is_empty() => {
                Update::Notice("no result of nu is a table".to_owned())
            }
            Ok(Ok(found)) => Update::Tables(found.into_iter().map(table).collect()),
            Ok(Err(error)) => Update::Error(described(&error)),
            Err(error) => Update::Error(described(&error)),
        };
        self.say(update);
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

    /// Says why a prompt stopped, when the model was not done.
    fn stopped(&mut self, outcome: Outcome) {
        if outcome == Outcome::Refusal {
            // The same request would only be declined again.
            self.refreshes.end();
        }
        if let Some((_, why)) = crate::why(outcome) {
            self.say(Update::Notice(why.to_owned()));
        }
    }

    fn event(&mut self, event: Event, queue: &Queue, shell: &Shell) {
        match event {
            // What a request is sent after.
            Event::Sent(_) | Event::Report(_) | Event::Ran(_) => self.next.at = SystemTime::now(),
            Event::Compacted { .. } => {
                self.context = None;
                self.sent.clear();
                self.next.at = SystemTime::now();
            }
            // The request of this response was sent after what was stored before it.
            Event::Usage(usage) => {
                self.context = Some(usage.context());
                self.next.fast = usage.fast;
                self.sent.push(self.next.clone());
                self.refreshes.answered();
                self.next.at = SystemTime::now();
            }
            Event::Slowed { .. } => self.footer.fast = false,
            Event::Text(_)
            | Event::Call(_)
            | Event::Thinking(_)
            | Event::Retry { .. }
            | Event::CacheMiss { .. }
            | Event::Fallback { .. }
            | Event::Refused { .. } => {}
        }
        let sent = matches!(event, Event::Sent(_));
        // A command may have changed the branch, a response has a cost, and both a response and a
        // compaction change what the cache holds. The footer says whether fast mode is on.
        let changed = matches!(
            event,
            Event::Ran(_) | Event::Usage(_) | Event::Compacted { .. } | Event::Slowed { .. }
        );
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

struct App {
    place: Place,
    provider: Anthropic,
    /// The configured model, which a new session has.
    model: String,
    session: Session,
    toolbox: Arc<Toolbox>,
    /// That of `session`, on its current branch.
    queue: Arc<Queue>,
    children: Option<Subagents>,
    /// Whether the report of a child starts a prompt: the last one was done. Else it goes with the
    /// next message, so that what was stopped stays so, and a look at a session costs nothing.
    wakes: bool,
    shell: Shell,
    link: Link,
    commands: UnboundedReceiver<Command>,
    /// `true` once a signal asks fi to stop.
    signalled: watch::Receiver<bool>,
}

/// Runs the UI until the user quits or a signal asks to stop, then says how to go on.
pub(crate) async fn run(start: Interactive) -> Result<ExitCode, FiError> {
    let store = open_store(&start.place.data)?;
    let loaded = start.loaded.as_ref();
    let said = loaded.and_then(|new| told(new, &start.place.cwd, &start.place.extensions));
    let (signal, signalled) = watch::channel(false);
    // Before the UI takes the terminal, so that a `kill` meanwhile gives it back.
    tokio::spawn(interrupt(stops(true).map_err(FiError::Signals)?, signal));
    let (updates, shown) = mpsc::unbounded_channel();
    let (asked, commands) = mpsc::unbounded_channel();
    // It blocks, and has a runtime of its own.
    let ui = task::spawn_blocking(move || fi_tui::run(shown, asked));
    let mut app = App {
        link: Link::new(
            updates,
            store,
            &start.place.cwd,
            start.session.id(),
            &start.provider,
            start.limits,
            start.effort,
        ),
        children: start.place.subagents.clone(),
        wakes: false,
        place: start.place,
        provider: start.provider,
        model: start.model,
        session: start.session,
        toolbox: Arc::new(start.toolbox),
        queue: Arc::default(),
        shell: Shell::default(),
        commands,
        signalled: signalled.clone(),
    };
    let said = said.into_iter().chain(start.left);
    let served = app.serve(said, start.go_on).await;
    let id: i64 = app.session.id();
    // Ends the UI, before an error is written: it would be lost on the screen of the UI.
    app.link.updates = None;
    app.link.stop_asking().await;
    app.shell.close().await;
    if let Some(ref children) = app.children {
        children.close().await;
    }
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

/// Waits until one more, or one less, of the `children` works.
async fn changed(children: &mut Option<Subagents>) {
    match *children {
        Some(ref mut children) => children.changed().await,
        None => future::pending().await,
    }
}

/// Waits for a signal that asks fi to stop.
async fn stopped(signalled: &mut watch::Receiver<bool>) {
    // The sender lives as long as fi.
    drop(signalled.wait_for(|stop| *stop).await);
}

impl App {
    /// Shows the session, then does what the UI asks for until it ends.
    async fn serve(
        &mut self,
        said: impl Iterator<Item = String>,
        go_on: bool,
    ) -> Result<(), FiError> {
        self.link.show(&self.session)?;
        for said in said {
            self.link.say(Update::Notice(said));
        }
        self.adopt_children().await?;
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
            let wait = self.link.refresh_wait();
            let command = tokio::select! {
                biased;
                () = stopped(&mut self.signalled) => return Ok(()),
                ran = self.shell.ended() => {
                    self.link.ran(ran);
                    continue;
                }
                () = self.link.heard() => continue,
                () = due(wait) => {
                    self.link.refresh();
                    continue;
                }
                () = changed(&mut self.children) => {
                    self.link.children(self.children.as_ref());
                    continue;
                }
                () = self.queue.woken(), if self.wakes => {
                    if self.work(None).await == Flow::End {
                        return Ok(());
                    }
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
                Some(Command::Fast) => self.link.fast(),
                Some(Command::Compact) => self.compact(),
                Some(Command::New) => self.new_session().await,
                Some(Command::Sessions) => self.link.answer(self.sessions()),
                Some(Command::Resume(id)) => self.resume(id).await,
                Some(Command::Models) => self.link.list_models(),
                Some(Command::Model(model)) => self.link.model(model),
                Some(Command::Tree) => self.link.answer(tree(&self.session)),
                Some(Command::Review) => self.link.review(&self.toolbox),
                Some(Command::Side { id, question }) => {
                    let effort = self.link.footer.effort;
                    self.link.ask(id, question, Some(effort));
                }
                Some(Command::StopSide) => self.link.aside = None,
                Some(Command::StopChildren) => {
                    self.link.stop_children(self.children.as_ref());
                }
                Some(Command::Agents) => self.link.watch(Some(Watched::list())),
                Some(Command::Log(id)) => self.link.watch(Some(Watched::log(id))),
                Some(Command::LeaveAgents) => self.link.watch(None),
                Some(Command::Context) => self.link.context(),
                Some(Command::Tables) => self.link.tables(),
                Some(Command::Branch(to)) => {
                    if let Err(error) = self.branch(to).await {
                        self.link.say(Update::Error(described(&error)));
                    }
                }
                Some(Command::Quit) | None => return Ok(()),
            }
        }
    }

    /// Gives the session a queue of its own, which gets what its children did and will do, as far as
    /// its current branch knows of them, and shows how many work.
    async fn adopt_children(&mut self) -> Result<(), StoreError> {
        self.wakes = false;
        self.queue = Arc::new(Queue::returning());
        if let Some(ref children) = self.children {
            let queue = Arc::clone(&self.queue);
            children.root(self.session.id(), queue).await?;
        }
        self.link.children(self.children.as_ref());
        Ok(())
    }

    /// Keeps a message until it is sent, which is at once unless a command runs.
    fn say(&mut self, when: When, text: String) {
        self.shell.say(when, text);
        self.link.waiting(&self.queue, &self.shell);
    }

    /// Answers `message`, or goes on without one, while taking what the UI asks for.
    async fn work(&mut self, message: Option<Message>) -> Flow {
        // A model or a speed chosen since the last prompt counts from this one on.
        self.provider.set_model(self.link.footer.model.clone());
        self.provider.set_fast(self.link.footer.fast);
        let Self {
            ref place,
            ref provider,
            model: _,
            ref mut session,
            ref toolbox,
            ref queue,
            ref mut children,
            ref mut wakes,
            ref mut shell,
            ref mut link,
            ref mut commands,
            ref mut signalled,
        } = *self;
        // As `-c` does: the effort, and results for calls that a failed prompt left without one. A
        // session that is interrupted had this already.
        if (message.is_some() || std::mem::take(wakes))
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
        link.start(provider.model());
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
        let limits = link.limits(provider.model());
        let mut flow = Flow::Continue;
        let ended = {
            let answer = fi_runtime::prompt(provider, &tools, session, message, limits, user);
            tokio::pin!(answer);
            loop {
                while let Some((when, message)) = shell.next(toolbox) {
                    queue.push(when, message);
                    link.waiting(queue, shell);
                }
                let wait = link.refresh_wait();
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
                    () = link.heard() => {}
                    () = due(wait), if flow == Flow::Continue => link.refresh(),
                    () = changed(children) => link.children(children.as_ref()),
                    command = commands.recv(), if flow == Flow::Continue => {
                        let work = Work { toolbox, queue, children: children.as_ref(), cancel: &cancel };
                        flow = asked_while_working(command, link, shell, &work);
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
        *wakes = matches!(ended, Ok(Outcome::Done));
        if *wakes {
            link.say(Update::Finished);
        }
        link.say(Update::Working(false));
        match ended {
            Ok(outcome) => link.stopped(outcome),
            Err(error) => link.say(Update::Error(described(&error))),
        }
        // Once answered, what waits for a command is still sent after it.
        link.take_back(queue, shell, !*wakes);
        shell.give_back(unstored);
        link.footer();
        flow
    }

    /// Compacts the session now.
    fn compact(&mut self) {
        let (events, mut happened) = mpsc::unbounded_channel();
        let limits = self.link.limits(&self.link.footer.model);
        let compacted = fi_runtime::compact(&mut self.session, &self.toolbox, limits, &events);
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
        match self.fresh().await {
            Ok((place, next)) => {
                self.place = place;
                self.enter(next).await;
            }
            Err(error) => self.link.say(Update::Error(described(&error))),
        }
    }

    /// Opens session `id`. Unlike `fi -s`, it sends nothing by itself: a look at a session costs
    /// nothing. The current one stays if that fails.
    async fn resume(&mut self, id: i64) {
        match self.stored(id).await {
            Ok((place, next)) => {
                self.place = place;
                self.enter(next).await;
            }
            Err(error) => self.link.say(Update::Error(described(&error))),
        }
    }

    /// Leaves the current session for `next`, which works where `place` is.
    async fn enter(&mut self, next: Next) {
        let Next {
            session,
            toolbox,
            kept,
            said,
        } = next;
        let held = self.shell.unhold();
        if !held.is_empty() {
            self.link.say(Update::Restore(held.join("\n\n")));
        }
        self.shell.close().await;
        self.link.waiting(&self.queue, &self.shell);
        // What was asked of the session that is left is not shown in the next one.
        self.link.reviewing = JoinSet::new();
        self.link.reading = JoinSet::new();
        self.link.stop_asking().await;
        self.link.say(Update::SideForgotten);
        self.link.footer.model = kept.model;
        self.link.footer.effort = kept.effort;
        // Never kept: a session that is opened does not cost more unnoticed.
        self.link.footer.fast = false;
        self.link.footer.directory = in_home(&self.place.cwd);
        self.link.cwd.clone_from(&self.place.cwd);
        self.link.session = session.id();
        self.session = session;
        self.toolbox = Arc::new(toolbox);
        match self.link.show(&self.session) {
            Ok(()) => {
                let number = format!("session {}", self.session.id());
                for notice in std::iter::once(number).chain(said) {
                    self.link.say(Update::Notice(notice));
                }
            }
            Err(error) => self.link.say(Update::Error(described(&error))),
        }
        if let Err(error) = self.adopt_children().await {
            self.link.say(Update::Error(described(&error)));
        }
    }

    /// A new session, and where it works.
    async fn fresh(&self) -> Result<(Place, Next), FiError> {
        // The tools there are now: the current session may have older ones.
        let mcp::Listed { specs, left } = mcp::tools(self.place.mcp.as_ref(), None).await;
        let mut said: Vec<String> = left;
        let place = Place {
            trust: self.place.trust.clone(),
            ..self.place.moved(self.place.cwd.clone(), specs)?
        };
        let loaded: Trust;
        let trust: &Trust = if let Some(ref trust) = place.trust {
            trust
        } else {
            loaded = load_trust(&place, &mut said)?;
            &loaded
        };
        let store = crate::open_store(&place.data)?;
        let effort = self.link.footer.effort;
        let workspace = place.workspace();
        let (session, new) = place.start(store, &workspace, trust, effort, None).await?;
        said.extend(told(&new, &place.cwd, &place.extensions));
        said.extend(new.left.iter().map(crate::left_out));
        let toolbox = place.toolbox(&session, workspace, false)?;
        let next = Next {
            session,
            toolbox,
            kept: Kept {
                model: self.model.clone(),
                effort,
            },
            said,
        };
        Ok((place, next))
    }

    /// The stored session `id`, made ready as `fi -s` does, and where it works.
    async fn stored(&self, id: i64) -> Result<(Place, Next), FiError> {
        let mut session = crate::open_store(&self.place.data)?.resume(id)?;
        let cwd = crate::directory(&session)?;
        let mcp::Listed { specs, left } =
            mcp::tools(self.place.mcp.as_ref(), mcp::stored(&session)).await;
        let mut said: Vec<String> = left;
        let place = self.place.moved(cwd, specs)?;
        let workspace = place.workspace();
        let adoption = if session.is_foreign() {
            let trust = load_trust(&place, &mut said)?;
            let (adoption, new) = place.adoption(&trust).await?;
            said.extend(told(&new, &place.cwd, &place.extensions));
            said.extend(new.left.iter().map(crate::left_out));
            Some(adoption)
        } else {
            None
        };
        let otherwise = Kept {
            model: self.model.clone(),
            effort: self.link.footer.effort,
        };
        let kept = kept(&session, None, otherwise)?;
        let toolbox = place.toolbox(&session, workspace, true)?;
        let stored = Stored {
            adoption,
            from: None,
            effort: None,
            asked_next: true,
        };
        if carry_on(&place, &mut session, &toolbox, stored).await? {
            said.push("its last prompt has no answer yet: send a message to go on".to_owned());
        }
        let next = Next {
            session,
            toolbox,
            kept,
            said,
        };
        Ok((place, next))
    }

    /// The sessions, as the UI lists them.
    fn sessions(&self) -> Result<Update, StoreError> {
        let project: i64 = self.session.project()?;
        let current: i64 = self.session.id();
        let sessions = self.link.store.sessions()?.into_iter();
        let rows = sessions.map(|session| SessionRow {
            id: session.id,
            title: session.title,
            project: session.project_name,
            used: session.last_active_at,
            here: session.project == project,
            current: session.id == current,
        });
        Ok(Update::Sessions(rows.collect()))
    }

    /// Goes back to after entry `to`, or to before the first one. The files and the shell stay.
    async fn branch(&mut self, to: Option<i64>) -> Result<(), StoreError> {
        self.session.branch(to)?;
        self.toolbox.restore(&self.session.context()?);
        self.link.show(&self.session)?;
        let notice = "files and shell are as they were".to_owned();
        self.link.say(Update::Notice(notice));
        self.adopt_children().await
    }
}

/// A session that is ready to take the place of the current one.
struct Next {
    session: Session,
    toolbox: Toolbox,
    kept: Kept,
    /// What there is to say of it.
    said: Vec<String>,
}

/// A table of a result, as the UI shows it.
fn table(found: Found) -> TableData {
    let rows = found.table.rows.into_iter().map(|row| {
        let cells = row.into_iter().map(|cell| {
            cell.map(|cell| TableCell {
                text: cell.text,
                order: cell.order,
            })
        });
        cells.collect()
    });
    TableData {
        command: found.command,
        columns: found.table.columns,
        rows: rows.collect(),
    }
}

/// The entries of `session` on all its branches, as the UI shows them.
fn tree(session: &Session) -> Result<Update, StoreError> {
    let records = session.entries()?.into_iter();
    let entries = records.map(|record| TreeEntry {
        id: record.id,
        parent: record.parent,
        entry: record.entry,
    });
    Ok(Update::Tree {
        entries: entries.collect(),
        head: session.head()?,
    })
}

/// What `trust.json` says of the directory of `place`, for a UI that did not start a session there.
/// The user cannot be asked any more, so what would be asked is added to `said`, as without a
/// terminal.
fn load_trust(place: &Place, said: &mut Vec<String>) -> Result<Trust, FiError> {
    let path = place.user.join(trust::FILE);
    let home = config::home();
    let mut trust: Trust = trust::load(&path, home.as_deref())?;
    let skills = crate::skill_places(&place.user);
    if let Some(undecided) = fi_runtime::undecided(&place.cwd, &skills, &trust) {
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

/// What a prompt that runs works with.
struct Work<'a> {
    toolbox: &'a Toolbox,
    queue: &'a Queue,
    children: Option<&'a Subagents>,
    cancel: &'a watch::Sender<bool>,
}

/// Does what the UI asks for while fi works.
fn asked_while_working(
    command: Option<Command>,
    link: &mut Link,
    shell: &mut Shell,
    work: &Work<'_>,
) -> Flow {
    let Work {
        toolbox,
        queue,
        children,
        cancel,
    } = *work;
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
        Some(Command::Fast) => link.fast(),
        Some(Command::Models) => link.list_models(),
        Some(Command::Model(model)) => link.model(model),
        Some(Command::Review) => link.review(toolbox),
        Some(Command::Side { id, question }) => link.ask(id, question, None),
        Some(Command::StopSide) => link.aside = None,
        Some(Command::StopChildren) => link.stop_children(children),
        Some(Command::Agents) => link.watch(Some(Watched::list())),
        Some(Command::Log(id)) => link.watch(Some(Watched::log(id))),
        Some(Command::LeaveAgents) => link.watch(None),
        Some(Command::Context) => link.context(),
        Some(Command::Tables) => link.tables(),
        Some(
            Command::Compact
            | Command::New
            | Command::Sessions
            | Command::Resume(_)
            | Command::Tree
            | Command::Branch(_),
        ) => link.say(Update::Notice(BUSY.to_owned())),
        Some(Command::Quit) | None => {
            cancel.send_replace(true);
            // The call of the model may wait for the shell.
            shell.cancel();
            return Flow::End;
        }
    }
    Flow::Continue
}

/// `dir` as the footer shows it: from `~` when it is in the home directory.
fn in_home(dir: &Path) -> String {
    let inside_home = config::home().and_then(|home| dir.strip_prefix(home).ok());
    match inside_home {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => dir.display().to_string(),
    }
}

/// What a new session in `cwd` loaded, one line for each kind. None when that is nothing.
fn told(loaded: &Loaded, cwd: &Path, extensions: &Extensions) -> Option<String> {
    let context = loaded.context.iter().map(|file| {
        file.strip_prefix(cwd)
            .map_or_else(|_| in_home(file), |file| file.display().to_string())
    });
    let extensions = extensions.0.iter().map(|one| one.name.to_owned());
    let lines: Vec<String> = [
        ("context", context.collect()),
        ("skills", loaded.skills.clone()),
        ("extensions", extensions.collect::<Vec<String>>()),
    ]
    .into_iter()
    .filter(|line| !line.1.is_empty())
    .map(|(kind, names)| format!("{kind}: {}", names.join(", ")))
    .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// How many times its price `model` costs in fast mode, if it has that.
fn fast_times(model: &str) -> Option<u64> {
    let mut prices = Anthropic::PRICES.iter();
    prices.find(|price| price.model == model)?.fast_times
}

/// The footer of a UI that starts in `cwd`.
fn footer(cwd: &Path, model: String, effort: Effort, limits: Limits, subscription: bool) -> Footer {
    Footer {
        directory: in_home(cwd),
        // Read each time it is shown.
        branch: None,
        model,
        effort,
        fast: false,
        limit: limits.limit,
        idle_limit: limits.idle_limit,
        // These three are read each time it is shown.
        cost: Cost::default(),
        quota: None,
        cache: None,
        subscription,
        children: None,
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
    use std::{
        collections::HashMap,
        fs, iter,
        path::Path,
        time::{Duration, SystemTime},
    };

    use fi_anthropic::{Anthropic, CacheLifetime, Login};
    use fi_core::{
        Content, Effort, Entry, Journal as _, Origin, Outcome, Provider as _, Stop, Tries, Usage,
    };
    use fi_extension::{Extension, Extensions};
    use fi_runtime::{Limits, Loaded, Sent};
    use fi_store::{Places, Session, Store};
    use fi_tui::Update;
    use serde_json::value::RawValue;
    use tempfile::TempDir;
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    use super::{Link, Refreshed, Watched, branch, files, told};

    /// A session with one answered prompt, whose cache is about to be lost.
    struct Idle {
        /// Removed when dropped.
        _directory: TempDir,
        session: Session,
        link: Link,
        shown: UnboundedReceiver<Update>,
    }

    impl Idle {
        fn new() -> Self {
            let directory = TempDir::new().unwrap();
            let open = || Store::open(directory.path()).unwrap();
            // Without a login a request fails before it is sent.
            let provider = Anthropic::from_login(Login::at(directory.path()), "m")
                .unwrap()
                .with_cache(CacheLifetime::FiveMinutes);
            let mut session = open()
                .create(directory.path(), "system", &[], &Places::default())
                .unwrap();
            let prompt = Entry::User(vec![Content::Text("go".to_owned())]);
            let answer = Entry::Assistant {
                origin: Origin {
                    provider: provider.id(),
                    model: "m".to_owned(),
                },
                parts: Vec::new(),
                native: RawValue::from_string("[]".to_owned()).unwrap(),
                usage: Usage::default(),
            };
            session.append(&prompt).unwrap();
            session.append(&answer).unwrap();
            let limits = Limits {
                turns: 1,
                limit: 150_000,
                idle_limit: 75_000,
                cache_lifetime: provider.cache().duration(),
            };
            let (updates, shown) = mpsc::unbounded_channel();
            let mut link = Link::new(
                updates,
                open(),
                directory.path(),
                session.id(),
                &provider,
                limits,
                Effort::High,
            );
            link.sent.push(Sent {
                model: "m".to_owned(),
                effort: Some(Effort::High),
                fast: false,
                at: SystemTime::now() - Duration::from_secs(286),
            });
            link.refreshes.answered();
            Self {
                _directory: directory,
                session,
                link,
                shown,
            }
        }
    }

    #[test]
    fn the_agents_are_read_again_only_after_a_while() {
        let mut idle = Idle::new();
        let list = Watched::list();
        assert_eq!(list.wait(), Duration::ZERO);
        idle.link.watch(Some(list));
        assert!(matches!(idle.shown.try_recv(), Ok(Update::Agents(_))));
        let wait = idle.link.watched.as_ref().map(Watched::wait);
        assert!(wait.unwrap() > Duration::from_millis(500));
    }

    #[test]
    fn a_refresh_starts_the_lifetime_of_the_cache_anew() {
        let mut idle = Idle::new();
        let tries = Tries::default();
        let mut running = tries.start(idle.link.beside.id(), true, "m", None);
        running.record.ended = Ok(Stop::Length);
        drop(running);
        let snapshot = idle.link.store.snapshot(idle.link.session).unwrap();
        let by = snapshot.history.last().unwrap().id;
        idle.link.refreshed(Ok(Refreshed {
            by,
            before: idle.link.sent[0].at,
            tries: tries.into_vec(),
        }));
        assert!(idle.link.refresh_wait().unwrap() > Duration::from_mins(4));
        assert!(idle.session.refreshed().unwrap().contains_key(&by));

        // It is not due. One under way would leave no wait.
        idle.link.refresh();
        assert!(idle.link.refresh_wait().is_some());
    }

    #[tokio::test]
    async fn after_a_refresh_that_failed_the_cache_is_left_to_expire() {
        let mut idle = Idle::new();
        assert_eq!(idle.link.refresh_wait(), Some(Duration::ZERO));
        idle.link.refresh();
        let refreshed = idle.link.refreshes.next().await.unwrap();
        idle.link.refreshed(refreshed);
        assert_eq!(idle.link.refresh_wait(), None);
        assert_eq!(idle.session.refreshed().unwrap(), HashMap::new());
    }

    #[tokio::test]
    async fn a_refresh_under_way_is_stopped_and_returned() {
        let mut idle = Idle::new();
        idle.link.refresh();
        let stopped = idle.link.refreshes.stop().await.unwrap().unwrap();
        assert_eq!(stopped.at(), None);
    }

    #[test]
    fn the_cache_of_a_declined_prompt_is_not_refreshed() {
        let mut idle = Idle::new();
        idle.link.stopped(Outcome::Length);
        assert_eq!(idle.link.refresh_wait(), Some(Duration::ZERO));
        idle.link.stopped(Outcome::Refusal);
        assert_eq!(idle.link.refresh_wait(), None);
        for said in ["output limit", "declined"] {
            let Ok(Update::Notice(notice)) = idle.shown.try_recv() else {
                panic!("nothing is said");
            };
            assert!(notice.contains(said), "{notice}");
        }
    }

    #[test]
    fn fast_mode_is_for_the_models_that_have_it() {
        let mut idle = Idle::new();
        let mut said = || {
            let updates = iter::from_fn(|| idle.shown.try_recv().ok());
            let notices = updates.filter_map(|update| {
                if let Update::Notice(notice) = update {
                    Some(notice)
                } else {
                    None
                }
            });
            notices.collect::<Vec<String>>().join("\n")
        };
        let link = &mut idle.link;
        link.fast();
        assert!(!link.footer.fast);
        assert_eq!(
            said(),
            "m has no fast mode: choose one of claude-fable-5-2, claude-mythos-5-2, \
             claude-opus-5-5 with /model"
        );
        link.model("claude-opus-5-5".to_owned());
        assert!(!link.footer.fast);
        assert_eq!(said(), "claude-opus-5-5 from the next prompt on");
        link.fast();
        assert!(link.footer.fast);
        assert_eq!(
            said(),
            "claude-opus-5-5 in fast mode, at 2 times the price, from the next prompt on"
        );
        // One that has it too keeps it, and one without it does not.
        link.model("claude-fable-5-2".to_owned());
        assert!(link.footer.fast);
        said();
        link.model("m".to_owned());
        assert!(!link.footer.fast);
        assert_eq!(said(), "m at standard speed from the next prompt on");
        link.model("claude-opus-5-5".to_owned());
        assert!(!link.footer.fast);
    }

    #[test]
    fn what_was_loaded_is_said_by_kind_without_the_empty_ones() {
        let cwd = Path::new("/work/app");
        let none = Extensions::default();
        assert_eq!(told(&Loaded::default(), cwd, &none), None);
        let mut new = Loaded {
            context: vec!["/etc/fi/AGENTS.md".into(), "/work/app/AGENTS.md".into()],
            ..Loaded::default()
        };
        let context = "context: /etc/fi/AGENTS.md, AGENTS.md";
        assert_eq!(told(&new, cwd, &none).as_deref(), Some(context));
        new.skills = vec!["a".to_owned(), "b".to_owned()];
        let rtk = Extensions(vec![Extension {
            name: "rtk",
            ..Extension::default()
        }]);
        assert_eq!(
            told(&new, cwd, &rtk),
            Some(format!("{context}\nskills: a, b\nextensions: rtk"))
        );
    }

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
