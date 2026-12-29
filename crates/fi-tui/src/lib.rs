// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A fullscreen terminal UI for a conversation.
//!
//! It owns the terminal and knows nothing of providers, sessions or files of the agent: it shows
//! what comes in as [`Update`]s and says what the user asks for as [`Command`]s. [`run`] is all
//! there is to call.

mod app;
mod block;
mod clipboard;
mod diff;
mod editor;
mod footer;
mod markdown;
mod print;
mod prompt;
mod search;
mod term;
#[cfg(test)]
mod tests;
mod text;
mod theme;
mod tools;
mod transcript;
mod view;

use fi_core::{Effort, Entry, Event};

pub use crate::{
    footer::Footer,
    term::{Error, restore, run},
};

/// What the UI is told.
#[derive(Debug)]
pub enum Update {
    /// The stored conversation, which takes the place of the one shown.
    Entries(Vec<Entry>),
    /// Something that happens while fi works.
    Event(Event),
    /// The messages that wait to be sent.
    Waiting {
        /// Those that go out after the calls of the response.
        now: Vec<String>,
        /// Those that go out once the work is done.
        end: Vec<String>,
    },
    /// Whether fi works.
    Working(bool),
    /// What the footer shows.
    Footer(Footer),
    /// Something fi says.
    Notice(String),
    /// Something that failed.
    Error(String),
    /// Text to put back in the prompt.
    Restore(String),
}

/// What the user asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Send a message, after the calls of the current response if fi works.
    Send(String),
    /// Send a message once the work is done.
    SendAtEnd(String),
    /// Put the messages that wait back in the prompt.
    TakeBack,
    /// Stop the work.
    Stop,
    /// Use this effort from the next prompt on.
    Effort(Effort),
    /// Compact the conversation now.
    Compact,
    /// Start a new session.
    New,
    /// The UI ends.
    Quit,
}
