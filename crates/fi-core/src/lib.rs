// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a session is made of.

mod agent;
mod catalog;
mod contract;
mod entry;
mod record;

pub use agent::run;
pub use catalog::{Catalog, Cost, Model, Money, Price};
pub use contract::{
    Cancel, Effect, Event, Events, Journal, Limits, LoopError, Outcome, Preamble, Provider,
    Request, Stop, ToolOutput, ToolSpec, Tools, Turn, UserSide,
};

pub use entry::{
    Call, CallId, Compaction, Content, Effort, Ended, Entry, Origin, Part, ProviderId, Report,
    ToolResult, Usage,
};
pub use record::{
    CacheMiss, ErrorName, Failure, Foreign, Lines, Quota, Reported, Running, Tokens, ToolRun,
    Tries, Try,
};
