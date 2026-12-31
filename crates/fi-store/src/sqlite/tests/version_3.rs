// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A database of version 2 upgraded, and its copy.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::ErrorKind,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    thread,
};

use diesel::{
    Connection as _, QueryableByName, RunQueryDsl as _, SqliteConnection,
    connection::SimpleConnection as _, sql_query, sql_types::Text,
};
use fi_core::{
    Call, CallId, Compaction, Content, Entry, Origin, Part, ProviderId, ToolResult, Usage,
};
use serde_json::value::RawValue;

use super::super::{Database, UpgradeError, copy, remove_copies, unless_gone, upgrade, v1, v2};
use crate::{
    StoreError,
    tests::{Scratch, raw, text},
};

/// A database of version 2 as an older fi left it.
fn version_2(name: &str) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(name);
    fs::create_dir_all(&scratch.path).unwrap();
    let path = scratch.path.join("fi.db");
    let mut database = connect(&path);
    v1::upgrade(&mut database).unwrap();
    v2::upgrade(&mut database).unwrap();
    database
        .batch_execute("pragma user_version = 2; pragma journal_mode = wal")
        .unwrap();
    (scratch, path)
}

fn connect(path: &Path) -> SqliteConnection {
    SqliteConnection::establish(path.to_str().unwrap()).unwrap()
}

/// A session of version 2, with its time in seconds.
fn session(database: &mut SqliteConnection, id: i64, cwd: &str, created_at: i64) {
    database
        .batch_execute(&format!(
            "insert into session (id, uuid, cwd, created_at, system, tools) \
             values ({id}, 'uuid-{id}', '{cwd}', {created_at}, 's', '[]')"
        ))
        .unwrap();
}

/// An entry of version 2, which becomes the head.
fn entry(
    database: &mut SqliteConnection,
    session: i64,
    parent: Option<i64>,
    created_at: i64,
    entry: &Entry,
) {
    let json = serde_json::to_string(entry).unwrap();
    let tagged: BTreeMap<&str, &RawValue> = serde_json::from_str(&json).unwrap();
    let (kind, body) = tagged.first_key_value().unwrap();
    let body = body.get();
    let parent = parent.map_or_else(|| "null".to_owned(), |id| id.to_string());
    sql_query(format!(
        "insert into entry (session, parent, created_at, kind, body) \
         values ({session}, {parent}, {created_at}, '{kind}', ?)"
    ))
    .bind::<Text, _>(body)
    .execute(database)
    .unwrap();
    database
        .batch_execute(&format!(
            "update session set head = last_insert_rowid() where id = {session}"
        ))
        .unwrap();
}

/// A response of `provider`, as sent in `native`.
fn answered(provider: &str, native: &str, parts: Vec<Part>) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new(provider),
            model: "asked".to_owned(),
        },
        parts,
        native: raw(native),
        usage: Usage {
            input: 100,
            output: 200,
            cache_read: 300,
            cache_write: 400,
            fast: false,
        },
    }
}

/// Fills `database` with three sessions: one with a branch, a compaction and a response of each
/// provider, one of the same directory without an entry, and one of the root.
fn fill(database: &mut SqliteConnection) {
    let native = r#"{"model":"answering","stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":20,
        "output_tokens_details":{"thinking_tokens":5},"cache_read_input_tokens":30,
        "cache_creation":{"ephemeral_5m_input_tokens":1,"ephemeral_1h_input_tokens":2}}}"#;
    session(database, 1, "/work/app", 100);
    entry(database, 1, None, 101, &text("hello\nworld"));
    let parts = vec![
        Part::Text("answer".to_owned()),
        Part::Call(Call {
            id: CallId::new("c"),
            name: "nu".to_owned(),
            input: raw("{}"),
        }),
    ];
    entry(
        database,
        1,
        Some(1),
        103,
        &answered("anthropic", native, parts),
    );
    let results = Entry::Results(vec![ToolResult {
        call: CallId::new("c"),
        content: vec![Content::Text("output".to_owned())],
        failed: false,
    }]);
    entry(database, 1, Some(2), 104, &results);
    let view = Entry::Compaction(Compaction::View("view".to_owned()));
    entry(database, 1, Some(3), 105, &view);
    let second = answered("anthropic-login", "{}", Vec::new());
    entry(database, 1, Some(4), 110, &second);
    entry(database, 1, Some(1), 200, &text("branch"));
    database
        .batch_execute("update session set head = 5 where id = 1")
        .unwrap();
    session(database, 2, "/work/app", 50);
    session(database, 3, "/", 300);
}

/// The rows of `query`, each as its one column, `value`.
fn rows(database: &mut SqliteConnection, query: &str) -> Vec<String> {
    #[derive(QueryableByName)]
    struct Row {
        #[diesel(sql_type = Text)]
        value: String,
    }
    sql_query(query)
        .load::<Row>(database)
        .unwrap()
        .into_iter()
        .map(|row| row.value)
        .collect()
}

/// The files of the directory of `scratch` whose name starts with `fi.db.v`, in order.
fn copies(scratch: &Scratch) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(&scratch.path)
        .unwrap()
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("fi.db.v"))
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn a_database_of_version_2_keeps_what_it_holds() {
    let (_scratch, path) = version_2("version-2");
    fill(&mut connect(&path));

    let database = Database::open(path.clone()).unwrap();
    let mut read = connect(&path);

    assert_eq!(
        rows(
            &mut read,
            "select concat_ws(' ', s.id, s.uuid, p.name, s.cwd, s.created_at, s.last_active_at,
               coalesce(s.title, '-'), s.origin, coalesce(s.fi_version, '-'),
               coalesce(s.head, '-')) as value
             from session s join project p on p.id = s.project order by s.id"
        ),
        [
            "1 uuid-1 app /work/app 100000 200000 hello fi - 5",
            "2 uuid-2 app /work/app 50000 50000 - fi - -",
            "3 uuid-3 / / 300000 300000 - fi - -",
        ]
    );
    assert_eq!(
        rows(
            &mut read,
            "select concat_ws(' ', kind, value, project, first_seen, last_seen) as value
             from project_location order by project"
        ),
        ["path /work/app 1 50000 200000", "path / 2 300000 300000"]
    );
    assert_eq!(
        rows(
            &mut read,
            "select concat_ws(' ', id, created_at) as value from project order by id"
        ),
        ["1 50000", "2 300000"]
    );
    assert_eq!(
        rows(
            &mut read,
            "select concat_ws(' ', id, created_at, coalesce(estimated_message_tokens, '-'),
               coalesce(estimator, '-'), coalesce(message_tokens, '-')) as value
             from entry order by id"
        ),
        [
            "1 101000 5 1 -",
            "2 103000 5 1 -",
            "3 104000 3 1 -",
            "4 105000 2 1 -",
            "5 110000 0 1 -",
            "6 200000 3 1 -",
        ]
    );
    assert_eq!(
        rows(
            &mut read,
            "select concat_ws(' ', session, entry, purpose, provider, subscription, model,
               coalesce(answered_by, '-'), started_at, input, output, coalesce(thinking, '-'),
               cache_read, cache_write_5m, cache_write_1h, coalesce(duration_ms, '-'),
               coalesce(stop, '-'), coalesce(effort, '-')) as value
             from request order by id"
        ),
        [
            "1 2 turn anthropic 0 asked answering 101000 10 20 5 30 1 2 - tools -",
            "1 5 turn anthropic 1 asked - 105000 100 200 - 300 0 400 - - -",
        ]
    );
    for (word, found) in [("hello", "1"), ("answer", "2"), ("branch", "6")] {
        let query =
            format!("select cast(rowid as text) as value from search where search match '{word}'");
        assert_eq!(rows(&mut read, &query), [found], "{word}");
    }
    let dangling = "select \"table\" as value from pragma_foreign_key_check";
    assert_eq!(rows(&mut read, dangling), [""; 0]);
    assert_eq!(database.latest("/work/app").unwrap(), Some(1));
}

#[test]
fn a_stop_reason_of_an_old_response_becomes_the_word_of_the_schema() {
    let (_scratch, path) = version_2("stops");
    let mut database = connect(&path);
    session(&mut database, 1, "/", 0);
    let reasons = [
        (r#""end_turn""#, "done"),
        (r#""stop_sequence""#, "done"),
        (r#""tool_use""#, "tools"),
        (r#""pause_turn""#, "pause"),
        (r#""max_tokens""#, "length"),
        (r#""model_context_window_exceeded""#, "length"),
        (r#""server_timeout""#, "length"),
        (r#""refusal""#, "refusal"),
        (r#""something_new""#, "-"),
        ("null", "-"),
    ];
    for (reason, _) in reasons {
        let native = format!(r#"{{"stop_reason":{reason}}}"#);
        let response = answered("anthropic", &native, Vec::new());
        entry(&mut database, 1, None, 0, &response);
    }

    drop(Database::open(path.clone()).unwrap());

    let stops = "select coalesce(stop, '-') as value from request order by id";
    assert_eq!(
        rows(&mut connect(&path), stops),
        reasons.map(|(_, stop)| stop)
    );
}

/// The lock of session `id` of `scratch`, held until dropped, as a running fi holds it.
fn locked(scratch: &Scratch, id: i64) -> File {
    let directory = scratch.path.join(format!("sessions/{id}"));
    fs::create_dir_all(&directory).unwrap();
    let lock = File::create(directory.join("lock")).unwrap();
    lock.lock().unwrap();
    lock
}

const VERSION_OF: &str = "select cast(user_version as text) as value from pragma_user_version";

#[test]
fn a_database_that_an_older_fi_uses_is_not_upgraded() {
    let (scratch, path) = version_2("older");
    fill(&mut connect(&path));
    // One that is free, one without a lock, and no session of this number.
    drop(locked(&scratch, 1));
    fs::create_dir_all(scratch.path.join("sessions/2")).unwrap();
    fs::create_dir_all(scratch.path.join("sessions/other")).unwrap();
    let held = locked(&scratch, 4);

    let refused = Database::open(path.clone()).unwrap_err();

    let said = format!(
        "session 4 is open in an older fi: close it, so that {} can be upgraded",
        path.display()
    );
    assert_eq!(refused.to_string(), said);
    assert_eq!(rows(&mut connect(&path), VERSION_OF), ["2"]);
    assert_eq!(copies(&scratch), [""; 0]);
    assert!(!scratch.path.join("sessions/2/lock").exists());

    drop(held);
    drop(Database::open(path.clone()).unwrap());
    assert_eq!(rows(&mut connect(&path), VERSION_OF), ["6"]);
    // No lock is kept.
    File::open(scratch.path.join("sessions/1/lock"))
        .unwrap()
        .try_lock()
        .unwrap();
}

#[test]
fn the_upgrade_itself_looks_for_an_older_fi_before_it_changes_anything() {
    let (scratch, path) = version_2("older-late");
    let mut database = connect(&path);
    let _held = locked(&scratch, 1);

    let refused = upgrade(&mut database, &path);

    assert!(
        matches!(
            refused,
            Err(UpgradeError::Refused(StoreError::Older { session: 1, .. }))
        ),
        "{refused:?}"
    );
    assert_eq!(rows(&mut database, VERSION_OF), ["2"]);
}

#[test]
fn a_new_database_is_made_whatever_is_locked() {
    let new = Scratch::new("older-new");
    let _held = locked(&new, 1);
    let path = new.path.join("fi.db");
    drop(Database::open(path.clone()).unwrap());
    // And one that is up to date is opened.
    drop(Database::open(path).unwrap());
}

#[test]
fn a_lock_that_cannot_be_looked_at_refuses_the_upgrade() {
    let (scratch, path) = version_2("older-unreadable");
    let lock = scratch.path.join("sessions/1/lock");
    drop(locked(&scratch, 1));
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o000)).unwrap();

    let refused = Database::open(path.clone());

    assert!(
        matches!(refused, Err(StoreError::Lock { path: ref found, .. }) if *found == lock),
        "{refused:?}"
    );
    assert_eq!(rows(&mut connect(&path), VERSION_OF), ["2"]);
}

#[test]
fn sessions_that_cannot_be_listed_refuse_the_upgrade() {
    let (scratch, path) = version_2("older-unlisted");
    let sessions = scratch.path.join("sessions");
    drop(locked(&scratch, 1));
    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o000)).unwrap();

    let refused = Database::open(path.clone());

    // Before anything can fail, so that the directory can be removed.
    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(refused, Err(StoreError::Lock { path: ref found, .. }) if *found == sessions),
        "{refused:?}"
    );
    assert_eq!(rows(&mut connect(&path), VERSION_OF), ["2"]);
}

#[test]
fn an_upgraded_database_has_the_schema_of_a_new_one() {
    let (old, upgraded) = version_2("schema-old");
    fill(&mut connect(&upgraded));
    let new = Scratch::new("schema-new");
    fs::create_dir_all(&new.path).unwrap();
    let schema = |path: PathBuf| {
        drop(Database::open(path.clone()).unwrap());
        rows(
            &mut connect(&path),
            "select concat_ws(' ', type, name, tbl_name, sql) as value from sqlite_master
             order by name",
        )
    };

    assert_eq!(schema(upgraded), schema(new.path.join("fi.db")));
    drop(old);
}

#[test]
fn the_copy_made_before_the_upgrade_is_the_database_of_the_older_fi() {
    let (scratch, path) = version_2("copy");
    fill(&mut connect(&path));

    drop(Database::open(path).unwrap());

    assert_eq!(copies(&scratch), ["fi.db.v2"]);
    let copy = scratch.path.join("fi.db.v2");
    assert_eq!(
        fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut copied = connect(&copy);
    let version = "select cast(user_version as text) as value from pragma_user_version";
    assert_eq!(rows(&mut copied, version), ["2"]);
    let sessions = "select cast(count(*) as text) as value from session";
    assert_eq!(rows(&mut copied, sessions), ["3"]);
}

#[test]
fn a_database_without_sessions_is_not_copied() {
    let (old, path) = version_2("copy-empty");
    drop(Database::open(path).unwrap());
    assert_eq!(copies(&old), [""; 0]);

    let new = Scratch::new("copy-new");
    fs::create_dir_all(&new.path).unwrap();
    drop(Database::open(new.path.join("fi.db")).unwrap());
    assert_eq!(copies(&new), [""; 0]);
}

#[test]
fn a_copy_of_a_database_that_was_upgraded_meanwhile_is_dropped() {
    let (scratch, path) = version_2("copy-late");
    fill(&mut connect(&path));

    // Said to be of version 1, which it no longer is.
    copy(&mut connect(&path), &path, 1).unwrap();

    assert_eq!(copies(&scratch), [""; 0]);
}

#[test]
fn a_database_that_cannot_be_copied_is_not_upgraded() {
    let (scratch, path) = version_2("copy-fails");
    fill(&mut connect(&path));
    // Not a file, so no file can take its name.
    fs::create_dir_all(scratch.path.join("fi.db.v2/full")).unwrap();

    let refused = Database::open(path.clone());

    assert!(
        matches!(refused, Err(StoreError::Copy { .. })),
        "{refused:?}"
    );
    let version = "select cast(user_version as text) as value from pragma_user_version";
    assert_eq!(rows(&mut connect(&path), version), ["2"]);
    assert_eq!(copies(&scratch), ["fi.db.v2"]);
}

#[test]
fn two_openings_at_once_upgrade_one_database() {
    let (scratch, path) = version_2("copy-two");
    let mut database = connect(&path);
    fill(&mut database);
    drop(database);

    thread::scope(|scope| {
        let open = || drop(Database::open(path.clone()).unwrap());
        let both = [scope.spawn(open), scope.spawn(open)];
        for opening in both {
            opening.join().unwrap();
        }
    });

    assert_eq!(copies(&scratch), ["fi.db.v2"]);
    let version = "select cast(user_version as text) as value from pragma_user_version";
    let mut copied = connect(&scratch.path.join("fi.db.v2"));
    assert_eq!(rows(&mut copied, version), ["2"]);
    assert_eq!(rows(&mut connect(&path), version), ["6"]);
}

#[test]
fn only_the_copies_are_removed() {
    let (scratch, _path) = version_2("copy-removed");
    for name in ["fi.db.v2", "fi.db.v1.temporary", "other"] {
        fs::write(scratch.path.join(name), "").unwrap();
    }

    remove_copies(&scratch.path).unwrap();

    assert_eq!(copies(&scratch), [""; 0]);
    assert!(scratch.path.join("fi.db").is_file());
    assert!(scratch.path.join("other").is_file());
}

#[test]
fn a_copy_that_is_already_gone_is_no_error() {
    let failed = |kind: ErrorKind| unless_gone(Err(kind.into()));
    assert!(failed(ErrorKind::NotFound).is_ok());
    assert!(failed(ErrorKind::PermissionDenied).is_err());
    assert!(unless_gone(Ok(())).is_ok());
}
