// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What stands for `fi-subagents` in a fi without it: types that have no value.

use std::{future::Ready, sync::Arc};

use fi_anthropic::Anthropic;
use fi_extension::Extension;
use fi_runtime::Queue;
use fi_store::StoreError;

use crate::{FiError, Kept, Place, config::Config};

#[derive(Debug, Clone)]
pub(crate) enum Subagents {}

#[derive(Debug)]
pub(crate) enum Runner {}

impl Subagents {
    pub(crate) fn extension(&self) -> Result<Extension, serde_json::Error> {
        match *self {}
    }

    pub(crate) fn root(&self, _: i64, _: Arc<Queue>) -> Ready<Result<(), StoreError>> {
        match *self {}
    }

    pub(crate) fn stop(&self, _: i64) -> Ready<()> {
        match *self {}
    }

    pub(crate) fn close(&self) -> Ready<()> {
        match *self {}
    }

    pub(crate) fn unfinished(&self, _: i64) -> usize {
        match *self {}
    }

    pub(crate) fn changed(&mut self) -> Ready<()> {
        match *self {}
    }
}

pub(crate) fn new(enabled: bool) -> (Option<Subagents>, Option<Runner>) {
    if enabled {
        eprintln!("this fi was built without subagents");
    }
    (None, None)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the same signature as with the feature"
)]
pub(crate) fn run(
    runner: Runner,
    _: &Place,
    _: Anthropic,
    _: Kept,
    _: &Config,
) -> Result<(), FiError> {
    match runner {}
}
