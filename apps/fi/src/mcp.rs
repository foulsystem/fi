// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The servers of `mcp.toml`. Only this module knows whether fi is built with them: the feature
//! `mcp`.

#[cfg(not(feature = "mcp"))]
mod absent;
#[cfg(feature = "mcp")]
mod present;

use fi_core::ToolSpec;
use fi_store::Session;

#[cfg(not(feature = "mcp"))]
pub(crate) use absent::{Command, Listed, McpError, Servers, new, run};
#[cfg(feature = "mcp")]
pub(crate) use present::{Command, Listed, McpError, Servers, new, run};

/// The name of the file, in the user's directory.
const FILE: &str = "mcp.toml";

/// The tools `session` started with, which it keeps. None for one of another agent, which has none yet.
pub(crate) fn stored(session: &Session) -> Option<Vec<ToolSpec>> {
    (!session.is_foreign()).then(|| session.preamble().tools.to_vec())
}

/// The tools of a session: the `stored` ones, for which no server starts before a call, or those
/// that `servers` have now.
pub(crate) async fn tools(servers: Option<&Servers>, stored: Option<Vec<ToolSpec>>) -> Listed {
    match (servers, stored) {
        (Some(_), Some(specs)) => Listed {
            specs,
            left: Vec::new(),
        },
        (Some(servers), None) => servers.list().await,
        (None, _) => Listed::default(),
    }
}
