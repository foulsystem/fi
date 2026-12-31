// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `/btw`: a side question, asked while fi does whatever else it does.

use fi_anthropic::{Anthropic, AnthropicError};
use fi_core::{Effort, Entry, Event, Tries, Try};
use fi_store::Snapshot;
use fi_tui::{SideNews, Update};
use tokio::sync::{
    mpsc::{self, WeakUnboundedSender},
    oneshot,
};

/// A side question to ask.
pub(super) struct Question {
    /// The session it is asked from, and counts in.
    pub(super) session: i64,
    pub(super) snapshot: Snapshot,
    /// What the UI tells its news by.
    pub(super) id: u64,
    pub(super) text: String,
    /// Asks for the model the footer shows.
    pub(super) provider: Anthropic,
    /// That of the next prompt, unless one runs.
    pub(super) effort: Option<Effort>,
}

/// A side question that ended.
pub(super) struct Asked {
    pub(super) session: i64,
    pub(super) id: u64,
    /// The requests sent for it.
    pub(super) tries: Vec<Try>,
    /// None when it was stopped.
    pub(super) answer: Option<Result<String, AnthropicError>>,
}

/// Asks `question`, telling `updates` of the answer as it arrives. The sender of `stop` stops it
/// when dropped.
pub(super) async fn ask(
    question: Question,
    updates: WeakUnboundedSender<Update>,
    mut stop: oneshot::Receiver<()>,
) -> Asked {
    let Question {
        session,
        snapshot,
        id,
        text,
        provider,
        effort,
    } = question;
    let entries: Vec<Entry> = fi_runtime::context(&snapshot.history)
        .iter()
        .map(|record| record.entry.clone())
        .collect();
    let (events, mut happened) = mpsc::unbounded_channel();
    let tries = Tries::default();
    let answer = {
        let answer = fi_runtime::side_question(
            &provider,
            snapshot.preamble(),
            entries,
            effort,
            text,
            &events,
            &tries,
        );
        tokio::pin!(answer);
        loop {
            tokio::select! {
                biased;
                _ = &mut stop => break None,
                Some(event) = happened.recv() => {
                    if let Some(news) = news(event)
                        && let Some(updates) = updates.upgrade()
                    {
                        drop(updates.send(Update::Side { id, news }));
                    }
                }
                answer = &mut answer => break Some(answer),
            }
        }
    };
    Asked {
        session,
        id,
        tries: tries.into_vec(),
        answer,
    }
}

/// What the UI shows of `event` while the answer arrives.
fn news(event: Event) -> Option<SideNews> {
    match event {
        Event::Text(text) => Some(SideNews::Text(text)),
        Event::Retry { reason, wait } => {
            let seconds = wait.as_millis().div_ceil(1000);
            Some(SideNews::Retry(format!(
                "{reason}; trying again in {seconds} s"
            )))
        }
        Event::Slowed { reason } => Some(SideNews::Retry(format!(
            "asking again at standard speed: {reason}"
        ))),
        Event::Call(_)
        | Event::Thinking(_)
        | Event::Sent(_)
        | Event::Report(_)
        | Event::Ran(_)
        | Event::Usage(_)
        | Event::Compacted { .. }
        | Event::CacheMiss { .. }
        | Event::Fallback { .. }
        | Event::Refused { .. } => None,
    }
}
