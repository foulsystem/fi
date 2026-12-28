//! A session has a UUID.

use rusqlite::{Connection, params};
use uuid::Uuid;

pub(super) fn upgrade(connection: &Connection) -> Result<(), rusqlite::Error> {
    // SQLite wants a default to add the column. The index refuses a second session that has it.
    connection.execute_batch("alter table session add column uuid text not null default '';")?;
    let sessions: Vec<i64> = connection
        .prepare("select id from session")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for id in sessions {
        connection.execute(
            "update session set uuid = ?2 where id = ?1",
            params![id, Uuid::new_v4().to_string()],
        )?;
    }
    connection.execute_batch("create unique index session_uuid on session(uuid);")
}
