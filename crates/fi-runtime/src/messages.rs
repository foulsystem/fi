// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The messages of the user and the reports of children: how they wait while the loop runs, and how
//! each is stored.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use fi_core::{
    Cancel, Content, Ended, Entry, Event, Events, Journal as _, Outcome, Provider, Report,
};
use fi_extension::Extensions;
use fi_store::{Session, StoreError};
use tokio::sync::Notify;

use crate::{
    Extended,
    compact::{self, Limits},
    toolbox::{self, Toolbox},
};

#[cfg(test)]
mod tests;

/// How the text of a command of the user starts in the message that it is part of.
pub(crate) const TOLD: &str = "The user ran `";

/// A command the user ran in the shell of the model, which the model is told with the next message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserCommand {
    /// As the user wrote it.
    pub command: String,
    /// What it printed, saved and cut as that of `nu`, and why it was stopped.
    pub output: String,
    /// Whether it failed, or was stopped.
    pub failed: bool,
}

impl UserCommand {
    /// The text the model reads.
    fn told(&self) -> String {
        let failed = if self.failed { ", which failed" } else { "" };
        format!("{TOLD}{}`{failed}:\n{}", self.command, self.output)
    }
}

/// A message of the user: what they wrote, and the commands they ran before it. It is stored as one
/// entry: the text, one text per command, then the notes of the changed files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// What the user wrote.
    pub text: String,
    /// The commands they ran before it, in order.
    pub commands: Vec<UserCommand>,
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Self {
            text,
            commands: Vec::new(),
        }
    }
}

/// What [`prompt`](crate::prompt) shares with the side of the user.
#[derive(Debug, Clone, Copy)]
pub struct User<'a> {
    /// Where it says what happens.
    pub events: &'a Events,
    /// Stops it once `true`.
    pub cancel: &'a Cancel,
    /// The messages to send while it runs.
    pub queue: &'a Queue,
}

/// When a message that waits is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// After the results of the calls that run, or else once the model is done, as a report is.
    Now,
    /// Once the model is done and no message waits for now.
    End,
}

/// The messages of the user and the reports of children that wait to be sent.
/// [`prompt`](crate::prompt) sends them, while another task may add some or take messages back. It
/// does not return with an answer while a child works, unless the queue is [`Self::returning`].
#[derive(Debug, Default)]
pub struct Queue {
    /// Whether a prompt returns while a child works.
    returns: bool,
    lists: Mutex<Lists>,
    /// Tells the prompt that waits that there is something new.
    changed: Notify,
}

#[derive(Debug, Default)]
struct Lists {
    // An `Arc` tells one message from another that says the same.
    now: VecDeque<Arc<Message>>,
    end: VecDeque<Arc<Message>>,
    reports: Vec<Report>,
    /// How many children work, each of which is to report.
    working: usize,
    /// What the last prompt that was done left of its turns.
    turns: Option<u32>,
}

impl Lists {
    fn list(&mut self, when: When) -> &mut VecDeque<Arc<Message>> {
        match when {
            When::Now => &mut self.now,
            When::End => &mut self.end,
        }
    }
}

impl Queue {
    /// A queue whose prompts return while children work. Who made it waits for the reports, with
    /// [`Self::woken`].
    #[must_use]
    pub fn returning() -> Self {
        Self {
            returns: true,
            ..Self::default()
        }
    }

    /// Waits between two prompts for a report that a session goes on with by itself. That of a child
    /// that was stopped is none: it is sent with what comes next.
    pub async fn woken(&self) {
        let wakes = |report: &Report| report.ended != Ended::Stopped;
        while !self.lists().reports.iter().any(wakes) {
            self.changed.notified().await;
        }
    }

    /// The turns of a prompt without a message: what the one before left of them, else `all`.
    pub(crate) fn turns(&self, all: u32) -> u32 {
        self.lists().turns.unwrap_or(all)
    }

    pub(crate) fn keep_turns(&self, left: u32) {
        self.lists().turns = Some(left);
    }

    /// Adds a message.
    pub fn push(&self, when: When, message: Message) {
        self.lists().list(when).push_back(Arc::new(message));
        self.changed.notify_one();
    }

    /// Says that a child starts to work: [`Self::report`] comes later.
    pub fn child_works(&self) {
        let mut lists = self.lists();
        lists.working = lists.working.saturating_add(1);
    }

    /// Adds the report of a child that no longer works.
    pub fn report(&self, report: Report) {
        let mut lists = self.lists();
        lists.working = lists.working.saturating_sub(1);
        lists.reports.push(report);
        drop(lists);
        self.changed.notify_one();
    }

    /// Adds the reports of children that ended before this queue was there.
    pub fn owe(&self, reports: Vec<Report>) {
        self.lists().reports.extend(reports);
        self.changed.notify_one();
    }

    /// The texts of the messages that wait, without taking them, each with its [`When`]: those for
    /// now first, each list in order.
    pub fn waiting(&self) -> Vec<(When, String)> {
        let lists = self.lists();
        let now = lists.now.iter().map(|message| (When::Now, message));
        let end = lists.end.iter().map(|message| (When::End, message));
        now.chain(end)
            .map(|(when, message)| (when, message.text.clone()))
            .collect()
    }

    /// Takes back every message that is not stored: those for now first, each list in order. The
    /// reports stay, as the user did not write them.
    pub fn take(&self) -> Vec<Message> {
        let mut lists = self.lists();
        let now = std::mem::take(&mut lists.now);
        let end = std::mem::take(&mut lists.end);
        now.into_iter()
            .chain(end)
            .map(Arc::unwrap_or_clone)
            .collect()
    }

    /// The message that is sent next among those for `when`.
    pub(crate) fn first(&self, when: When) -> Option<Arc<Message>> {
        self.lists().list(when).front().map(Arc::clone)
    }

    /// Whether a message or a report is to be sent before the model goes on.
    pub(crate) fn interrupts(&self) -> bool {
        let lists = self.lists();
        !lists.now.is_empty() || !lists.reports.is_empty()
    }

    /// Takes the reports that are not stored.
    pub fn take_reports(&self) -> Vec<Report> {
        std::mem::take(&mut self.lists().reports)
    }

    /// Once the model is done: waits until there is something to send, while a child works. Else
    /// says how the prompt ends.
    pub async fn wait(&self, cancel: &Cancel) -> Option<Outcome> {
        loop {
            {
                let lists = self.lists();
                let left = lists.working > 0 && !self.returns;
                let told = !left && lists.reports.is_empty();
                if *cancel.borrow() {
                    return Some(if told {
                        Outcome::Done
                    } else {
                        Outcome::Cancelled
                    });
                }
                if !lists.reports.is_empty() || !lists.now.is_empty() || !lists.end.is_empty() {
                    return None;
                }
                if told {
                    return Some(Outcome::Done);
                }
            }
            tokio::select! {
                biased;
                () = toolbox::cancelled(cancel) => return Some(Outcome::Cancelled),
                () = self.changed.notified() => {}
            }
        }
    }

    /// Calls `store` if `message` still is the first for `when`, as it may have been taken back.
    /// It leaves its list once stored, and cannot be taken back meanwhile. `store` is told whether
    /// it is the last of those sent together, and the same is returned.
    fn remove_stored<E>(
        &self,
        when: When,
        message: &Arc<Message>,
        store: impl FnOnce(bool) -> Result<(), E>,
    ) -> Result<Option<bool>, E> {
        let mut lists = self.lists();
        let waiting = lists.list(when);
        if !waiting
            .front()
            .is_some_and(|first| Arc::ptr_eq(first, message))
        {
            return Ok(None);
        }
        // All those for now are sent together, one for the end alone.
        let last = match when {
            When::Now => waiting.len() == 1,
            When::End => true,
        };
        store(last)?;
        waiting.pop_front();
        Ok(Some(last))
    }

    fn lists(&self) -> MutexGuard<'_, Lists> {
        self.lists.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Stores what is sent together to `provider` for `when`, each as an entry of its own, after a
/// compaction if the context passed a limit: the messages, and before those for now the reports. Says
/// whether one was stored. A message starts the `turns` again, a report does not: else a session that
/// only delegates would never end. A cancel stops it, and the rest waits on.
pub(crate) async fn send(
    session: &mut Session,
    tools: &Extended<'_, Toolbox>,
    provider: &impl Provider,
    limits: Limits,
    user: User<'_>,
    when: When,
    turns: &mut u32,
) -> Result<bool, StoreError> {
    let waits = match when {
        When::Now => user.queue.interrupts(),
        When::End => user.queue.first(when).is_some(),
    };
    if *user.cancel.borrow() || !waits {
        return Ok(false);
    }
    compact::when_passed(session, tools.tools, provider, limits, user.events)?;
    let mut sent = when == When::Now && tell(session, tools.tools, user)?;
    while !*user.cancel.borrow()
        && let Some(message) = user.queue.first(when)
    {
        let changed = Message {
            text: input(tools.extensions, &message.text, user.cancel).await,
            commands: message.commands.clone(),
        };
        tools.tools.look().await;
        let stored = user.queue.remove_stored(when, &message, |last| {
            store(session, tools.tools, user.events, changed, last)
        })?;
        if let Some(last) = stored {
            sent = true;
            *turns = limits.turns;
            if last {
                break;
            }
        }
    }
    Ok(sent)
}

/// Stores every report that waits, and says whether there was one. It is not cut in the store of the
/// child, which still has all of it if this one is not stored.
pub(crate) fn tell(
    session: &mut Session,
    toolbox: &Toolbox,
    user: User<'_>,
) -> Result<bool, StoreError> {
    let reports = user.queue.take_reports();
    let told = !reports.is_empty();
    for mut report in reports {
        report.text = toolbox.cut(report.text);
        session.append(&Entry::Report(report.clone()))?;
        drop(user.events.send(Event::Report(report)));
    }
    Ok(told)
}

/// `text` as the extensions change it, or as written if the user cancels meanwhile.
pub(crate) async fn input(extensions: &Extensions, text: &str, cancel: &Cancel) -> String {
    tokio::select! {
        biased;
        // The loop stops at once.
        () = toolbox::cancelled(cancel) => text.to_owned(),
        changed = extensions.input(text.to_owned()) => changed,
    }
}

/// Stores `message`, with the notes of the files that changed since the model saw them if `notes`,
/// and says so.
pub(crate) fn store(
    session: &mut Session,
    toolbox: &Toolbox,
    events: &Events,
    message: Message,
    notes: bool,
) -> Result<(), StoreError> {
    let Message { text, commands } = message;
    let mut content = vec![Content::Text(text.clone())];
    content.extend(commands.iter().map(|command| Content::Text(command.told())));
    if notes {
        content.extend(toolbox.notes());
    }
    session.append(&Entry::User(content.clone()))?;
    // Once they are stored: the state holds nothing that is not.
    toolbox.noted(&content);
    drop(events.send(Event::Sent(text)));
    Ok(())
}
