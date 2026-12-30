// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The machines, and a database of version 3 upgraded.

use diesel::{
    Connection as _, RunQueryDsl as _, SqliteConnection, connection::SimpleConnection as _,
    dsl::sql, sql_types::Text,
};

use super::super::{machine_of, v1, v2, v3, v4};
use crate::machine::Machine;

/// A database of version 3 with two sessions.
fn version_3() -> SqliteConnection {
    let mut database = SqliteConnection::establish(":memory:").unwrap();
    v1::upgrade(&mut database).unwrap();
    v2::upgrade(&mut database).unwrap();
    database
        .batch_execute(
            "insert into session (id, uuid, cwd, created_at, system, tools)
             values (1, 'a', '/a', 1, 's', '[]'), (2, 'b', '/b', 2, 's', '[]')",
        )
        .unwrap();
    v3::upgrade(&mut database).unwrap();
    database
}

fn machine(uid: &str, name: &str) -> Machine {
    Machine {
        uid: uid.to_owned(),
        name: name.to_owned(),
        os: "linux",
        arch: "aarch64",
    }
}

fn rows(database: &mut SqliteConnection, query: &str) -> Vec<String> {
    sql::<Text>(query).load(database).unwrap()
}

const SESSIONS: &str = "select json_array(id, machine) from session order by id";
const MACHINES: &str =
    "select json_array(id, uid, name, os, arch, first_seen, last_seen) from machine order by id";

#[test]
fn the_sessions_of_version_3_are_of_the_machine_that_upgrades_it() {
    let mut database = version_3();
    v4::upgrade(&mut database, Some(&machine("u", "n"))).unwrap();
    assert_eq!(rows(&mut database, SESSIONS), ["[1,1]", "[2,1]"]);
    let named = "select json_array(uid, name, first_seen > 0) from machine";
    assert_eq!(rows(&mut database, named), [r#"["u","n",1]"#]);
}

#[test]
fn a_machine_without_an_id_is_none() {
    let mut database = version_3();
    v4::upgrade(&mut database, None).unwrap();
    assert_eq!(rows(&mut database, SESSIONS), ["[1,null]", "[2,null]"]);
    assert_eq!(rows(&mut database, MACHINES), [""; 0]);
}

#[test]
fn a_machine_is_stored_once_with_its_last_name() {
    let mut database = version_3();
    v4::upgrade(&mut database, None).unwrap();
    let mut seen =
        |uid, name, now| machine_of(&mut database, Some(&machine(uid, name)), now).unwrap();
    assert_eq!(seen("u", "old", 10), Some(1));
    assert_eq!(seen("v", "other", 20), Some(2));
    assert_eq!(seen("u", "new", 30), Some(1));
    assert_eq!(
        rows(&mut database, MACHINES),
        [
            r#"[1,"u","new","linux","aarch64",10,30]"#,
            r#"[2,"v","other","linux","aarch64",20,20]"#,
        ]
    );
}
