// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What stands for `fi-mcp` in a fi without it: servers that have no value.

use std::{future::Ready, path::Path};

use clap::Subcommand;
use fi_core::ToolSpec;
use fi_extension::Extension;

use super::FILE;
use crate::FiError;

/// The commands of MCP: none.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {}

#[derive(Debug, Clone)]
pub(crate) enum Servers {}

#[derive(Debug, Default)]
pub(crate) struct Listed {
    pub(crate) specs: Vec<ToolSpec>,
    pub(crate) left: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum McpError {}

impl Servers {
    pub(crate) fn list(&self) -> Ready<Listed> {
        match *self {}
    }

    pub(crate) fn extension(&self, _: Vec<ToolSpec>) -> Extension {
        match *self {}
    }

    pub(crate) fn close(&self) -> Ready<()> {
        match *self {}
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the same signature as with the feature"
)]
pub(crate) fn run(command: Command) -> Ready<Result<(), FiError>> {
    match command {}
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the same signature as with the feature"
)]
pub(crate) fn new(
    user: &Path,
    _: &Path,
    _: &[(String, String)],
) -> Result<Option<Servers>, FiError> {
    let path = user.join(FILE);
    if path.exists() {
        eprintln!(
            "not used: {}: this fi was built without MCP",
            path.display()
        );
    }
    Ok(None)
}
