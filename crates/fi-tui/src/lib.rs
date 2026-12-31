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
mod conversation;
mod diff;
mod editor;
mod footer;
mod list;
mod log;
mod markdown;
mod menu;
mod print;
mod prompt;
mod review;
mod search;
mod side;
mod table;
mod term;
#[cfg(test)]
mod tests;
mod text;
mod theme;
mod tools;
mod transcript;
mod tree;
mod turn;
mod view;

use std::time::SystemTime;

use fi_core::{Effort, Entry, Event};

pub use crate::{
    footer::Footer,
    list::{AgentRow, ContextRow, ModelRow, SessionRow},
    review::{ReviewFile, ReviewKind, ReviewLine, ReviewSign},
    side::SideNews,
    table::{TableCell, TableData},
    term::{Error, restore, run},
    tree::TreeEntry,
};

/// What the UI is told.
#[derive(Debug)]
pub enum Update {
    /// The stored conversation, which takes the place of the one shown, each entry with the time
    /// it was stored.
    Entries(Vec<(SystemTime, Entry)>),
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
    /// The work ended with an answer, and not by an error, a cancel or a limit: its turn is
    /// folded.
    Finished,
    /// What the footer shows.
    Footer(Footer),
    /// Something fi says.
    Notice(String),
    /// Something that failed.
    Error(String),
    /// Text to put back in the prompt.
    Restore(String),
    /// The oldest command of the user that had no output yet ended.
    ShellRan {
        /// What it wrote.
        output: String,
        /// It did not succeed.
        failed: bool,
    },
    /// The files of the working directory, asked for by [`Command::Files`].
    Files(Vec<String>),
    /// What changed in the files, asked for by [`Command::Review`]. Without a file, nothing is
    /// opened.
    Review(Vec<ReviewFile>),
    /// The sessions, asked for by [`Command::Sessions`].
    Sessions(Vec<SessionRow>),
    /// The models, asked for by [`Command::Models`].
    Models {
        /// Those that are stored.
        models: Vec<ModelRow>,
        /// The provider is still asked for them.
        loading: bool,
    },
    /// What happens to the side question of this number, asked by [`Command::Side`].
    Side {
        /// The number it was asked with.
        id: u64,
        /// What happens.
        news: SideNews,
    },
    /// The last side question is of a session that was left.
    SideForgotten,
    /// What fills the context, asked for by [`Command::Context`].
    Context {
        /// The largest first.
        rows: Vec<ContextRow>,
        /// The tokens a compaction would leave. None when there is nothing to compact.
        compaction: Option<u64>,
    },
    /// The sessions that work or worked for this one, asked for by [`Command::Agents`].
    Agents(Vec<AgentRow>),
    /// What one of them did, asked for by [`Command::Log`].
    Log {
        /// Which one, and how it is now.
        agent: AgentRow,
        /// Its entries, each with the time it was stored.
        entries: Vec<(SystemTime, Entry)>,
        /// These are all of them, and not only those stored since the last ones.
        whole: bool,
    },
    /// The results that are tables, oldest first, asked for by [`Command::Tables`].
    Tables(Vec<TableData>),
    /// The entries of the session on all its branches, asked for by [`Command::Tree`].
    Tree {
        /// In the order they were stored.
        entries: Vec<TreeEntry>,
        /// The number of the one the session stands at.
        head: Option<i64>,
    },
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
    /// Ask for fast mode from the next prompt on, or no more.
    Fast,
    /// Compact the conversation now.
    Compact,
    /// Start a new session.
    New,
    /// Run a command of the user in the shell of the model. Its output is sent with the next
    /// message if `told`.
    Shell {
        /// What to run.
        command: String,
        /// Its output is for the model.
        told: bool,
    },
    /// Stop the command of the user that runs.
    StopShell,
    /// List the files of the working directory, as [`Update::Files`].
    Files,
    /// List the sessions, as [`Update::Sessions`].
    Sessions,
    /// Carry on with this session.
    Resume(i64),
    /// List the models, as [`Update::Models`].
    Models,
    /// Ask this model from the next prompt on.
    Model(String),
    /// Show the entries of the session, as [`Update::Tree`].
    Tree,
    /// Go back to after the entry of this number, or before the first one.
    Branch(Option<i64>),
    /// Show what changed in the files since the last prompt, as [`Update::Review`].
    Review,
    /// Ask a question beside the conversation, answered by [`Update::Side`].
    Side {
        /// What its news are given back with.
        id: u64,
        /// The question.
        question: String,
    },
    /// Stop the side question under way.
    StopSide,
    /// Stop the sessions that work for this one.
    StopChildren,
    /// List the sessions that work or worked for this one, as [`Update::Agents`], and again as they
    /// go on.
    Agents,
    /// Show what this one of them does, as [`Update::Log`], in place of the list.
    Log(i64),
    /// Neither the list nor a log is shown any more.
    LeaveAgents,
    /// Say what fills the context, as [`Update::Context`].
    Context,
    /// Show the results that are tables, as [`Update::Tables`].
    Tables,
    /// The UI ends.
    Quit,
}
