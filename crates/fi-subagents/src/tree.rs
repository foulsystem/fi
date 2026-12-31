// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The one task that owns every child, whatever its level.
//!
//! The tree is only the parent of each: to stop a session is to walk the others up to it. There is
//! one owner, so there is no lock, and the tool asks it over a channel.

use std::{collections::HashMap, future, iter, mem, sync::Arc};

use fi_core::{Content, Effect, Ended, Report, ToolOutput};
use fi_extension::{Extension, Tool, ToolCall};
use fi_runtime::{Message, Queue, User, When};
use fi_store::{Store, StoreError};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::{self, JoinError, JoinSet},
};

use crate::{
    contract::{Agent, Child, New, Open, Opened, Refused},
    tool::{self, Delegate, Start},
};

#[cfg(test)]
mod tests;

/// How many children of one root may be unfinished at once, at all levels together. One that waits
/// for its own counts too, so this also ends a chain of sessions that only delegate.
const UNFINISHED: usize = 16;

/// How many children are unfinished below each session that no call started, at all levels together.
type Counts = HashMap<i64, usize>;

/// The children of the sessions of this process. A clone is the same.
#[derive(Debug, Clone)]
pub struct Subagents {
    asks: mpsc::UnboundedSender<Request>,
    unfinished: watch::Receiver<Counts>,
}

/// What [`Subagents`] asks.
#[derive(Debug)]
enum Request {
    Root {
        session: i64,
        queue: Arc<Queue>,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Delegate {
        session: i64,
        asked: Delegate,
        reply: oneshot::Sender<Result<String, Refused>>,
    },
    Stop {
        /// All when it is none.
        session: Option<i64>,
        reply: oneshot::Sender<()>,
    },
}

/// Runs the children once [`Runner::run`] is called. It is made before the [`Agent`], whose sessions
/// have the tool too.
#[derive(Debug)]
pub struct Runner {
    asked: mpsc::UnboundedReceiver<Request>,
    unfinished: watch::Sender<Counts>,
}

impl Subagents {
    /// No child yet, and what runs them.
    #[must_use]
    pub fn new() -> (Self, Runner) {
        let (asks, asked) = mpsc::unbounded_channel();
        let (counts, unfinished) = watch::channel(Counts::new());
        let runner = Runner {
            asked,
            unfinished: counts,
        };
        (Self { asks, unfinished }, runner)
    }

    /// The extension that gives a session the tool `delegate`.
    ///
    /// # Errors
    ///
    /// When its schema cannot be written as JSON.
    pub fn extension(&self) -> Result<Extension, serde_json::Error> {
        let subagents = self.clone();
        let run = move |call| {
            let subagents = subagents.clone();
            async move { output(subagents.delegate(call).await) }
        };
        Ok(Extension {
            name: "subagents",
            tools: vec![Tool::new(tool::spec()?, run)],
            ..Extension::default()
        })
    }

    /// Lets `session`, which no call started, have children: their reports go to `queue`, and first
    /// those it was not told of when it was last in use. Those that still work are waited for.
    ///
    /// # Errors
    ///
    /// When these cannot be read.
    pub async fn root(&self, session: i64, queue: Arc<Queue>) -> Result<(), StoreError> {
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Request::Root {
            session,
            queue,
            reply,
        }));
        answer.await.unwrap_or(Ok(()))
    }

    /// Stops `session` if it is a child, and all those below it. Returns once none works.
    pub async fn stop(&self, session: i64) {
        self.stopped(Some(session)).await;
    }

    /// Stops every child, of whichever session. Returns once none works.
    pub async fn close(&self) {
        self.stopped(None).await;
    }

    async fn stopped(&self, session: Option<i64>) {
        let (reply, stopped) = oneshot::channel();
        drop(self.asks.send(Request::Stop { session, reply }));
        // An error is that of a runner that is gone, and its children with it.
        drop(stopped.await);
    }

    /// How many sessions work below `root`, which no call started, or wait for others that do.
    #[must_use]
    pub fn unfinished(&self, root: i64) -> usize {
        self.unfinished.borrow().get(&root).copied().unwrap_or(0)
    }

    /// Waits until one more, or one less, is unfinished than at the last call.
    pub async fn changed(&mut self) {
        if self.unfinished.changed().await.is_err() {
            // The runner is gone.
            future::pending::<()>().await;
        }
    }

    /// The prompt that calls waits for this, so it does not heed the cancel: the answer comes at
    /// once, and a child that has just started is stopped with the others.
    async fn delegate(&self, call: ToolCall) -> Result<String, Refused> {
        let asked = tool::parse(&call.call)?;
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Request::Delegate {
            session: call.session,
            asked,
            reply,
        }));
        answer
            .await
            .unwrap_or_else(|_| Err(Refused("no session can be started any more".to_owned())))
    }
}

fn output(answer: Result<String, Refused>) -> ToolOutput {
    let (text, effect) = match answer {
        Ok(text) => (text, Effect::Ran),
        Err(Refused(why)) => (why, Effect::Refused),
    };
    ToolOutput {
        content: vec![Content::Text(text)],
        failed: effect == Effect::Refused,
        effect,
    }
}

impl Runner {
    /// Runs the children of `agent`, whose sessions are in `store`, until every [`Subagents`] is gone.
    pub async fn run(self, store: Store, agent: impl Agent + 'static) {
        let Self {
            asked: mut requests,
            unfinished,
        } = self;
        let mut tree = Tree {
            store,
            agent: Arc::new(agent),
            roots: HashMap::new(),
            nodes: HashMap::new(),
            working: JoinSet::new(),
            tasks: HashMap::new(),
            stops: Vec::new(),
        };
        loop {
            tokio::select! {
                request = requests.recv() => match request {
                    Some(request) => tree.serve(request).await,
                    None => return,
                },
                Some(joined) = tree.working.join_next_with_id() => tree.returned(joined),
            }
            tree.tell_stopped();
            unfinished.send_if_modified(|counts| {
                let now = tree.counts();
                let changed = *counts != now;
                *counts = now;
                changed
            });
        }
    }
}

/// A child whose work ended, and how.
type Returned = (Box<dyn Child>, Ended);

/// A child that is not finished.
#[derive(Debug)]
struct Node {
    parent: i64,
    queue: Arc<Queue>,
    cancel: watch::Sender<bool>,
    /// How its work ended, while children of its own still have to stop. It is kept open for a
    /// message that came too late for its work.
    ended: Option<(Option<Box<dyn Child>>, Ended)>,
}

struct Tree<A> {
    store: Store,
    agent: Arc<A>,
    /// The queue of each session that no call started.
    roots: HashMap<i64, Arc<Queue>>,
    nodes: HashMap<i64, Node>,
    working: JoinSet<Returned>,
    /// The session of each task of `working`.
    tasks: HashMap<task::Id, i64>,
    /// Who waits until nothing works at or below a session.
    stops: Vec<(Option<i64>, oneshot::Sender<()>)>,
}

impl<A: Agent + 'static> Tree<A> {
    async fn serve(&mut self, request: Request) {
        // The one that asked may be gone.
        match request {
            Request::Root {
                session,
                queue,
                reply,
            } => {
                let owed = self.store.owed(session).map(|reports| {
                    queue.owe(reports);
                    let working = self.nodes.values().filter(|node| node.parent == session);
                    working.for_each(|_| queue.child_works());
                    self.roots.insert(session, queue);
                });
                drop(reply.send(owed));
            }
            Request::Delegate {
                session,
                asked,
                reply,
            } => {
                let answer = match asked {
                    Delegate::Start(start) => self.start(session, start).await,
                    Delegate::Send { session: to, task } => self.send(session, to, task).await,
                };
                drop(reply.send(answer));
            }
            Request::Stop { session, reply } => {
                self.cancel(session);
                self.stops.push((session, reply));
            }
        }
    }

    async fn start(&mut self, parent: i64, start: Start) -> Result<String, Refused> {
        let queue = self.place(parent)?;
        let caller = self.store.caller(parent)?;
        let cwd = start
            .cwd
            .map_or(caller.cwd.clone(), |cwd| caller.cwd.join(cwd));
        let cwd = match cwd.canonicalize() {
            Ok(cwd) if cwd.is_dir() => cwd,
            Ok(_) => return Err(Refused(format!("{} is not a directory", cwd.display()))),
            Err(error) => return Err(Refused(format!("{}: {error}", cwd.display()))),
        };
        let new = New {
            parent,
            call: caller.entry,
            cwd: cwd.clone(),
            model: start.model,
            effort: start.effort,
        };
        let Opened { child, notes } = self.open(Open::New(new)).await?;
        let id = child.session();
        let message = format!("{}\n\n{}", start.task, tool::REPORT);
        self.add(id, parent, &queue, Queue::default());
        self.work(id, child, message.into());
        let started = format!("session {id} started in {}", cwd.display());
        Ok(iter::once(started)
            .chain(notes)
            .collect::<Vec<_>>()
            .join("\n"))
    }

    async fn send(&mut self, parent: i64, id: i64, task: String) -> Result<String, Refused> {
        let not_its_own = || Refused(format!("session {id} is none that this one started"));
        if let Some(node) = self.nodes.get(&id) {
            if node.parent != parent {
                return Err(not_its_own());
            }
            if *node.cancel.borrow() {
                return Err(Refused(format!("session {id} is being stopped")));
            }
            if let Some((None, _)) = node.ended {
                return Err(Refused(format!(
                    "session {id} crashed: wait for its report"
                )));
            }
            node.queue.push(When::Now, task.into());
            return Ok(format!("sent to session {id}, which still works"));
        }
        let children = self.store.children(parent)?;
        if !children.iter().any(|child| child.id == id) {
            return Err(not_its_own());
        }
        let queue = self.place(parent)?;
        let Opened { child, notes } = self.open(Open::Stored(id)).await?;
        let own = Queue::default();
        own.owe(self.store.owed(id)?);
        self.add(id, parent, &queue, own);
        self.work(id, child, task.into());
        let sent = format!("session {id} goes on");
        Ok(iter::once(sent).chain(notes).collect::<Vec<_>>().join("\n"))
    }

    /// Opens a child in a task of its own, so that a panic there refuses one call and no more.
    fn open(&self, open: Open) -> impl Future<Output = Result<Opened, Refused>> + use<A> {
        let agent = Arc::clone(&self.agent);
        let opened = task::spawn(async move { agent.open(open).await });
        async {
            let crashed = |_| Err(Refused("it crashed as it was opened".to_owned()));
            opened.await.unwrap_or_else(crashed)
        }
    }

    /// The queue of `parent`, when it may have one more child.
    fn place(&self, parent: i64) -> Result<Arc<Queue>, Refused> {
        let queue = match self.nodes.get(&parent) {
            Some(node) if *node.cancel.borrow() => None,
            Some(node) => Some(&node.queue),
            None => self.roots.get(&parent),
        };
        let Some(queue) = queue else {
            return Err(Refused("this session is being stopped".to_owned()));
        };
        let root = self.up(parent).last();
        let unfinished = self.nodes.keys().filter(|id| self.up(**id).last() == root);
        if unfinished.count() >= UNFINISHED {
            return Err(Refused(format!(
                "{UNFINISHED} sessions already work or wait for others: do it yourself, or end your turn and wait for a report"
            )));
        }
        Ok(Arc::clone(queue))
    }

    /// `id`, its parent, and so on up to a root.
    fn up(&self, id: i64) -> impl Iterator<Item = i64> {
        iter::successors(Some(id), |id| self.nodes.get(id).map(|node| node.parent))
    }

    fn add(&mut self, id: i64, parent: i64, told: &Queue, own: Queue) {
        told.child_works();
        let node = Node {
            parent,
            queue: Arc::new(own),
            cancel: watch::Sender::new(false),
            ended: None,
        };
        self.nodes.insert(id, node);
    }

    /// Gives `message` to `child`, the open session `id`.
    fn work(&mut self, id: i64, mut child: Box<dyn Child>, message: Message) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        let queue = Arc::clone(&node.queue);
        let cancel = node.cancel.subscribe();
        let task = self.working.spawn(async move {
            // Nobody reads them: what a child does is in its session.
            let (events, _) = mpsc::unbounded_channel();
            let user = User {
                events: &events,
                cancel: &cancel,
                queue: &queue,
            };
            let ended = child.work(message, user).await;
            (child, ended)
        });
        self.tasks.insert(task.id(), id);
    }

    /// The work of a child returned.
    fn returned(&mut self, joined: Result<(task::Id, Returned), JoinError>) {
        let (task, ended) = match joined {
            Ok((task, (child, ended))) => (task, (Some(child), ended)),
            Err(error) => (error.id(), (None, Ended::Failed("it crashed".to_owned()))),
        };
        let Some(id) = self.tasks.remove(&task) else {
            return;
        };
        if let Some(node) = self.nodes.get_mut(&id) {
            node.ended = Some(ended);
        }
        // One that is done has none. Else nobody would read what they find.
        for below in self.below(Some(id)) {
            if below != id {
                self.cancel(Some(below));
            }
        }
        let mut next = Some(id);
        while let Some(id) = next {
            next = self.finish(id);
        }
    }

    /// Finishes `id` if its work ended and none of its children is left, and returns its parent, that
    /// may have waited for this. A message that came after the end of the work starts it again.
    fn finish(&mut self, id: i64) -> Option<i64> {
        if self.nodes.values().any(|node| node.parent == id) {
            return None;
        }
        let node = self.nodes.get_mut(&id)?;
        let (child, ended) = node.ended.take()?;
        if let Some(child) = child
            && !*node.cancel.borrow()
        {
            let mut late = node.queue.take().into_iter();
            if let Some(message) = late.next() {
                late.for_each(|message| node.queue.push(When::Now, message));
                self.work(id, child, message);
                return None;
            }
        }
        // Its session is free now, so the store says that it ended.
        let parent = self.nodes.remove(&id)?.parent;
        let queue = match self.nodes.get(&parent) {
            Some(node) => Some(&node.queue),
            None => self.roots.get(&parent),
        };
        if let Some(queue) = queue
            && !self.is_apart(parent, id)
        {
            queue.report(self.report(parent, id, ended));
        }
        Some(parent)
    }

    /// Whether the user went back to before the call that started `id`: `parent` does not know of it
    /// then. It is owed the report on the branch that has the call.
    fn is_apart(&self, parent: i64, id: i64) -> bool {
        // What cannot be read now is said by the report.
        self.store.is_apart(parent, id).unwrap_or(false)
    }

    /// What `parent` is told of `id`, which `ended`.
    fn report(&self, parent: i64, id: i64, ended: Ended) -> Report {
        let (entry, text) = match self.store.report(parent, id) {
            Ok(Some(report)) => return Report { ended, ..report },
            // It stored nothing new, but the parent waits for a word.
            Ok(None) => {
                let last = self.store.caller(id).map_or(0, |child| child.entry);
                (last, String::new())
            }
            // Without its last entry, the parent is told again later: better twice than never.
            Err(error) => {
                tracing::error!(session = id, %error, "cannot read a report");
                (0, format!("What it said cannot be read: {error}"))
            }
        };
        Report {
            session: id,
            entry,
            task: String::new(),
            ended,
            text,
        }
    }

    /// `session` if it is a child, and all those below it. Every child when it is none.
    fn below(&self, session: Option<i64>) -> Vec<i64> {
        let ids = self.nodes.keys().copied();
        ids.filter(|id| session.is_none_or(|session| self.up(*id).any(|one| one == session)))
            .collect()
    }

    fn counts(&self) -> Counts {
        let mut counts = Counts::new();
        for id in self.nodes.keys() {
            if let Some(root) = self.up(*id).last() {
                let count = counts.entry(root).or_default();
                *count = count.saturating_add(1);
            }
        }
        counts
    }

    fn cancel(&self, session: Option<i64>) {
        for id in self.below(session) {
            if let Some(node) = self.nodes.get(&id) {
                node.cancel.send_replace(true);
            }
        }
    }

    fn tell_stopped(&mut self) {
        for (session, reply) in mem::take(&mut self.stops) {
            if self.below(session).is_empty() {
                _ = reply.send(());
            } else {
                self.stops.push((session, reply));
            }
        }
    }
}
