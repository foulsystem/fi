// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{env, fs, path::Path, process};

use diesel::{
    Connection as _, ExpressionMethods as _, JoinOnDsl as _, NullableExpressionMethods as _,
    QueryDsl as _, RunQueryDsl as _, SqliteConnection, connection::SimpleConnection as _, dsl::sql,
    sql_types::Text,
};
use uuid::Uuid;

use super::{
    Database, VERSION,
    schema::{entry, session},
    upgrade, v1,
};
use crate::StoreError;

mod version_3;
mod version_4;

fn uuids(database: &mut SqliteConnection) -> Vec<Uuid> {
    let stored: Vec<String> = session::table
        .order(session::id)
        .select(session::uuid)
        .load(database)
        .unwrap();
    stored.iter().map(|uuid| uuid.parse().unwrap()).collect()
}

#[test]
fn version_1_gets_uuids_and_keeps_its_sessions() {
    let mut database = SqliteConnection::establish(":memory:").unwrap();
    v1::upgrade(&mut database).unwrap();
    database
        .batch_execute(
            "insert into session values (1, '/a', 0, 's', '[]', null), (2, '/b', 0, 's', '[]', null);
             insert into entry values (1, 1, null, 0, 'user', '[]');
             update session set head = 1 where id = 1;
             pragma user_version = 1;",
        )
        .unwrap();

    let memory = Path::new(":memory:");
    assert_eq!(upgrade(&mut database, memory).unwrap(), VERSION);
    let given = uuids(&mut database);
    assert_eq!(given.len(), 2);
    assert_ne!(given[0], given[1]);
    let head: (String, i64) = session::table
        .inner_join(entry::table.on(session::head.eq(entry::id.nullable())))
        .select((session::cwd, entry::id))
        .first(&mut database)
        .unwrap();
    assert_eq!(head, ("/a".to_owned(), 1));
    // Only once.
    assert_eq!(upgrade(&mut database, memory).unwrap(), VERSION);
    assert_eq!(uuids(&mut database), given);
}

#[test]
fn only_a_database_of_this_version_gets_a_wal() {
    let path = env::temp_dir().join(format!("fi-wal-{}.db", process::id()));
    let mode = |connection: &mut SqliteConnection| -> String {
        sql::<Text>("pragma journal_mode")
            .get_result(connection)
            .unwrap()
    };
    let database = Database::open(path.clone()).unwrap();
    assert_eq!(mode(&mut database.0.get()), "wal");
    assert_eq!(format!("{database:?}"), "Database(Connection)");
    drop(database);

    fs::remove_file(&path).unwrap();
    let mut newer = SqliteConnection::establish(path.to_str().unwrap()).unwrap();
    newer.batch_execute("pragma user_version = 9").unwrap();
    let refused = Database::open(path.clone());
    assert!(
        matches!(refused, Err(StoreError::Version { found: 9, .. })),
        "{refused:?}"
    );
    assert_eq!(mode(&mut newer), "delete");
    drop(newer);
    fs::remove_file(&path).unwrap();
}

#[test]
fn a_reader_that_blocks_the_cleaning_is_reported() {
    let path = env::temp_dir().join(format!("fi-clean-{}.db", process::id()));
    let database = Database::open(path.clone()).unwrap();
    let wait = "pragma busy_timeout = 0";
    database.0.get().batch_execute(wait).unwrap();
    let mut reader = SqliteConnection::establish(path.to_str().unwrap()).unwrap();
    reader
        .batch_execute("begin; select count(*) from session")
        .unwrap();
    assert!(database.clean().is_err());
    reader.batch_execute("commit").unwrap();
    database.clean().unwrap();
    drop((reader, database));
    fs::remove_file(&path).unwrap();
}
