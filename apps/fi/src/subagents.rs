// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sessions that work for another one. Only this module knows whether fi is built with them: the
//! feature `subagents`.

#[cfg(not(feature = "subagents"))]
mod absent;
#[cfg(feature = "subagents")]
mod present;

#[cfg(not(feature = "subagents"))]
pub(crate) use absent::{Subagents, new, run};
#[cfg(feature = "subagents")]
pub(crate) use present::{Subagents, new, run};
