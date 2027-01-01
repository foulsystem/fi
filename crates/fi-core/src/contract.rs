// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The loop's contracts: what a provider, a set of tools and a journal must do.

use std::{error::Error, future::Future, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::{
    entry::{Call, Content, Entry, Part, ProviderId, Report, Usage},
    record::{Lines, ToolRun, Tries, Try},
};

/// A model behind an API.
pub trait Provider {
    /// Why a turn failed.
    type Error: Error + Send + Sync + 'static;

    /// Names the format of `native`.
    fn id(&self) -> ProviderId;

    /// The model that answers, as the provider names it.
    fn model(&self) -> &str;

    /// Whether its cache only holds for the effort it was written with. Not by default.
    fn cache_needs_same_effort(&self) -> bool {
        false
    }

    /// Whether the next request asks for its fast mode, which has a cache of its own. Not by
    /// default.
    fn fast(&self) -> bool {
        false
    }

    /// Asks for one response. Dropping the future cancels the request.
    fn turn(
        &self,
        request: Request<'_>,
        events: &Events,
    ) -> impl Future<Output = Result<Turn, Self::Error>> + Send;
}

/// The tools a model may call.
pub trait Tools {
    /// What the model is told about them, always in the same order.
    fn specs(&self) -> &[ToolSpec];

    /// Runs a call. Never fails: a failure is an output the model reads.
    fn run(&self, call: &Call, cancel: &Cancel) -> impl Future<Output = ToolOutput> + Send;

    /// Learns what is stored for a call that ran: the call as the model wrote it, and its output
    /// as the model reads it. Does nothing by default.
    fn seen(&self, _call: &Call, _output: &ToolOutput) {}
}

/// The entries of one session.
pub trait Journal {
    /// Why the entries could not be read or stored.
    type Error: Error + Send + Sync + 'static;

    /// The entries the model sees, oldest first.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    fn context(&self) -> Result<Vec<Entry>, Self::Error>;

    /// Stores an entry at the end, durably.
    ///
    /// # Errors
    ///
    /// When it cannot be stored.
    fn append(&mut self, entry: &Entry) -> Result<(), Self::Error>;

    /// Stores the requests of one turn. `replied` says that its reply is the last stored entry,
    /// which the last try without a failure is linked to. Does nothing by default.
    ///
    /// # Errors
    ///
    /// When they cannot be stored.
    fn tries(&mut self, _tries: &[Try], _replied: bool) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Stores the calls that ran, whose results are the last stored entry. Does nothing by
    /// default.
    ///
    /// # Errors
    ///
    /// When they cannot be stored.
    fn calls(&mut self, _calls: &[ToolRun]) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// What starts every request of a session, unchanged from the first to the last.
#[derive(Debug, Clone, Copy)]
pub struct Preamble<'a> {
    /// Names the session to the provider.
    pub session: Uuid,
    /// The system prompt.
    pub system: &'a str,
    /// The tools, in the order they were stored.
    pub tools: &'a [ToolSpec],
}

/// What a provider needs for one response.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The start of the request.
    pub preamble: Preamble<'a>,
    /// The conversation. Every call in it has its result.
    pub entries: &'a [Entry],
    /// Where the provider puts each request it sends for the response, the failed ones too.
    pub tries: &'a Tries,
}

/// What the model knows about a tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Its name.
    pub name: String,
    /// When and how to use it.
    pub description: String,
    /// The JSON Schema of its input.
    pub input: Box<RawValue>,
    /// Whether the model only sees the definition once it searches for it, which keeps many tools
    /// out of the context. A provider without such a search sends it as any other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deferred: bool,
}

/// What a tool returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    /// What the model reads.
    pub content: Vec<Content>,
    /// Whether the tool failed.
    pub failed: bool,
    /// What the call did.
    pub effect: Effect,
}

/// What a call did, beyond what the model reads of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Nothing ran: the call was refused before it reached its tool.
    Refused,
    /// The tool ran.
    Ran,
    /// The tool ran and changed the lines of a file.
    Changed(Lines),
}

/// One response.
#[derive(Debug)]
pub struct Turn {
    /// The response in neutral form, without reasoning.
    pub parts: Vec<Part>,
    /// The response as the provider wants it back.
    pub native: Box<RawValue>,
    /// Why it ended.
    pub stop: Stop,
    /// What it cost.
    pub usage: Usage,
}

/// Why a response ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The model is done.
    Done,
    /// It wants the calls in `parts` run.
    Tools,
    /// It stopped partway through the provider's own tools. Send the turn back to continue.
    Pause,
    /// It reached the output limit.
    Length,
    /// It declined.
    Refusal,
}

/// Something to show while the loop runs.
#[derive(Debug, Clone)]
pub enum Event {
    /// A piece of visible text.
    Text(String),
    /// A call is about to run.
    Call(Call),
    /// A message of the user was stored, with this text.
    Sent(String),
    /// What became of a child was stored.
    Report(Report),
    /// The last call ended.
    Ran(ToolOutput),
    /// A piece of the readable thinking of the model, never empty.
    Thinking(String),
    /// A request failed and is about to be sent again. Nothing of the failed try is kept, not even
    /// the text and the thinking it showed.
    Retry {
        /// Why it failed.
        reason: String,
        /// How long until the next try.
        wait: Duration,
    },
    /// The provider refused its fast mode. The request is sent again at once without it, as are
    /// those after it.
    Slowed {
        /// Why it was refused.
        reason: String,
    },
    /// A response ended.
    Usage(Usage),
    /// A compaction was stored.
    Compacted {
        /// The size of the context it replaces.
        tokens: u64,
        /// The size of what replaces it.
        bytes: usize,
    },
    /// The provider says the start of the request changed, so the cache was lost.
    CacheMiss {
        /// What changed, in the provider's words.
        reason: String,
        /// About how many tokens were sent again.
        tokens: u64,
    },
    /// A model declined, and another one goes on with the response. What was shown stays.
    Fallback {
        /// The model that declined.
        from: String,
        /// The one that goes on.
        to: String,
        /// The kind of request it declined, in the provider's words.
        category: Option<String>,
    },
    /// The provider declined to answer, and may say why.
    Refused {
        /// The kind of request it declined, in the provider's words.
        category: Option<String>,
        /// Its explanation, which is not stable text.
        explanation: Option<String>,
        /// The model that would have gone on, had it not been too busy.
        busy: Option<String>,
    },
}

/// Where events go.
pub type Events = mpsc::UnboundedSender<Event>;

/// Turns true when the user cancels, and stays so. Dropping the sender cancels too.
pub type Cancel = watch::Receiver<bool>;

/// What the loop shares with the side of the user.
#[derive(Debug)]
pub struct UserSide<'a, W> {
    /// Where what happens is told.
    pub events: &'a Events,
    /// Turns true when the user cancels.
    pub cancel: &'a Cancel,
    /// Says whether a message of the user waits to be sent after the results of calls.
    pub waiting: W,
}

/// Why the loop returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The model is done.
    Done,
    /// It reached the output limit.
    Length,
    /// It declined.
    Refusal,
    /// The user cancelled.
    Cancelled,
    /// The context passed the limit. Compact it, then call the loop again.
    ContextFull,
    /// No turns are left.
    MaxTurns,
    /// A message of the user waits. Store it, then call the loop again.
    Waiting,
}

/// Why the loop failed.
#[derive(Debug, thiserror::Error)]
pub enum LoopError<P: Error + 'static, J: Error + 'static> {
    /// The provider gave no response.
    #[error("the model did not answer")]
    Provider(#[source] P),
    /// The journal failed.
    #[error("the session could not be saved")]
    Journal(#[source] J),
}

/// How far one call of the loop may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Turns left for this prompt. The loop counts it down.
    pub turns: u32,
    /// The context size, in tokens, above which the loop returns `ContextFull`.
    pub context: u64,
}
