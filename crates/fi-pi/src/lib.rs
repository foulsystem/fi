// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reads a session of pi, version 3, as the rows that fi stores. One line at a time: a file is
//! never whole in memory, and nor are the results of calls before they are given.
//!
//! The tree of the session is kept, all its branches. A line that fi has nothing for is not part
//! of it: what follows such a line follows its parent.

mod convert;
mod line;
mod time;

#[cfg(test)]
mod properties;
#[cfg(test)]
mod tests;

use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, BufRead, Seek, SeekFrom},
    rc::Rc,
    time::SystemTime,
};

use fi_core::{Compaction, Effort, Entry, Foreign, Origin, ProviderId, Reported, ToolResult};
use serde::Deserialize as _;
use serde_json::{Value, value::to_raw_value};

use crate::{
    convert::Made,
    line::{Assistant, Body, Contents, Counted, Head, Message, Opening},
};

/// The provider of every entry of an imported reply: only the replay rule reads it.
const PROVIDER: &str = "pi";

/// The version of session files that is read.
const VERSION: u64 = 3;

/// Why a file is not a session that is read.
#[derive(Debug, thiserror::Error)]
pub enum PiError {
    /// The file could not be read.
    #[error("cannot read the file")]
    Read(#[source] io::Error),
    /// The first line is no header.
    #[error("not a session of pi: it has no header")]
    NoHeader,
    /// An older or newer pi wrote it.
    #[error("a session of pi of version {0}: fi reads version {VERSION}")]
    Version(u64),
}

/// Why a session was not read to its end.
#[derive(Debug, thiserror::Error)]
pub enum ReadError<E> {
    /// The file could not be read.
    #[error("cannot read the file")]
    Read(#[source] io::Error),
    /// A row was not taken.
    #[error(transparent)]
    Emit(E),
}

/// What the first line of a session says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// Its id.
    pub id: String,
    /// Its working directory.
    pub cwd: String,
    /// When it was started.
    pub created_at: SystemTime,
    /// The file of the session it is a fork of.
    pub parent_session: Option<String>,
}

/// What a session gave besides its rows.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// The number of the entry pi would go on from.
    pub head: Option<usize>,
    /// The last time of its rows.
    pub latest: Option<SystemTime>,
    /// How many lines of each type are left out.
    pub left_out: BTreeMap<String, usize>,
    /// The numbers of the lines that could not be read, from 1.
    pub broken: Vec<usize>,
}

/// A session file whose header was read.
#[derive(Debug)]
pub struct Session<R> {
    reader: R,
    header: Header,
    /// Where the second line is.
    start: u64,
}

/// What a line says.
enum Line {
    /// The message of the user, or of an extension.
    Said(Contents),
    /// A reply, and pi's message as written.
    Replied(Box<Assistant>, Value),
    Answered {
        call: String,
        contents: Contents,
        failed: bool,
        usage: Option<Counted>,
        timestamp: Option<u64>,
    },
    Level(String),
    Compacted(String, Option<Counted>),
    Branched(String, Option<Counted>),
    Used {
        kind: String,
        provider: String,
        model: String,
        usage: Counted,
    },
    /// A line of a type that fi has nothing for.
    Other(String),
}

/// Where the lines that follow a line go.
#[derive(Clone)]
enum State {
    /// After this entry, or at a root.
    At(Option<usize>),
    /// After a reply with calls, whose results are not stored yet.
    Calls(Rc<Calls>),
}

/// A reply with calls, and the results of them that one branch of lines holds.
#[derive(Clone)]
struct Calls {
    /// The number of the reply.
    reply: usize,
    made: Rc<[Made]>,
    /// Where each call has its result, in the order of the calls.
    answers: Vec<Option<Answer>>,
    /// A change of effort between the calls and what follows, which goes after their results.
    effort: Option<(SystemTime, Effort)>,
    /// Whether a later line added to this.
    extended: Cell<bool>,
    /// The number of the last entry stored for this, once stored.
    stored: Cell<Option<usize>>,
}

/// The line of a result.
#[derive(Clone, Copy)]
struct Answer {
    /// Where it starts.
    offset: u64,
    at: SystemTime,
}

/// The rows given so far, and where what follows each line goes.
struct Tree<F> {
    emit: F,
    /// How many entries were given.
    entries: usize,
    /// By the id of pi.
    states: HashMap<String, State>,
    /// Every reply with calls, with each set of results.
    calls: Vec<Rc<Calls>>,
    /// The ids of calls that are taken.
    ids: HashSet<String>,
    summary: Summary,
}

/// The header of a session, from its first line.
///
/// # Errors
///
/// When it cannot be read, or is not one of version 3.
pub fn header(reader: &mut impl BufRead) -> Result<Header, PiError> {
    let mut first: Vec<u8> = Vec::new();
    reader
        .read_until(b'\n', &mut first)
        .map_err(PiError::Read)?;
    // What serde says of a line can quote it.
    let Ok(head) = serde_json::from_slice::<Head>(&first) else {
        return Err(PiError::NoHeader);
    };
    if head.kind != "session" {
        return Err(PiError::NoHeader);
    }
    let Ok(version) = serde_json::from_slice::<line::Header>(&first) else {
        return Err(PiError::NoHeader);
    };
    // Version 1 does not say one.
    let version: u64 = version.version.unwrap_or(1);
    if version != VERSION {
        return Err(PiError::Version(version));
    }
    let Ok(opening) = serde_json::from_slice::<Opening>(&first) else {
        return Err(PiError::NoHeader);
    };
    let created_at = head
        .timestamp
        .as_deref()
        .and_then(time::parse)
        .ok_or(PiError::NoHeader)?;
    Ok(Header {
        id: opening.id,
        cwd: opening.cwd,
        created_at,
        parent_session: opening.parent,
    })
}

impl<R: BufRead + Seek> Session<R> {
    /// Reads the header of the session.
    ///
    /// # Errors
    ///
    /// When it cannot be read, or is not one of version 3.
    pub fn open(mut reader: R) -> Result<Self, PiError> {
        let header = header(&mut reader)?;
        let start = reader.stream_position().map_err(PiError::Read)?;
        Ok(Self {
            reader,
            header,
            start,
        })
    }

    /// Its header.
    #[must_use]
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Gives every row of the session to `emit`, from its first line, in the order to store them.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, or `emit` fails.
    pub fn read<E>(
        &mut self,
        emit: impl FnMut(Foreign) -> Result<(), E>,
    ) -> Result<Summary, ReadError<E>> {
        self.reader
            .seek(SeekFrom::Start(self.start))
            .map_err(ReadError::Read)?;
        let mut tree = Tree {
            emit,
            entries: 0,
            states: HashMap::new(),
            calls: Vec::new(),
            ids: HashSet::new(),
            summary: Summary::default(),
        };
        let mut last = State::At(None);
        let mut line: Vec<u8> = Vec::new();
        let mut offset: u64 = self.start;
        let mut number: usize = 1;
        loop {
            line.clear();
            let read = self
                .reader
                .read_until(b'\n', &mut line)
                .map_err(ReadError::Read)?;
            if read == 0 {
                break;
            }
            number = number.saturating_add(1);
            let start = offset;
            offset = offset.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
            if line.trim_ascii().is_empty() {
                continue;
            }
            let Some((head, at, said)) = parse(&line) else {
                tree.summary.broken.push(number);
                continue;
            };
            let parent: State = head
                .parent
                .and_then(|parent| tree.states.get(&parent).cloned())
                .unwrap_or(State::At(None));
            let Some(state) = tree.add(&mut self.reader, parent, start, at, said)? else {
                tree.summary.broken.push(number);
                continue;
            };
            last = state.clone();
            if let Some(id) = head.id {
                tree.states.insert(id, state);
            }
        }
        tree.end(&mut self.reader, &last)
    }
}

/// What a line holds, or `None` when it is broken.
fn parse(line: &[u8]) -> Option<(Head, SystemTime, Line)> {
    let head: Head = serde_json::from_slice(line).ok()?;
    let at = time::parse(head.timestamp.as_deref()?)?;
    let said = match serde_json::from_slice(line).ok()? {
        Body::Message { message } => match Message::deserialize(&message).ok()? {
            Message::User { content } | Message::Custom { content } => Line::Said(content),
            Message::Assistant => {
                let assistant = Assistant::deserialize(&message).ok()?;
                Line::Replied(Box::new(assistant), message)
            }
            Message::ToolResult {
                call,
                content,
                failed,
                usage,
                timestamp,
            } => Line::Answered {
                call,
                contents: content,
                failed,
                usage,
                timestamp,
            },
            Message::Other => {
                let role = message.get("role").and_then(Value::as_str)?;
                Line::Other(format!("{} message", convert::word(role, "unknown")))
            }
        },
        Body::ThinkingLevelChange { level } => Line::Level(level),
        Body::Usage {
            kind,
            provider,
            model,
            usage,
        } => Line::Used {
            kind: kind.unwrap_or_default(),
            provider,
            model,
            usage,
        },
        Body::Compaction { summary, usage } => Line::Compacted(summary, usage),
        Body::BranchSummary { summary, usage } => Line::Branched(summary, usage),
        Body::CustomMessage { content } => Line::Said(content),
        Body::Other => Line::Other(convert::word(&head.kind, "unknown")),
    };
    Some((head, at, said))
}

impl<F: FnMut(Foreign) -> Result<(), E>, E> Tree<F> {
    /// Stores what the line at `offset`, written at `at` after `parent`, says, and returns where
    /// what follows it goes. `None` when it is broken.
    fn add(
        &mut self,
        reader: &mut (impl BufRead + Seek),
        parent: State,
        offset: u64,
        at: SystemTime,
        line: Line,
    ) -> Result<Option<State>, ReadError<E>> {
        let state = match line {
            Line::Said(contents) => match convert::said(contents) {
                Some(content) => self.after(reader, &parent, at, Entry::User(content))?,
                None => self.leave_out("empty message".to_owned(), parent),
            },
            Line::Replied(assistant, message) => {
                return self.reply(reader, &parent, at, *assistant, message);
            }
            // What it holds is read again when it is given.
            Line::Answered {
                call,
                usage,
                timestamp,
                ..
            } => {
                let started = convert::time(timestamp, at);
                let used = usage.and_then(|usage| convert::aside("tool", None, started, &usage));
                if let Some(request) = used {
                    self.request(None, request)?;
                }
                let answer = Answer { offset, at };
                match answered(&parent, &call, answer) {
                    Some(calls) => State::Calls(self.gather(calls)),
                    None => self.leave_out("toolResult message".to_owned(), parent),
                }
            }
            Line::Level(level) => match (convert::effort(&level), parent) {
                (None, parent) => self.leave_out("thinking_level_change".to_owned(), parent),
                (Some(effort), State::Calls(calls)) => {
                    calls.extended.set(true);
                    let mut held = Calls::clone(&calls);
                    held.effort = Some((at, effort));
                    held.extended.set(false);
                    held.stored.set(None);
                    State::Calls(self.gather(held))
                }
                (Some(effort), State::At(parent)) => {
                    State::At(Some(self.entry(parent, at, Entry::Effort(effort))?))
                }
            },
            Line::Compacted(summary, usage) => {
                let used = usage.and_then(|usage| convert::aside("compaction", None, at, &usage));
                if let Some(request) = used {
                    self.request(None, request)?;
                }
                if summary.trim().is_empty() {
                    self.leave_out("compaction".to_owned(), parent)
                } else {
                    let view = Entry::Compaction(Compaction::View(summary));
                    self.after(reader, &parent, at, view)?
                }
            }
            Line::Branched(summary, usage) => {
                let used =
                    usage.and_then(|usage| convert::aside("branch_summary", None, at, &usage));
                if let Some(request) = used {
                    self.request(None, request)?;
                }
                match convert::said(Contents::Text(summary)) {
                    Some(content) => self.after(reader, &parent, at, Entry::User(content))?,
                    None => self.leave_out("branch_summary".to_owned(), parent),
                }
            }
            Line::Used {
                kind,
                provider,
                model,
                usage,
            } => {
                let asked = Some((provider, model));
                if let Some(request) = convert::aside(&kind, asked, at, &usage) {
                    self.request(None, request)?;
                }
                parent
            }
            Line::Other(kind) => self.leave_out(kind, parent),
        };
        Ok(Some(state))
    }

    /// A reply that failed, or holds nothing, is only a request.
    fn reply(
        &mut self,
        reader: &mut (impl BufRead + Seek),
        parent: &State,
        at: SystemTime,
        mut assistant: Assistant,
        message: Value,
    ) -> Result<Option<State>, ReadError<E>> {
        let request = convert::turn(&assistant, at);
        let failed = matches!(assistant.stop_reason.as_deref(), Some("error" | "aborted"));
        let content = std::mem::take(&mut assistant.content);
        let (parts, made) = if failed {
            (Vec::new(), Vec::new())
        } else {
            let Ok(converted) = convert::parts(content, &mut self.ids) else {
                return Ok(None);
            };
            converted
        };
        let Ok(native) = to_raw_value(&convert::native(message)) else {
            return Ok(None);
        };
        let parent: Option<usize> = self.follow(reader, parent, at)?;
        if parts.is_empty() {
            self.request(None, request)?;
            return Ok(Some(State::At(parent)));
        }
        let model = convert::answered_by(&assistant)
            .unwrap_or(&assistant.model)
            .to_owned();
        let entry = Entry::Assistant {
            origin: Origin {
                provider: ProviderId::new(PROVIDER),
                model,
            },
            parts,
            native,
            usage: convert::usage(assistant.usage.as_ref()),
        };
        let number = self.entry(parent, at, entry)?;
        self.request(Some(number), request)?;
        if made.is_empty() {
            return Ok(Some(State::At(Some(number))));
        }
        let answers = vec![None; made.len()];
        Ok(Some(State::Calls(self.gather(Calls {
            reply: number,
            made: made.into(),
            answers,
            effort: None,
            extended: Cell::new(false),
            stored: Cell::new(None),
        }))))
    }

    /// Keeps `calls`, for the end.
    fn gather(&mut self, calls: Calls) -> Rc<Calls> {
        let calls = Rc::new(calls);
        self.calls.push(Rc::clone(&calls));
        calls
    }

    fn leave_out(&mut self, kind: String, parent: State) -> State {
        let count = self.summary.left_out.entry(kind).or_default();
        *count = count.saturating_add(1);
        parent
    }

    /// Gives `entry`, written at `at`, after what `parent` says, with the results that wait.
    fn after(
        &mut self,
        reader: &mut (impl BufRead + Seek),
        parent: &State,
        at: SystemTime,
        entry: Entry,
    ) -> Result<State, ReadError<E>> {
        let parent = self.follow(reader, parent, at)?;
        Ok(State::At(Some(self.entry(parent, at, entry)?)))
    }

    /// The entry that what is written at `at` after `state` follows.
    fn follow(
        &mut self,
        reader: &mut (impl BufRead + Seek),
        state: &State,
        at: SystemTime,
    ) -> Result<Option<usize>, ReadError<E>> {
        match *state {
            State::At(entry) => Ok(entry),
            State::Calls(ref calls) => self.results(reader, calls, at).map(Some),
        }
    }

    /// Gives the results of `calls`, once: those that have none failed. Returns the number of the
    /// last entry it gave. `at` is when they are needed, for results that are all missing.
    fn results(
        &mut self,
        reader: &mut (impl BufRead + Seek),
        calls: &Calls,
        at: SystemTime,
    ) -> Result<usize, ReadError<E>> {
        if let Some(stored) = calls.stored.get() {
            return Ok(stored);
        }
        let mut results: Vec<ToolResult> = Vec::with_capacity(calls.made.len());
        for (made, answer) in calls.made.iter().zip(&calls.answers) {
            let result = match *answer {
                Some(answer) => reread(reader, answer.offset)
                    .map_err(ReadError::Read)?
                    .map(|(contents, failed)| convert::result(made.fi.clone(), contents, failed)),
                None => None,
            };
            results.push(result.unwrap_or_else(|| convert::interrupted(made.fi.clone())));
        }
        let answered = calls.answers.iter().flatten().map(|answer| answer.at).max();
        let results = Entry::Results(results);
        let mut number = self.entry(Some(calls.reply), answered.unwrap_or(at), results)?;
        if let Some((changed, effort)) = calls.effort {
            number = self.entry(Some(number), changed, Entry::Effort(effort))?;
        }
        calls.stored.set(Some(number));
        Ok(number)
    }

    /// Gives the results that nothing followed, and returns what else the session gave. pi goes
    /// on from its last line. A reply without a result is left to `resume`.
    fn end(
        mut self,
        reader: &mut (impl BufRead + Seek),
        last: &State,
    ) -> Result<Summary, ReadError<E>> {
        let head: Option<usize> = match *last {
            State::At(entry) => entry,
            State::Calls(ref calls) => match calls.answered() {
                Some(at) => Some(self.results(reader, calls, at)?),
                None => Some(calls.reply),
            },
        };
        for calls in std::mem::take(&mut self.calls) {
            if let Some(at) = calls.answered()
                && !calls.extended.get()
            {
                self.results(reader, &calls, at)?;
            }
        }
        self.summary.head = head;
        Ok(self.summary)
    }

    fn entry(
        &mut self,
        parent: Option<usize>,
        at: SystemTime,
        entry: Entry,
    ) -> Result<usize, ReadError<E>> {
        self.summary.latest = self.summary.latest.max(Some(at));
        (self.emit)(Foreign::Entry { parent, at, entry }).map_err(ReadError::Emit)?;
        let number = self.entries;
        self.entries = number.saturating_add(1);
        Ok(number)
    }

    fn request(&mut self, entry: Option<usize>, request: Reported) -> Result<(), ReadError<E>> {
        self.summary.latest = self.summary.latest.max(Some(request.started_at));
        (self.emit)(Foreign::Request { entry, request }).map_err(ReadError::Emit)
    }
}

impl Calls {
    /// When the last result was written, or `None` without one.
    fn answered(&self) -> Option<SystemTime> {
        self.answers.iter().flatten().map(|answer| answer.at).max()
    }
}

/// `parent` with the result `answer` of the call that pi names `call`, when it waits for it.
fn answered(parent: &State, call: &str, answer: Answer) -> Option<Calls> {
    let State::Calls(ref calls) = *parent else {
        return None;
    };
    let waiting = calls
        .made
        .iter()
        .zip(&calls.answers)
        .position(|(made, answer)| made.pi == call && answer.is_none())?;
    let mut with = Calls::clone(calls);
    *with.answers.get_mut(waiting)? = Some(answer);
    with.extended.set(false);
    with.stored.set(None);
    calls.extended.set(true);
    Some(with)
}

/// What the result at `offset` holds, read again. The reader stays where it is.
fn reread(reader: &mut (impl BufRead + Seek), offset: u64) -> io::Result<Option<(Contents, bool)>> {
    let back = reader.stream_position()?;
    reader.seek(SeekFrom::Start(offset))?;
    let mut line: Vec<u8> = Vec::new();
    reader.read_until(b'\n', &mut line)?;
    reader.seek(SeekFrom::Start(back))?;
    Ok(match parse(&line) {
        Some((
            _,
            _,
            Line::Answered {
                contents, failed, ..
            },
        )) => Some((contents, failed)),
        _ => None,
    })
}
