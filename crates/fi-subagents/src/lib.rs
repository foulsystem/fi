// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sessions that work for another one: its children. The model of the parent starts them with the
//! tool `delegate`, and gets a report from each when it ends.
//!
//! [`Agent`] is how one child runs. All the rest is the same for every agent, and one task owns it:
//! who is the parent of whom, how many work at once, the reports and the stops.

mod contract;
mod local;
mod tool;
mod tree;

pub use contract::{Agent, BoxFuture, Child, New, Open, Opened, Refused};
pub use local::{Local, Made};
pub use tree::{Runner, Subagents};
