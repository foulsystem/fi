// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A turn: a message of the user and what fi did for it, which folds into one line.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use crate::{
    block::{Block, Body},
    tools::State,
};

/// The turn that is not folded yet.
#[derive(Debug, Clone)]
pub(crate) struct Turn {
    /// The block of its message, or of the report that started it.
    pub(crate) message: usize,
    /// The blocks of the answer of its last response, which stay shown.
    pub(crate) answer: Vec<usize>,
    /// Since when it runs, beside `before`.
    since: Instant,
    /// The time a stored turn had taken.
    before: Duration,
    /// The time from the message to the last response.
    pub(crate) took: Duration,
    /// It got a response from the work that runs.
    pub(crate) live: bool,
    /// Its last response made no call.
    pub(crate) ended: bool,
}

impl Turn {
    /// The turn of the message in the block `message`, which took `before` until `now`.
    pub(crate) fn new(message: usize, before: Duration, now: Instant) -> Self {
        Self {
            message,
            answer: Vec::new(),
            since: now,
            before,
            took: before,
            live: false,
            ended: false,
        }
    }

    /// Takes the response that ended `now`.
    pub(crate) fn responded(&mut self, answer: Vec<usize>, now: Instant) {
        self.answer = answer;
        self.took = self
            .before
            .saturating_add(now.saturating_duration_since(self.since));
        self.live = true;
        self.ended = true;
    }

    /// Takes a stored response, `took` after the message.
    pub(crate) fn stored(&mut self, answer: Vec<usize>, took: Duration, ended: bool) {
        self.answer = answer;
        self.before = took;
        self.took = took;
        self.ended = ended;
    }
}

/// The line a turn of `blocks` folds to. `None` if it has nothing to hide.
pub(crate) fn line(blocks: &[Block], took: Duration) -> Option<String> {
    let mut calls = 0_usize;
    let mut failed = 0_usize;
    let mut files: BTreeSet<&str> = BTreeSet::new();
    let mut thought = false;
    for block in blocks {
        match block.body {
            Body::Call(ref call) => {
                calls += 1;
                if let State::Done {
                    failed: has_failed, ..
                } = call.state
                {
                    if has_failed {
                        failed += 1;
                    } else if let Some(path) = call.tool.changed() {
                        files.insert(path);
                    }
                }
            }
            Body::Thinking(_) => thought = true,
            Body::User(_)
            | Body::Answer(_)
            | Body::Command(_)
            | Body::Report { .. }
            | Body::Fold { .. }
            | Body::Notice(_)
            | Body::Error(_) => {}
        }
    }
    if calls == 0 && !thought {
        return None;
    }
    let mut parts = Vec::new();
    let counted = |count: usize, one: &str| {
        let ending = if count == 1 { "" } else { "s" };
        format!("{count} {one}{ending}")
    };
    if calls > 0 {
        parts.push(counted(calls, "call"));
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if !files.is_empty() {
        parts.push(counted(files.len(), "file"));
    }
    if !took.is_zero() {
        parts.push(time(took));
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// How long something `took`: `12 s`, `3 min`.
pub(crate) fn time(took: Duration) -> String {
    match took.as_millis().div_ceil(1000) {
        seconds @ 0..60 => format!("{seconds} s"),
        seconds => format!("{} min", seconds / 60),
    }
}
