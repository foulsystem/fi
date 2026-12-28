// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A session has a UUID.

use diesel::{
    QueryResult, RunQueryDsl as _, SqliteConnection,
    connection::SimpleConnection as _,
    dsl::sql,
    sql_query,
    sql_types::{BigInt, Text},
};
use uuid::Uuid;

pub(super) fn upgrade(connection: &mut SqliteConnection) -> QueryResult<()> {
    // SQLite wants a default to add the column. The index refuses a second session that has it.
    connection.batch_execute("alter table session add column uuid text not null default '';")?;
    // Not `super::schema`, which follows the last version.
    let sessions: Vec<i64> = sql::<BigInt>("select id from session").load(connection)?;
    for id in sessions {
        sql_query("update session set uuid = ? where id = ?")
            .bind::<Text, _>(Uuid::new_v4().to_string())
            .bind::<BigInt, _>(id)
            .execute(connection)?;
    }
    connection.batch_execute("create unique index session_uuid on session(uuid);")
}
