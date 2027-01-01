// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! When a session is compacted, and what its view is made of.

use std::{
    borrow::Cow,
    collections::HashMap,
    hash::BuildHasher,
    mem,
    time::{Duration, SystemTime},
};

use fi_compaction::{Item, Kind};
use fi_core::{
    CallId, Compaction, Content, Effort, Entry, Event, Events, Journal as _, Part, Provider,
    ToolResult,
};
use fi_store::{Child, Record, Session, StoreError};
use metrics::counter;
use tracing::{field, info_span};

use crate::{inspect::context, toolbox::Toolbox};

#[cfg(test)]
mod tests;

/// The most bytes of the view, about 40,000 tokens.
const MOST_BYTES: usize = 100 * 1024;

/// What the model reads before the view.
const HEADER: &str = "\
This session was compacted. Below is what was said so far, oldest first, under the number of each entry. Reasoning and tool output were removed, except the results that were still to be read. The rest is verbatim, unless a line says that something was left out.

What was said about files may be out of date: look at a file before you rely on it. Before you rely on a detail that is not here, find it with the `nu` tool: `recall 'regex'` searches the whole session, `recall 1253` shows one entry in full.

What the user asked for still applies, unless a later message changes it. Do not answer again a message that has its answer. If a new message follows, it comes first. If none does, go on from where this ends.
";

/// How far a prompt may go, and when its session is compacted.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Turns for this prompt, those before and after a compaction together.
    pub turns: u32,
    /// The context size, in tokens, above which the session is compacted.
    pub limit: u64,
    /// The same, for a prompt to a model whose cache does not hold the context.
    pub idle_limit: u64,
    /// How long the provider keeps its cache, from the start of a request.
    pub cache_lifetime: Duration,
}

impl Limits {
    /// Whether a context of `tokens` is too large to be sent as it is, to a model that was last
    /// sent it at `sent`, if it was.
    #[must_use]
    pub fn passed(self, tokens: u64, sent: Option<SystemTime>, now: SystemTime) -> bool {
        let cold = sent.is_none_or(|sent| {
            now.duration_since(sent)
                .is_ok_and(|age| age >= self.cache_lifetime)
        });
        tokens > self.limit || tokens > self.idle_limit && cold
    }
}

/// A request that was answered. The provider keeps what it sent in a cache of its model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// The model that answered.
    pub model: String,
    /// The effort it was asked for, if one was.
    pub effort: Option<Effort>,
    /// Whether it answered in fast mode.
    pub fast: bool,
    /// When it started, or was last refreshed, from which the cache lasts.
    pub at: SystemTime,
}

/// The requests with the context of `history`, oldest first. `refreshed` says when the cache of one
/// was last refreshed, by the number of the entry that answers it.
#[must_use]
pub fn requested<S: BuildHasher>(
    history: &[Record],
    refreshed: &HashMap<i64, SystemTime, S>,
) -> Vec<Sent> {
    let mut sent = Vec::new();
    let mut effort = None;
    let mut before = None;
    for record in context(history) {
        match record.entry {
            Entry::Effort(level) => effort = Some(level),
            // The entry before a response was stored as its request started.
            Entry::Assistant {
                ref origin, usage, ..
            } => sent.extend(before.map(|at| Sent {
                model: origin.model.clone(),
                effort,
                fast: usage.fast,
                at: refreshed.get(&record.id).map_or(at, |&again| at.max(again)),
            })),
            Entry::User(_) | Entry::Results(_) | Entry::Compaction(_) | Entry::Report(_) => {}
        }
        before = Some(record.created_at);
    }
    sent
}

/// When the last request of `sent` started whose cache the next one of `provider` can read, at
/// `effort`.
pub fn last_sent(
    sent: &[Sent],
    provider: &impl Provider,
    effort: Option<Effort>,
) -> Option<SystemTime> {
    let any_effort = !provider.cache_needs_same_effort();
    sent.iter()
        .rev()
        .find(|sent| {
            sent.model == provider.model()
                && sent.fast == provider.fast()
                && (any_effort || sent.effort == effort)
        })
        .map(|sent| sent.at)
}

/// A request that was answered, to send it again.
#[derive(Debug)]
pub struct Answered {
    /// The number of the entry that answers it.
    pub by: i64,
    /// The conversation it was sent with.
    pub entries: Vec<Entry>,
}

/// The last request with the context of `history`, when it was `provider` that answered it.
pub fn last_answered(history: &[Record], provider: &impl Provider) -> Option<Answered> {
    let context = context(history);
    let mut last = None;
    for (index, record) in context.iter().enumerate() {
        if let Entry::Assistant { ref origin, .. } = record.entry {
            last = Some((index, record.id, origin));
        }
    }
    let (index, by, origin) = last?;
    if origin.provider != provider.id() || origin.model != provider.model() {
        return None;
    }
    let before = context.iter().take(index);
    Some(Answered {
        by,
        entries: before.map(|record| record.entry.clone()).collect(),
    })
}

/// The tokens of the context of `history` at its last response. None without one.
#[must_use]
pub fn context_tokens(history: &[Record]) -> Option<u64> {
    context(history).iter().rev().find_map(|record| {
        if let Entry::Assistant { usage, .. } = record.entry {
            Some(usage.context())
        } else {
            None
        }
    })
}

/// The effort in force at the end of `history`.
fn last_effort(history: &[Record]) -> Option<Effort> {
    history.iter().rev().find_map(|record| {
        if let Entry::Effort(effort) = record.entry {
            Some(effort)
        } else {
            None
        }
    })
}

/// Compacts `session` if its context has passed a limit, before it is sent to `provider`.
pub(crate) fn when_passed(
    session: &mut Session,
    toolbox: &Toolbox,
    provider: &impl Provider,
    limits: Limits,
    events: &Events,
) -> Result<(), StoreError> {
    let history = session.history(None)?;
    let sent = requested(&history, &session.refreshed()?);
    let sent = last_sent(&sent, provider, last_effort(&history));
    if context_tokens(&history).is_some_and(|tokens| limits.passed(tokens, sent, SystemTime::now()))
    {
        store(session, toolbox, &history, limits.limit, events)?;
    }
    Ok(())
}

/// Compacts `session` now, whatever `limits`, which only bound the size of the view. Returns
/// whether there was something to compact: a context without a response has nothing.
///
/// # Errors
///
/// When the session cannot be read or written.
pub fn compact(
    session: &mut Session,
    toolbox: &Toolbox,
    limits: Limits,
    events: &Events,
) -> Result<bool, StoreError> {
    let context: Vec<Entry> = session.context()?;
    let answered = context
        .iter()
        .any(|entry| matches!(*entry, Entry::Assistant { .. }));
    if answered {
        now(session, toolbox, limits.limit, events)?;
    }
    Ok(answered)
}

/// Compacts `session`, whatever the size of its context.
pub(crate) fn now(
    session: &mut Session,
    toolbox: &Toolbox,
    limit: u64,
    events: &Events,
) -> Result<(), StoreError> {
    let history = session.history(None)?;
    store(session, toolbox, &history, limit, events)
}

/// Stores the view of `history`, the whole of `session`, and the effort, which holds from there
/// on.
fn store(
    session: &mut Session,
    toolbox: &Toolbox,
    history: &[Record],
    limit: u64,
    events: &Events,
) -> Result<(), StoreError> {
    // The size of the context at its last response, which is what made it too large.
    let tokens: u64 = history
        .iter()
        .rev()
        .find_map(|record| match record.entry {
            Entry::Assistant { usage, .. } => Some(usage.context()),
            Entry::User(_)
            | Entry::Results(_)
            | Entry::Effort(_)
            | Entry::Compaction(_)
            | Entry::Report(_) => None,
        })
        .unwrap_or_default();
    let span = info_span!(
        "compaction",
        method = "vcc",
        tokens,
        bytes = field::Empty,
        entries = history.len()
    );
    let _entered = span.enter();
    let text = stored(history, &session.children()?, limit);
    let bytes = text.len();
    session.append(&Entry::Compaction(Compaction::View(text)))?;
    span.record("bytes", bytes);
    counter!("fi_compactions_total", "method" => "vcc").increment(1);
    // Nobody may be listening.
    drop(events.send(Event::Compacted { tokens, bytes }));
    if let Some(effort) = last_effort(history) {
        session.append(&Entry::Effort(effort))?;
    }
    // The model no longer sees what it has read.
    toolbox.restore(&session.context()?);
    Ok(())
}

/// What a compaction of `history`, a whole session with these children, stores under `limit`.
pub(crate) fn stored(history: &[Record], children: &[Child], limit: u64) -> String {
    // A limit in tokens, taken as bytes, leaves a view far enough below it.
    let max_bytes = usize::try_from(limit).map_or(MOST_BYTES, |limit| limit.min(MOST_BYTES));
    let mut text = HEADER.to_owned();
    if !children.is_empty() {
        // The results of the calls that started them had their numbers, and are removed.
        let lines: Vec<String> = children
            .iter()
            .map(|child| format!("- session {}: {}\n", child.id, child.task))
            .collect();
        text.push_str("\nThis session started others:\n");
        text.push_str(&lines.concat());
    }
    text.push('\n');
    text.push_str(&view(history, max_bytes));
    text
}

/// The text of `content`, or the type of a media.
fn shown(content: &Content) -> Cow<'_, str> {
    match *content {
        Content::Text(ref text) => Cow::Borrowed(text),
        Content::Media { ref mime, .. } => Cow::Owned(format!("[{mime}]")),
    }
}

/// What the user sent: the media, and the first text. The later texts are fi's notes of changed
/// files, out of date by now.
fn sent(content: &[Content]) -> Vec<Cow<'_, str>> {
    let mut first = true;
    content
        .iter()
        .filter(|piece| match **piece {
            Content::Text(_) => mem::take(&mut first),
            Content::Media { .. } => true,
        })
        .map(shown)
        .collect()
}

/// What is kept of each entry that is a report. As the output of a call, one that was read leaves
/// only its heading.
fn reports(history: &[Record]) -> Vec<Option<String>> {
    // Where the entries after the last response start.
    let unread: usize = history
        .iter()
        .rposition(|record| matches!(record.entry, Entry::Assistant { .. }))
        .map_or(0, |at| at.saturating_add(1));
    history
        .iter()
        .enumerate()
        .map(|(at, record)| match record.entry {
            Entry::Report(ref report) if at >= unread => Some(report.to_string()),
            Entry::Report(ref report) => Some(report.heading()),
            Entry::User(_)
            | Entry::Assistant { .. }
            | Entry::Results(_)
            | Entry::Effort(_)
            | Entry::Compaction(_) => None,
        })
        .collect()
}

/// The view of `history`, made of its entries and never of an earlier view.
fn view(history: &[Record], max_bytes: usize) -> String {
    // The results the model has not read, when the session ends with them, but for the reports that
    // came after.
    let last = history.iter().rfind(|record| {
        !matches!(
            record.entry,
            Entry::Effort(_) | Entry::Compaction(_) | Entry::Report(_)
        )
    });
    let (unread_in, unread): (Option<i64>, Vec<(&CallId, Cow<'_, str>)>) = match last {
        Some(&Record {
            id,
            entry: Entry::Results(ref results),
            ..
        }) => {
            let outputs = results.iter().flat_map(|result| {
                let call = &result.call;
                result.content.iter().map(move |piece| match *piece {
                    Content::Text(ref text) => (call, Cow::Borrowed(text.as_str())),
                    // The call is just above it.
                    Content::Media { ref mime, .. } => {
                        let line = format!("[{mime}, not seen yet: call the tool again]");
                        (call, Cow::Owned(line))
                    }
                })
            });
            (Some(id), outputs.collect())
        }
        _ => (None, Vec::new()),
    };
    let users: Vec<Vec<Cow<'_, str>>> = history
        .iter()
        .map(|record| match record.entry {
            Entry::User(ref content) => sent(content),
            Entry::Assistant { .. }
            | Entry::Results(_)
            | Entry::Effort(_)
            | Entry::Compaction(_)
            | Entry::Report(_) => Vec::new(),
        })
        .collect();
    let reports: Vec<Option<String>> = reports(history);

    let mut items: Vec<Item<'_>> = Vec::new();
    for (at, ((record, user), report)) in history.iter().zip(&users).zip(&reports).enumerate() {
        let id = record.id;
        match record.entry {
            Entry::User(_) => items.extend(user.iter().map(|text| Item {
                id,
                kind: Kind::User(text),
            })),
            Entry::Assistant { ref parts, .. } => {
                // The results of its calls are in the next entry.
                let (answered_in, results): (Option<i64>, &[ToolResult]) =
                    match history.get(at.saturating_add(1)) {
                        Some(&Record {
                            id,
                            entry: Entry::Results(ref results),
                            ..
                        }) => (Some(id), results),
                        _ => (None, &[]),
                    };
                for part in parts {
                    match *part {
                        Part::Text(ref text) => items.push(Item {
                            id,
                            kind: Kind::Assistant(text),
                        }),
                        Part::Call(ref call) => {
                            let failed = results
                                .iter()
                                .any(|result| result.call == call.id && result.failed);
                            items.push(Item {
                                id,
                                kind: Kind::Call {
                                    name: &call.name,
                                    input: call.input.get(),
                                    failed,
                                },
                            });
                            if let Some(results_id) = unread_in
                                && answered_in == unread_in
                            {
                                let outputs = unread.iter().filter(|output| *output.0 == call.id);
                                items.extend(outputs.map(|output| Item {
                                    id: results_id,
                                    kind: Kind::Output(&output.1),
                                }));
                            }
                        }
                    }
                }
            }
            Entry::Report(_) => items.extend(report.as_deref().map(|text| Item {
                id,
                kind: Kind::Output(text),
            })),
            Entry::Results(_) | Entry::Effort(_) | Entry::Compaction(_) => {}
        }
    }
    fi_compaction::view(&items, max_bytes)
}
