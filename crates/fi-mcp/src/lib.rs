// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tools of MCP servers, as an extension of fi. Nothing else of MCP is supported.
//!
//! [`Servers`] starts a local server or reaches a remote one when its tools are listed or called.

mod definition;
mod schema;
mod server;
mod servers;

pub use crate::{
    server::{Name, Server, ServerError, Value},
    servers::{Host, Listed, Servers},
};

#[cfg(test)]
mod tests;
