// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The messages of the user: how they wait while the loop runs, and how each is stored.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use fi_core::{Cancel, Content, Entry, Event, Events, Journal as _, Provider};
use fi_extension::Extensions;
use fi_store::{Session, StoreError};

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
    /// After the results of the calls that run, or else once the model is done.
    Now,
    /// Once the model is done and no message waits for now.
    End,
}

/// The messages of the user that wait to be sent. [`prompt`](crate::prompt) sends them, while
/// another task may add some or take them back.
#[derive(Debug, Default)]
pub struct Queue(Mutex<Lists>);

#[derive(Debug, Default)]
struct Lists {
    // An `Arc` tells one message from another that says the same.
    now: VecDeque<Arc<Message>>,
    end: VecDeque<Arc<Message>>,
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
    /// Adds a message.
    pub fn push(&self, when: When, message: Message) {
        self.lists().list(when).push_back(Arc::new(message));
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

    /// Takes back every message that is not stored: those for now first, each list in order.
    pub fn take(&self) -> Vec<Message> {
        let Lists { now, end } = std::mem::take(&mut *self.lists());
        now.into_iter()
            .chain(end)
            .map(Arc::unwrap_or_clone)
            .collect()
    }

    /// The message that is sent next among those for `when`.
    pub(crate) fn first(&self, when: When) -> Option<Arc<Message>> {
        self.lists().list(when).front().map(Arc::clone)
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
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Stores the messages that are sent together to `provider` for `when`, each as an entry of its own,
/// after a compaction if the context passed a limit. Says whether one was stored. A cancel stops it, and
/// the rest waits on.
pub(crate) async fn send(
    session: &mut Session,
    tools: &Extended<'_, Toolbox>,
    provider: &impl Provider,
    limits: Limits,
    user: User<'_>,
    when: When,
) -> Result<bool, StoreError> {
    if *user.cancel.borrow() || user.queue.first(when).is_none() {
        return Ok(false);
    }
    compact::when_passed(session, tools.tools, provider, limits, user.events)?;
    let mut sent = false;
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
            if last {
                break;
            }
        }
    }
    Ok(sent)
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
