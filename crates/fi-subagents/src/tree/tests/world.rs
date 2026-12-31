// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A root and its children, whose models say what the test tells them.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process,
    sync::Arc,
    time::Duration,
};

use fi_core::{
    Call, CallId, Content, Ended, Entry, Events, Journal as _, Outcome, Part, Provider, ProviderId,
    Request, Stop, ToolResult, Tries, Turn, Usage,
};
use fi_extension::{Extensions, Tool, ToolCall};
use fi_runtime::{Extended, Limits, Message, Queue, Toolbox, User, Workspace};
use fi_store::{Places, Session, Store};
use serde_json::{Value, json, value::RawValue};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time,
};

use crate::{Agent, BoxFuture, Child, Local, Made, Open, Opened, Refused, Subagents};

/// How long the test waits for what must come.
const PATIENCE: Duration = Duration::from_secs(20);

/// What a model says.
#[derive(Debug)]
pub(super) enum Say {
    /// This text, and it is done.
    Done(&'static str),
    /// A call of the tool with this input.
    Call(&'static str, Value),
    /// Nothing: its request fails.
    Fails,
    /// Nothing: its child panics.
    Panics,
}

/// A request that waits for its answer.
#[derive(Debug)]
pub(super) struct Asked {
    session: i64,
    entries: Vec<Entry>,
    reply: oneshot::Sender<Say>,
}

impl Asked {
    /// Answers it.
    pub(super) fn say(self, said: Say) {
        assert!(self.reply.send(said).is_ok(), "the request was given up");
    }

    /// Answers with a call of `delegate`.
    pub(super) fn delegate(self, input: Value) {
        self.say(Say::Call("delegate", input));
    }

    /// What each entry says, in one line.
    pub(super) fn lines(&self) -> Vec<String> {
        lines(&self.entries)
    }

    pub(super) fn last(&self) -> String {
        self.lines().pop().unwrap()
    }
}

/// What each of `entries` says, in one line.
fn lines(entries: &[Entry]) -> Vec<String> {
    let text = |content: &[Content]| match *content {
        [Content::Text(ref text), ..] => text.lines().next().unwrap_or_default().to_owned(),
        _ => panic!("not a text: {content:?}"),
    };
    entries
        .iter()
        .map(|entry| match *entry {
            Entry::User(ref content) => format!("user: {}", text(content)),
            Entry::Assistant { .. } => "assistant".to_owned(),
            Entry::Results(ref results) => {
                let failed = if results[0].failed {
                    "failed"
                } else {
                    "result"
                };
                format!("{failed}: {}", text(&results[0].content))
            }
            Entry::Report(ref report) => format!(
                "report of {}: {:?} {}",
                report.session, report.ended, report.text
            ),
            Entry::Effort(_) | Entry::Compaction(_) => "other".to_owned(),
        })
        .collect()
}

/// The model of one session.
#[derive(Debug, Clone)]
pub(super) struct Script {
    session: i64,
    asks: mpsc::UnboundedSender<Asked>,
}

#[derive(Debug, thiserror::Error)]
#[error("the script says so")]
pub(super) struct Failed;

impl Script {
    async fn ask(&self, entries: Vec<Entry>, tries: &Tries) -> Result<Turn, Failed> {
        let mut running = tries.start(self.id(), false, self.model(), None);
        let (reply, said) = oneshot::channel();
        let session = self.session;
        let asked = Asked {
            session,
            entries,
            reply,
        };
        assert!(self.asks.send(asked).is_ok(), "the test has ended");
        // A request that the test drops fails too.
        let (part, stop) = match said.await.unwrap_or(Say::Fails) {
            Say::Done(text) => (Part::Text(text.to_owned()), Stop::Done),
            Say::Call(name, input) => {
                let call = Call {
                    id: CallId::new("c"),
                    name: name.to_owned(),
                    input: RawValue::from_string(input.to_string()).unwrap(),
                };
                (Part::Call(call), Stop::Tools)
            }
            Say::Fails => return Err(Failed),
            Say::Panics => panic!("the script says so"),
        };
        running.record.ended = Ok(stop);
        Ok(Turn {
            parts: vec![part],
            native: RawValue::from_string("{}".to_owned()).unwrap(),
            stop,
            usage: Usage::default(),
        })
    }
}

impl Provider for Script {
    type Error = Failed;

    fn id(&self) -> ProviderId {
        ProviderId::new("script")
    }

    fn model(&self) -> &'static str {
        "m"
    }

    fn turn(
        &self,
        request: Request<'_>,
        _: &Events,
    ) -> impl Future<Output = Result<Turn, Failed>> + Send {
        self.ask(request.entries.to_vec(), request.tries)
    }
}

/// What sessions are made from.
#[derive(Clone)]
struct Seed {
    dir: PathBuf,
    subagents: Subagents,
    asks: mpsc::UnboundedSender<Asked>,
}

impl Seed {
    fn store(&self) -> Store {
        Store::open(&self.dir.join("data")).unwrap()
    }

    fn open(&self, open: Open) -> Result<Session, Refused> {
        let places = Places::default();
        Ok(match open {
            Open::New(new) => {
                assert!(new.model.is_none(), "there is only one model");
                let store = self.store();
                store.create_child(new.call, &new.cwd, "system", &[], &places)?
            }
            Open::Stored(id) => self.store().resume(id)?,
        })
    }

    fn script(&self, session: &Session) -> Script {
        Script {
            session: session.id(),
            asks: self.asks.clone(),
        }
    }

    fn made(&self, session: Session, turns: u32) -> Made<Script> {
        let extensions = Arc::new(Extensions(vec![self.subagents.extension().unwrap()]));
        let workspace = Workspace::new(session.cwd(), []);
        let own = Arc::clone(&extensions);
        let fi = Path::new("fi");
        Made {
            toolbox: Toolbox::new(&session, fi, workspace, own, false, true).unwrap(),
            extensions,
            provider: self.script(&session),
            session,
            limits: Limits {
                turns,
                limit: u64::MAX,
                idle_limit: u64::MAX,
                cache_lifetime: Duration::ZERO,
            },
            notes: Vec::new(),
        }
    }
}

/// An agent with no tool but `delegate`, and nothing of the loop of fi: what the contract asks for,
/// and no more.
struct Bare(Seed);

#[derive(Debug)]
struct Actor {
    session: Session,
    script: Script,
    delegate: Tool,
}

impl Agent for Bare {
    fn open(&self, open: Open) -> BoxFuture<'_, Result<Opened, Refused>> {
        Box::pin(async {
            let session = self.0.open(open)?;
            let mut extension = self.0.subagents.extension().unwrap();
            let actor = Actor {
                script: self.0.script(&session),
                delegate: extension.tools.pop().unwrap(),
                session,
            };
            Ok(Opened {
                child: Box::new(actor),
                notes: Vec::new(),
            })
        })
    }
}

impl Actor {
    fn hears(&mut self, text: String) {
        let entry = Entry::User(vec![Content::Text(text)]);
        self.session.append(&entry).unwrap();
    }

    /// Asks the model once, and stores what it says. None is a failure.
    async fn turn(&mut self) -> Option<Turn> {
        let tries = Tries::default();
        let entries = self.session.context().unwrap();
        let turn = self.script.ask(entries, &tries).await.ok()?;
        let entry = Entry::Assistant {
            origin: fi_core::Origin {
                provider: self.script.id(),
                model: "m".to_owned(),
            },
            parts: turn.parts.clone(),
            native: turn.native.clone(),
            usage: turn.usage,
        };
        self.session.append(&entry).unwrap();
        self.session.tries(&tries.into_vec(), true).unwrap();
        Some(turn)
    }
}

impl Child for Actor {
    fn session(&self) -> i64 {
        self.session.id()
    }

    fn work<'a>(&'a mut self, message: Message, user: User<'a>) -> BoxFuture<'a, Ended> {
        Box::pin(async move {
            self.hears(message.text);
            loop {
                let mut cancel = user.cancel.clone();
                let turn = tokio::select! {
                    _ = cancel.wait_for(|cancelled| *cancelled) => return Ended::Stopped,
                    turn = self.turn() => turn,
                };
                let Some(turn) = turn else {
                    return Ended::Failed("the script says so".to_owned());
                };
                if let [Part::Call(ref call)] = turn.parts[..] {
                    let asked = ToolCall {
                        call: call.clone(),
                        cancel: user.cancel.clone(),
                        session: self.session.id(),
                    };
                    let output = (self.delegate.run)(asked).await;
                    let result = ToolResult {
                        call: call.id.clone(),
                        content: output.content,
                        failed: output.failed,
                    };
                    self.session.append(&Entry::Results(vec![result])).unwrap();
                } else {
                    match user.queue.wait(user.cancel).await {
                        None => {}
                        Some(Outcome::Done) => return Ended::Done,
                        Some(_) => return Ended::Stopped,
                    }
                }
                for report in user.queue.take_reports() {
                    self.session.append(&Entry::Report(report)).unwrap();
                }
                for message in user.queue.take() {
                    self.hears(message.text);
                }
            }
        })
    }
}

/// Which agent runs the children.
#[derive(Debug, Clone, Copy)]
pub(super) enum Kind {
    Bare,
    Local,
}

impl Kind {
    pub(super) const ALL: [Self; 2] = [Self::Bare, Self::Local];
}

/// A root, session 1, with its children.
pub(super) struct World {
    seed: Seed,
    asked: mpsc::UnboundedReceiver<Asked>,
    /// Those that came while the test waited for another session.
    early: Vec<Asked>,
    root: Option<Made<Script>>,
    queue: Arc<Queue>,
    cancel: watch::Sender<bool>,
}

/// A prompt of the root that runs.
pub(super) type Prompt = JoinHandle<(Made<Script>, Outcome)>;

impl World {
    /// The root has nine turns for a prompt.
    pub(super) async fn new(name: &str, kind: Kind) -> Self {
        Self::with_turns(name, kind, 9).await
    }

    pub(super) async fn with_turns(name: &str, kind: Kind, turns: u32) -> Self {
        let id = process::id();
        let dir = env::temp_dir().join(format!("fi-subagents-{id}-{name}-{kind:?}"));
        drop(fs::remove_dir_all(&dir));
        for name in ["data", "work", "work/one", "work/two"] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        // The real path, as that of a child.
        let dir = fs::canonicalize(dir).unwrap();
        let (asks, asked) = mpsc::unbounded_channel();
        let (subagents, runner) = Subagents::new();
        let seed = Seed {
            dir,
            subagents,
            asks,
        };
        let store = seed.store();
        match kind {
            Kind::Bare => drop(tokio::spawn(runner.run(store, Bare(seed.clone())))),
            Kind::Local => {
                let from = seed.clone();
                let make = move |open| {
                    let made = from.open(open).map(|session| from.made(session, 9));
                    async { made }
                };
                drop(tokio::spawn(runner.run(store, Local::new(make))));
            }
        }
        let (work, places) = (seed.dir.join("work"), Places::default());
        let session = seed.store().create(&work, "system", &[], &places).unwrap();
        let mut world = Self {
            root: Some(seed.made(session, turns)),
            seed,
            asked,
            early: Vec::new(),
            queue: Arc::default(),
            cancel: watch::Sender::new(false),
        };
        world.register(Queue::default()).await;
        world
    }

    /// Gives the root a new queue.
    pub(super) async fn register(&mut self, queue: Queue) {
        self.queue = Arc::new(queue);
        let told = Arc::clone(&self.queue);
        self.seed.subagents.root(1, told).await.unwrap();
    }

    /// A directory of the root.
    pub(super) fn work(&self, name: &str) -> PathBuf {
        self.seed.dir.join("work").join(name)
    }

    /// Prompts the root.
    pub(super) fn prompt(&mut self, text: &str) -> Prompt {
        self.run(Some(text.to_owned().into()))
    }

    /// Waits for a report that wakes the root, which then goes on without a message.
    pub(super) async fn woken(&mut self) -> Prompt {
        time::timeout(PATIENCE, self.queue.woken()).await.unwrap();
        self.run(None)
    }

    fn run(&mut self, message: Option<Message>) -> Prompt {
        let mut root = self.root.take().unwrap();
        let queue = Arc::clone(&self.queue);
        self.cancel = watch::Sender::new(false);
        let cancel = self.cancel.subscribe();
        tokio::spawn(async move {
            let (events, _shown) = mpsc::unbounded_channel();
            let user = User {
                events: &events,
                cancel: &cancel,
                queue: &queue,
            };
            let tools = Extended {
                tools: &root.toolbox,
                extensions: &root.extensions,
            };
            let (provider, session) = (&root.provider, &mut root.session);
            let limits = root.limits;
            let outcome =
                fi_runtime::prompt(provider, &tools, session, message, limits, user).await;
            (root, outcome.unwrap())
        })
    }

    /// How `prompt` ended. The root can be prompted again.
    pub(super) async fn ended(&mut self, prompt: Prompt) -> Outcome {
        let (root, outcome) = time::timeout(PATIENCE, prompt).await.unwrap().unwrap();
        self.root = Some(root);
        outcome
    }

    pub(super) fn cancel(&self) {
        self.cancel.send_replace(true);
    }

    /// Sets the root back to after `entry`.
    pub(super) fn go_back(&mut self, entry: i64) {
        let root = self.root.as_mut().unwrap();
        root.session.branch(Some(entry)).unwrap();
    }

    /// Waits until so many children are unfinished.
    pub(super) async fn unfinished(&mut self, count: usize) {
        let subagents = &mut self.seed.subagents;
        let reached = async {
            while subagents.unfinished(1) != count {
                subagents.changed().await;
            }
        };
        time::timeout(PATIENCE, reached).await.unwrap();
    }

    pub(super) async fn close(&self) {
        let closed = self.seed.subagents.close();
        time::timeout(PATIENCE, closed).await.unwrap();
    }

    pub(super) async fn stop(&self, session: i64) {
        let stopped = self.seed.subagents.stop(session);
        time::timeout(PATIENCE, stopped).await.unwrap();
    }

    /// The answer to a call of `delegate` by `session` that comes right after the order to stop it.
    pub(super) async fn delegates_as_it_stops(
        &self,
        session: i64,
        input: Value,
    ) -> Result<String, String> {
        let call = ToolCall {
            call: Call {
                id: CallId::new("c"),
                name: "delegate".to_owned(),
                input: RawValue::from_string(input.to_string()).unwrap(),
            },
            cancel: self.cancel.subscribe(),
            session,
        };
        let asked = self.seed.subagents.delegate(call);
        let ((), answer) = tokio::join!(biased; self.stop(session), asked);
        answer.map_err(|Refused(why)| why)
    }

    /// The next request of `session`.
    pub(super) async fn next(&mut self, session: i64) -> Asked {
        if let Some(at) = self.early.iter().position(|one| one.session == session) {
            return self.early.remove(at);
        }
        loop {
            let next = time::timeout(PATIENCE, self.asked.recv()).await;
            let asked = next
                .unwrap_or_else(|_| panic!("session {session} asks nothing"))
                .unwrap();
            if asked.session == session {
                return asked;
            }
            self.early.push(asked);
        }
    }

    /// Waits until so many children are not in use, and their reports not stored.
    pub(super) async fn owed(&self, count: usize) {
        let store = self.seed.store();
        let owed = async {
            while store.owed(1).unwrap().len() != count {
                time::sleep(Duration::from_millis(1)).await;
            }
        };
        time::timeout(PATIENCE, owed).await.unwrap();
    }

    /// Waits until `session` has so many entries.
    pub(super) async fn stores(&self, session: i64, count: usize) {
        let stored = async {
            while self.stored(session).len() < count {
                time::sleep(Duration::from_millis(1)).await;
            }
        };
        time::timeout(PATIENCE, stored).await.unwrap();
    }

    /// What is stored of `session`.
    pub(super) fn stored(&self, session: i64) -> Vec<String> {
        let history = self.seed.store().snapshot(session).unwrap().history;
        let entries: Vec<Entry> = history.into_iter().map(|record| record.entry).collect();
        lines(&entries)
    }

    /// Whether `session` can be opened, since nothing else has it open.
    pub(super) fn is_free(&self, session: i64) -> bool {
        self.seed.store().resume(session).is_ok()
    }

    /// Fails if a request is not answered.
    pub(super) fn remove(mut self) {
        assert!(self.early.is_empty(), "a request too many");
        assert!(self.asked.try_recv().is_err(), "a request too many");
        fs::remove_dir_all(&self.seed.dir).unwrap();
    }
}

/// The input that starts a child with `task`.
pub(super) fn start(task: &str) -> Value {
    json!({ "task": task })
}

/// The input that sends `task` to `session`.
pub(super) fn send(session: i64, task: &str) -> Value {
    json!({ "session": session, "task": task })
}
