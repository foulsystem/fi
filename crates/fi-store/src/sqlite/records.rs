// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The rows of the requests and of the tool calls of a session.

use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use diesel::{
    ExpressionMethods as _, OptionalExtension as _, QueryDsl as _, QueryResult, RunQueryDsl as _,
    SqliteConnection,
};
use fi_core::{Effort, Failure, Stop, ToolRun, Try};

use super::{
    Database, FI, Journal, millis,
    schema::{request, session, tool_call},
};
use crate::{Aside, StoreError};

/// The purpose of the requests of the turns of a session.
pub(super) const TURN: &str = "turn";
/// The purpose of the requests that keep the cache.
const REFRESH: &str = "refresh";

impl Journal {
    /// Stores the requests of a turn. With `replied`, the reply is the head of the session, and
    /// the last request without a failure is linked to it.
    pub(crate) fn tries(&self, tries: &[Try], replied: bool) -> Result<(), StoreError> {
        let replying = tries
            .iter()
            .rposition(|made| made.ended.is_ok())
            .filter(|_| replied);
        let commit = self.connection.commit;
        self.connection
            .get()
            .immediate_transaction(|connection| {
                let head: Option<i64> = session::table
                    .find(self.session)
                    .select(session::head)
                    .first(connection)?;
                for (index, made) in tries.iter().enumerate() {
                    let entry = head.filter(|_| replying == Some(index));
                    insert(connection, (self.session, entry, TURN), commit, made)?;
                }
                QueryResult::Ok(())
            })
            .map_err(|source| StoreError::Append(source.into()))
    }

    /// The model that the last request of a turn asked for.
    pub(crate) fn asked_model(&self) -> Result<Option<String>, StoreError> {
        request::table
            .filter(request::session.eq(self.session))
            .filter(request::purpose.eq(TURN))
            .order(request::id.desc())
            .select(request::model)
            .first(&mut *self.connection.get())
            .optional()
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// When the request that each of these responses answers was last refreshed.
    pub(crate) fn refreshed(&self) -> Result<HashMap<i64, SystemTime>, StoreError> {
        let rows: Vec<(Option<i64>, i64)> = request::table
            .filter(request::session.eq(self.session))
            .filter(request::purpose.eq(REFRESH))
            .filter(request::error.is_null())
            .order(request::started_at)
            .select((request::entry, request::started_at))
            .load(&mut *self.connection.get())
            .map_err(|source| StoreError::Context(source.into()))?;
        // The last one of an entry replaces those before it.
        Ok(rows
            .into_iter()
            .filter_map(|(entry, millis)| {
                let since = Duration::from_millis(u64::try_from(millis).ok()?);
                Some((entry?, UNIX_EPOCH.checked_add(since)?))
            })
            .collect())
    }

    /// Stores the calls that ran, whose results are the head of the session.
    pub(crate) fn calls(&self, calls: &[ToolRun]) -> Result<(), StoreError> {
        let count = |count: u64| i64::try_from(count).unwrap_or(i64::MAX);
        self.connection
            .get()
            .immediate_transaction(|connection| {
                let head: Option<i64> = session::table
                    .find(self.session)
                    .select(session::head)
                    .first(connection)?;
                for run in calls {
                    diesel::insert_into(tool_call::table)
                        .values((
                            tool_call::session.eq(self.session),
                            tool_call::entry.eq(head.ok_or(diesel::result::Error::NotFound)?),
                            tool_call::call.eq(run.call.as_str()),
                            tool_call::tool.eq(&run.tool),
                            tool_call::started_at.eq(millis(run.started_at)),
                            tool_call::duration_ms.eq(lasted(run.duration)),
                            tool_call::failed.eq(run.failed),
                            tool_call::output_bytes.eq(count(run.output_bytes)),
                            tool_call::lines_added.eq(run.lines.map(|lines| count(lines.added))),
                            tool_call::lines_removed
                                .eq(run.lines.map(|lines| count(lines.removed))),
                        ))
                        .execute(connection)?;
                }
                QueryResult::Ok(())
            })
            .map_err(|source| StoreError::Append(source.into()))
    }
}

impl Database {
    /// Stores requests that are no turn of `session`.
    pub(crate) fn side_tries(
        &self,
        session: i64,
        aside: Aside,
        tries: &[Try],
    ) -> Result<(), StoreError> {
        let commit = self.0.commit;
        let (entry, purpose) = match aside {
            Aside::Question => (None, "btw"),
            Aside::Refresh(entry) => (Some(entry), REFRESH),
        };
        self.0
            .get()
            .immediate_transaction(|connection| {
                for made in tries {
                    insert(connection, (session, entry, purpose), commit, made)?;
                }
                QueryResult::Ok(())
            })
            .map_err(|source| StoreError::Append(source.into()))
    }
}

/// Stores `made`, a request of a session for a purpose, and the entry it gave or repeats.
fn insert(
    connection: &mut SqliteConnection,
    (session, entry, purpose): (i64, Option<i64>, &str),
    commit: Option<&str>,
    made: &Try,
) -> QueryResult<()> {
    let tokens = made.tokens;
    let count = |tokens: u64| i64::try_from(tokens).unwrap_or(i64::MAX);
    let miss = made.cache_miss.as_ref();
    diesel::insert_into(request::table)
        .values((
            (
                request::session.eq(session),
                request::entry.eq(entry),
                request::purpose.eq(purpose),
                request::provider.eq(made.provider.as_str()),
                request::subscription.eq(made.subscription),
                request::model.eq(&made.model),
                request::answered_by.eq(made.answered_by.as_deref()),
                request::effort.eq(made.effort.map(Effort::name)),
                request::fast.eq(made.fast),
            ),
            (
                request::started_at.eq(millis(made.started_at)),
                request::first_token_ms.eq(made.first_token.map(lasted)),
                request::duration_ms.eq(lasted(made.duration)),
                request::stop.eq(made.ended.as_ref().ok().map(|&stop| word(stop))),
                request::error.eq(made.ended.as_ref().err().map(failed)),
                request::request_id.eq(made.request_id.as_deref()),
            ),
            (
                request::input.eq(tokens.map(|tokens| count(tokens.input))),
                request::output.eq(tokens.map(|tokens| count(tokens.output))),
                request::thinking.eq(tokens.and_then(|tokens| tokens.thinking).map(count)),
                request::cache_read.eq(tokens.map(|tokens| count(tokens.cache_read))),
                request::cache_write_5m.eq(tokens.map(|tokens| count(tokens.cache_write_5m))),
                request::cache_write_1h.eq(tokens.map(|tokens| count(tokens.cache_write_1h))),
                request::cache_miss.eq(miss.map(|miss| miss.reason.as_str())),
                request::cache_miss_tokens.eq(miss.and_then(|miss| miss.tokens).map(count)),
            ),
            (
                request::fi_version.eq(FI),
                request::fi_commit.eq(commit),
                request::quota_5h.eq(made.quota.map(|quota| count(quota.five_hours))),
                request::quota_7d.eq(made.quota.map(|quota| count(quota.seven_days))),
            ),
        ))
        .execute(connection)
        .map(|_| ())
}

/// A duration, as the database keeps it: in milliseconds.
pub(super) fn lasted(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The word of the schema for why a response ended.
pub(super) const fn word(stop: Stop) -> &'static str {
    match stop {
        Stop::Done => "done",
        Stop::Tools => "tools",
        Stop::Pause => "pause",
        Stop::Length => "length",
        Stop::Refusal => "refusal",
    }
}

/// The word of the schema for why there is no response.
pub(super) fn failed(failure: &Failure) -> String {
    match *failure {
        Failure::Named(ref name) => name.as_str().to_owned(),
        Failure::Status(status) => format!("http_{status}"),
        Failure::Connection => "connection".to_owned(),
        Failure::Broken => "broken".to_owned(),
        Failure::Timeout => "timeout".to_owned(),
        Failure::Cancelled => "cancelled".to_owned(),
    }
}
