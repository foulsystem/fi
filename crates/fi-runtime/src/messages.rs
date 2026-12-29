// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The messages of the user: how they wait while the loop runs, and how each is stored.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use fi_core::{Cancel, Content, Entry, Event, Events, Journal as _};
use fi_extension::Extensions;
use fi_store::{Session, StoreError};

use crate::{
    Extended,
    compact::{self, Limits},
    toolbox::{self, Toolbox},
};

#[cfg(test)]
mod tests;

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
    // An `Arc` tells one message from another of the same text.
    now: VecDeque<Arc<str>>,
    end: VecDeque<Arc<str>>,
}

impl Lists {
    fn list(&mut self, when: When) -> &mut VecDeque<Arc<str>> {
        match when {
            When::Now => &mut self.now,
            When::End => &mut self.end,
        }
    }
}

impl Queue {
    /// Adds a message.
    pub fn push(&self, when: When, text: String) {
        self.lists().list(when).push_back(text.into());
    }

    /// The messages that wait, without taking them, each with its [`When`]: those for now first,
    /// each list in order.
    pub fn waiting(&self) -> Vec<(When, String)> {
        let lists = self.lists();
        let now = lists.now.iter().map(|message| (When::Now, message));
        let end = lists.end.iter().map(|message| (When::End, message));
        now.chain(end)
            .map(|(when, message)| (when, String::from(&**message)))
            .collect()
    }

    /// Takes back every message that is not stored: those for now first, each list in order.
    pub fn take(&self) -> Vec<String> {
        let Lists { now, end } = std::mem::take(&mut *self.lists());
        now.into_iter()
            .chain(end)
            .map(|message| String::from(&*message))
            .collect()
    }

    /// The message that is sent next among those for `when`.
    pub(crate) fn first(&self, when: When) -> Option<Arc<str>> {
        self.lists().list(when).front().map(Arc::clone)
    }

    /// Calls `store` if `message` still is the first for `when`, as it may have been taken back.
    /// It leaves its list once stored, and cannot be taken back meanwhile. `store` is told whether
    /// it is the last of those sent together, and the same is returned.
    fn remove_stored<E>(
        &self,
        when: When,
        message: &Arc<str>,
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

/// Stores the messages that are sent together for `when`, each as an entry of its own, after a
/// compaction if the context passed a limit. Says whether one was stored. A cancel stops it, and
/// the rest waits on.
pub(crate) async fn send(
    session: &mut Session,
    tools: &Extended<'_, Toolbox>,
    limits: Limits,
    user: User<'_>,
    when: When,
) -> Result<bool, StoreError> {
    if *user.cancel.borrow() || user.queue.first(when).is_none() {
        return Ok(false);
    }
    compact::when_passed(session, tools.tools, limits, user.events)?;
    let mut sent = false;
    while !*user.cancel.borrow()
        && let Some(message) = user.queue.first(when)
    {
        let text = input(tools.extensions, &message, user.cancel).await;
        tools.tools.look().await;
        let stored = user.queue.remove_stored(when, &message, |last| {
            store(session, tools.tools, user.events, text, last)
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

/// Stores `text` as a message of the user, with the notes of the files that changed since the model
/// saw them if `notes`, and says so.
pub(crate) fn store(
    session: &mut Session,
    toolbox: &Toolbox,
    events: &Events,
    text: String,
    notes: bool,
) -> Result<(), StoreError> {
    let mut content = vec![Content::Text(text.clone())];
    if notes {
        content.extend(toolbox.notes());
    }
    session.append(&Entry::User(content.clone()))?;
    // Once they are stored: the state holds nothing that is not.
    toolbox.noted(&content);
    drop(events.send(Event::Sent(text)));
    Ok(())
}
