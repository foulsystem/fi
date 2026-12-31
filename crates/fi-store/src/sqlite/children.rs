// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The sessions that calls of other sessions started.

use diesel::{
    ExpressionMethods as _, OptionalExtension as _, QueryDsl as _, QueryableByName,
    RunQueryDsl as _,
    dsl::{exists, select},
    sql_query,
    sql_types::BigInt,
};

use super::{
    Connection, Database, Journal,
    records::TURN,
    schema::{request, session},
};
use crate::{Child, StoreError};

/// The children whose call is on the path from the first entry of the session `?1` to its head. One
/// that was asked nothing yet is left out.
const CHILDREN: &str = "
with recursive path(id, parent) as (
  select e.id, e.parent from session s join entry e on e.id = s.head where s.id = ?1
  union all
  select e.id, e.parent from path p join entry e on e.id = p.parent
), report(child, entry) as (
  select e.body ->> '$.session', max(e.body ->> '$.entry')
  from path p join entry e on e.id = p.id where e.kind = 'report' group by 1
)
select s.id, s.title as task, r.entry as reported,
  coalesce(s.head, 0) > coalesce(r.entry, 0) as moved
from path p join session s on s.called_by = p.id left join report r on r.child = s.id
where s.title is not null order by s.id
";

/// The session `?2` when its call is not on the path from the first entry of the session `?1` to its
/// head.
const APART: &str = "
with recursive path(id, parent) as (
  select e.id, e.parent from session s join entry e on e.id = s.head where s.id = ?1
  union all
  select e.id, e.parent from path p join entry e on e.id = p.parent
)
select id from session where id = ?2 and called_by not in (select id from path)
";

/// Starts a query: `below` holds the session `?1` at depth 0, then all that its calls started, and
/// theirs, on every branch.
pub(super) const BELOW: &str = "
with recursive below(id, depth) as (
  select ?1, 0
  union all
  select s.id, b.depth + 1
  from below b join entry e on e.session = b.id join session s on s.called_by = e.id
)
";

/// A session of [`BELOW`] or [`APART`].
#[derive(QueryableByName)]
struct Found {
    #[diesel(sql_type = BigInt)]
    id: i64,
}

impl Database {
    pub(crate) fn children(&self, id: i64) -> Result<Vec<Child>, StoreError> {
        children(&self.0, id)
    }

    pub(crate) fn is_apart(&self, parent: i64, child: i64) -> Result<bool, StoreError> {
        let rows: Vec<Found> = sql_query(APART)
            .bind::<BigInt, _>(parent)
            .bind::<BigInt, _>(child)
            .load(&mut *self.0.get())
            .map_err(|source| StoreError::List(source.into()))?;
        Ok(!rows.is_empty())
    }

    /// Every session that descends from `id` through calls, the lowest first.
    pub(crate) fn below(&self, id: i64) -> Result<Vec<i64>, StoreError> {
        let query = format!("{BELOW} select id from below where depth > 0 order by depth desc, id");
        let rows: Vec<Found> = sql_query(query)
            .bind::<BigInt, _>(id)
            .load(&mut *self.0.get())
            .map_err(|source| StoreError::List(source.into()))?;
        Ok(rows.into_iter().map(|row| row.id).collect())
    }

    /// The last entry of session `id`, and its directory.
    pub(crate) fn caller(&self, id: i64) -> Result<(Option<i64>, String), StoreError> {
        session::table
            .find(id)
            .select((session::head, session::cwd))
            .first(&mut *self.0.get())
            .optional()
            .map_err(|source| StoreError::Context(source.into()))?
            .ok_or(StoreError::NoSession(id))
    }

    /// Whether `entry` is a response after which its model had nothing left to do.
    pub(crate) fn is_done(&self, entry: i64) -> Result<bool, StoreError> {
        let done = request::table
            .filter(request::entry.eq(entry))
            .filter(request::purpose.eq(TURN))
            .filter(request::stop.eq("done"));
        select(exists(done))
            .get_result(&mut *self.0.get())
            .map_err(|source| StoreError::Context(source.into()))
    }
}

impl Journal {
    pub(crate) fn children(&self) -> Result<Vec<Child>, StoreError> {
        children(&self.connection, self.session)
    }
}

fn children(connection: &Connection, session: i64) -> Result<Vec<Child>, StoreError> {
    sql_query(CHILDREN)
        .bind::<BigInt, _>(session)
        .load(&mut *connection.get())
        .map_err(|source| StoreError::List(source.into()))
}
