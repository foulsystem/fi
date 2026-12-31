// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the UI has open of the agents below the session. It is read from the store again and again,
//! so it says the same of an agent whether this fi runs it or not.

use std::time::{Duration, Instant, SystemTime};

use fi_store::{Descendant, Store, StoreError};
use fi_tui::{AgentRow, Update};

/// How long what is shown may be out of date.
const PERIOD: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
enum Shown {
    /// The list of them.
    List,
    /// The log of `agent`, of which the entries up to `last` are shown.
    Log { agent: i64, last: Option<i64> },
}

#[derive(Debug)]
pub(super) struct Watched {
    shown: Shown,
    /// When it was last read.
    read: Option<Instant>,
}

impl Watched {
    pub(super) fn list() -> Self {
        Self {
            shown: Shown::List,
            read: None,
        }
    }

    pub(super) fn log(agent: i64) -> Self {
        Self {
            shown: Shown::Log { agent, last: None },
            read: None,
        }
    }

    /// How long until it has to be read again.
    pub(super) fn wait(&self) -> Duration {
        self.read
            .map_or(Duration::ZERO, |at| PERIOD.saturating_sub(at.elapsed()))
    }

    /// What to show of the agents below `session` now. None for the log of an agent that is not one
    /// of them.
    pub(super) fn read(
        &mut self,
        store: &Store,
        session: i64,
    ) -> Result<Option<Update>, StoreError> {
        self.read = Some(Instant::now());
        let mut agents = store.descendants(session)?.into_iter().map(row);
        match self.shown {
            Shown::List => Ok(Some(Update::Agents(agents.collect()))),
            Shown::Log {
                agent: id,
                ref mut last,
            } => {
                let Some(agent) = agents.find(|agent| agent.id == id) else {
                    return Ok(None);
                };
                let whole = last.is_none();
                let records = store.log(id, *last)?;
                *last = records.last().map(|record| record.id).or(*last);
                let entries = records.into_iter();
                Ok(Some(Update::Log {
                    agent,
                    entries: entries
                        .map(|record| (record.created_at, record.entry))
                        .collect(),
                    whole,
                }))
            }
        }
    }
}

fn row(agent: Descendant) -> AgentRow {
    let until = if agent.ended.is_some() {
        agent.stored_at
    } else {
        SystemTime::now()
    };
    AgentRow {
        id: agent.id,
        depth: agent.depth,
        task: agent.task,
        took: until.duration_since(agent.started_at).unwrap_or_default(),
        ended: agent.ended,
        cost: agent.cost,
    }
}
