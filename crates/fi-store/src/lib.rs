//! Sessions and their entries in `SQLite`, and the directory of each session.

use std::{
    collections::BTreeMap,
    fs::DirBuilder,
    io,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use fi_core::{Entry, Journal, Preamble, ToolSpec};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::value::RawValue;
use uuid::Uuid;

/// The version of [`SCHEMA`], kept in `user_version`.
const VERSION: i64 = 2;

const SCHEMA: &str = "
create table session (
  id         integer primary key,
  uuid       text    not null,
  cwd        text    not null,
  created_at integer not null,
  system     text    not null,
  tools      text    not null,
  head       integer references entry(id)
) strict;

create table entry (
  id         integer primary key,
  session    integer not null references session(id),
  parent     integer references entry(id),
  created_at integer not null,
  kind       text    not null,
  body       text    not null
) strict;
";

/// From the head of a session back to its last compaction, oldest first.
const CONTEXT: &str = "
with recursive path(id, parent, kind, body) as (
  select e.id, e.parent, e.kind, e.body from session s join entry e on e.id = s.head where s.id = ?1
  union all
  select e.id, e.parent, e.kind, e.body from path p join entry e on e.id = p.parent where p.kind <> 'compaction'
) select kind, body from path order by id
";

/// Why the store failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The data directory, or that of a session, could not be created.
    #[error("cannot create the directory {}", path.display())]
    Directory {
        /// The directory.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The database could not be opened or prepared.
    #[error("cannot open the database {}", path.display())]
    Open {
        /// The database.
        path: PathBuf,
        /// Why.
        #[source]
        source: rusqlite::Error,
    },
    /// Another version of fi wrote the database.
    #[error("{} has schema version {found}, this fi reads version {VERSION}", path.display())]
    Version {
        /// The database.
        path: PathBuf,
        /// Its version.
        found: i64,
    },
    /// The working directory cannot be stored as text.
    #[error("the working directory {} is not UTF-8", .0.display())]
    Cwd(PathBuf),
    /// The session could not be created.
    #[error("cannot create a session")]
    Create(#[source] rusqlite::Error),
    /// Something could not be written as JSON.
    #[error("cannot encode as JSON")]
    Encode(#[source] serde_json::Error),
    /// An entry could not be stored.
    #[error("cannot store an entry")]
    Append(#[source] rusqlite::Error),
    /// The entries could not be read.
    #[error("cannot read the entries")]
    Context(#[source] rusqlite::Error),
    /// A stored entry is not one this fi knows.
    #[error("cannot decode a stored {kind} entry")]
    Decode {
        /// Its kind.
        kind: String,
        /// Why.
        #[source]
        source: serde_json::Error,
    },
}

/// The database of all sessions.
#[derive(Debug)]
pub struct Store {
    connection: Connection,
    /// Where the sessions have their directories.
    sessions: PathBuf,
}

impl Store {
    /// Opens `fi.db` in `dir`, and creates both when missing.
    ///
    /// # Errors
    ///
    /// When they cannot be created or opened, or another version of fi wrote the database.
    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        let sessions = dir.join("sessions");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&sessions)
            .map_err(|source| StoreError::Directory {
                path: sessions.clone(),
                source,
            })?;
        let path = dir.join("fi.db");
        let failed = |source| StoreError::Open {
            path: path.clone(),
            source,
        };
        let mut connection = Connection::open(&path).map_err(failed)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(failed)?;
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(failed)?;
        let found = migrate(&mut connection).map_err(failed)?;
        if found != VERSION {
            return Err(StoreError::Version { path, found });
        }
        // After the version check, so that a database of another version stays as it is.
        connection
            .execute_batch("pragma journal_mode = wal")
            .map_err(failed)?;
        Ok(Self {
            connection,
            sessions,
        })
    }

    /// Creates a session, with what starts every one of its requests.
    ///
    /// # Errors
    ///
    /// When `cwd` is not UTF-8, or the session cannot be stored.
    pub fn create(
        self,
        cwd: &Path,
        system: &str,
        tools: &[ToolSpec],
    ) -> Result<Session, StoreError> {
        let cwd: &str = cwd
            .to_str()
            .ok_or_else(|| StoreError::Cwd(cwd.to_owned()))?;
        let specs: String = serde_json::to_string(tools).map_err(StoreError::Encode)?;
        let uuid = Uuid::new_v4();
        let (id, directory) = self.reserve()?;
        self.connection
            .execute(
                "insert into session (id, uuid, cwd, created_at, system, tools) \
                 values (?1, ?2, ?3, unixepoch(), ?4, ?5)",
                params![id, uuid.to_string(), cwd, system, specs],
            )
            .map_err(StoreError::Create)?;
        Ok(Session {
            connection: self.connection,
            id,
            uuid,
            directory,
            system: system.to_owned(),
            tools: tools.to_vec(),
        })
    }

    /// Takes a number for a new session by creating its directory, which only one process can do.
    fn reserve(&self) -> Result<(i64, PathBuf), StoreError> {
        let mut id: i64 = self
            .connection
            .query_row("select coalesce(max(id), 0) from session", [], |row| {
                row.get(0)
            })
            .map_err(StoreError::Create)?;
        loop {
            id = id.saturating_add(1);
            let directory = self.sessions.join(id.to_string());
            match DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => return Ok((id, directory)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => {
                    return Err(StoreError::Directory {
                        path: directory,
                        source,
                    });
                }
            }
        }
    }
}

/// Creates the schema of an empty database, and brings that of an older one up to date. Returns
/// the version the database has then.
fn migrate(connection: &mut Connection) -> Result<i64, rusqlite::Error> {
    // Immediate, so that two processes do not both find the database empty.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match found {
        0 => transaction.execute_batch(SCHEMA)?,
        1 => name_sessions(&transaction)?,
        _ => return Ok(found),
    }
    transaction.pragma_update(None, "user_version", VERSION)?;
    transaction.commit()?;
    Ok(VERSION)
}

/// Version 2: a session has a UUID.
fn name_sessions(connection: &Connection) -> Result<(), rusqlite::Error> {
    connection.execute_batch("alter table session add column uuid text not null default ''")?;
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
    Ok(())
}

/// One session, and the journal of its loop.
#[derive(Debug)]
pub struct Session {
    connection: Connection,
    id: i64,
    uuid: Uuid,
    directory: PathBuf,
    system: String,
    tools: Vec<ToolSpec>,
}

impl Session {
    /// The number of the session.
    #[must_use]
    pub fn id(&self) -> i64 {
        self.id
    }

    /// Where the session keeps its files. Only the user can read it.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// What starts every request of the session, as stored.
    #[must_use]
    pub fn preamble(&self) -> Preamble<'_> {
        Preamble {
            session: self.uuid,
            system: &self.system,
            tools: &self.tools,
        }
    }
}

impl Journal for Session {
    type Error = StoreError;

    fn context(&self) -> Result<Vec<Entry>, StoreError> {
        let mut statement = self
            .connection
            .prepare(CONTEXT)
            .map_err(StoreError::Context)?;
        let rows = statement
            .query_map([self.id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(StoreError::Context)?;
        rows.map(|row| {
            let (kind, body) = row.map_err(StoreError::Context)?;
            serde_json::from_str(&format!(r#"{{"{kind}":{body}}}"#))
                .map_err(|source| StoreError::Decode { kind, source })
        })
        .collect()
    }

    fn append(&mut self, entry: &Entry) -> Result<(), StoreError> {
        let json: String = serde_json::to_string(entry).map_err(StoreError::Encode)?;
        // An entry is externally tagged: one key, its kind, whose value is its body. The body
        // is borrowed as written, so `native` keeps its bytes.
        let tagged: BTreeMap<&str, &RawValue> =
            serde_json::from_str(&json).map_err(StoreError::Encode)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StoreError::Append)?;
        for (kind, body) in tagged {
            transaction
                .execute(
                    "insert into entry (session, parent, created_at, kind, body) \
                     values (?1, (select head from session where id = ?1), unixepoch(), ?2, ?3)",
                    params![self.id, kind, body.get()],
                )
                .map_err(StoreError::Append)?;
            transaction
                .execute(
                    "update session set head = ?2 where id = ?1",
                    [self.id, transaction.last_insert_rowid()],
                )
                .map_err(StoreError::Append)?;
        }
        transaction.commit().map_err(StoreError::Append)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt as _,
        path::{Path, PathBuf},
        process,
    };

    use fi_core::{
        Call, CallId, Compaction, Content, Effort, Entry, Journal, Origin, Part, ProviderId,
        ToolResult, ToolSpec, Usage,
    };
    use rusqlite::Connection;
    use serde_json::value::RawValue;
    use uuid::Uuid;

    use super::{Session, Store, StoreError};

    /// A directory that does not exist yet, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("fi-store-{}-{name}", process::id()));
            drop(fs::remove_dir_all(&path));
            Self(path)
        }

        fn session(&self) -> Session {
            Store::open(&self.0)
                .unwrap()
                .create(Path::new("/tmp"), "system", &[])
                .unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    fn raw(json: &str) -> Box<RawValue> {
        RawValue::from_string(json.to_owned()).unwrap()
    }

    fn text(text: &str) -> Entry {
        Entry::User(vec![Content::Text(text.to_owned())])
    }

    fn json(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| serde_json::to_string(entry).unwrap())
            .collect()
    }

    fn every_kind() -> Vec<Entry> {
        let native = r#"{"z": 1.0,  "a":[1e2, "\u00e9"]}"#;
        let origin = Origin {
            provider: ProviderId::new("p"),
            model: "m".to_owned(),
        };
        vec![
            Entry::Effort(Effort::Xhigh),
            Entry::User(vec![
                Content::Text("a \"quoted\"\nline".to_owned()),
                Content::Media {
                    mime: "image/png".to_owned(),
                    data: "aGk=".to_owned(),
                },
            ]),
            Entry::Assistant {
                origin: origin.clone(),
                parts: vec![
                    Part::Text("t".to_owned()),
                    Part::Call(Call {
                        id: CallId::new("c1"),
                        name: "nu".to_owned(),
                        input: raw(native),
                    }),
                ],
                native: raw(native),
                usage: Usage {
                    input: 1,
                    output: 2,
                    cache_read: 3,
                    cache_write: 4,
                },
            },
            Entry::Results(vec![ToolResult {
                call: CallId::new("c1"),
                content: Vec::new(),
                failed: true,
            }]),
            Entry::Compaction(Compaction::Native {
                origin,
                native: raw(native),
            }),
            Entry::Compaction(Compaction::View("view".to_owned())),
        ]
    }

    #[test]
    fn every_kind_of_entry_comes_back_as_stored() {
        let scratch = Scratch::new("kinds");
        let mut session = scratch.session();
        for entry in every_kind() {
            // A compaction hides what is before it, so each entry is read right away.
            session.append(&entry).unwrap();
            let last: Option<Entry> = session.context().unwrap().pop();
            assert_eq!(json(&[last.unwrap()]), json(&[entry]));
        }
        let database = Connection::open(scratch.0.join("fi.db")).unwrap();
        let mut statement = database
            .prepare("select kind from entry order by id")
            .unwrap();
        let kinds: Vec<String> = statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            kinds,
            [
                "effort",
                "user",
                "assistant",
                "results",
                "compaction",
                "compaction"
            ]
        );
    }

    #[test]
    fn the_context_starts_at_the_last_compaction() {
        let scratch = Scratch::new("compaction");
        let mut session = scratch.session();
        let view = |view: &str| Entry::Compaction(Compaction::View(view.to_owned()));
        for entry in [text("a"), view("first"), text("b"), view("last"), text("c")] {
            session.append(&entry).unwrap();
        }
        assert_eq!(
            json(&session.context().unwrap()),
            json(&[view("last"), text("c")])
        );
    }

    #[test]
    fn two_sessions_do_not_see_each_other() {
        let scratch = Scratch::new("sessions");
        let (mut first, mut second) = (scratch.session(), scratch.session());
        first.append(&text("a")).unwrap();
        second.append(&text("b")).unwrap();
        first.append(&text("c")).unwrap();
        assert_ne!(first.id(), second.id());
        assert_eq!(
            json(&first.context().unwrap()),
            json(&[text("a"), text("c")])
        );
        assert_eq!(json(&second.context().unwrap()), json(&[text("b")]));
    }

    #[test]
    fn the_preamble_is_stored() {
        let scratch = Scratch::new("preamble");
        let tools = [ToolSpec {
            name: "nu".to_owned(),
            description: "runs".to_owned(),
            input: raw(r#"{"type":  "object"}"#),
        }];
        let session = Store::open(&scratch.0)
            .unwrap()
            .create(Path::new("/tmp"), "system", &tools)
            .unwrap();
        assert_eq!(session.preamble().system, "system");
        let database = Connection::open(scratch.0.join("fi.db")).unwrap();
        let stored: (String, String) = database
            .query_row("select system, tools from session", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(
            stored,
            ("system".to_owned(), serde_json::to_string(&tools).unwrap())
        );
    }

    /// The UUIDs of the stored sessions, by number.
    fn uuids(scratch: &Scratch) -> Vec<Uuid> {
        let database = Connection::open(scratch.0.join("fi.db")).unwrap();
        let mut statement = database
            .prepare("select uuid from session order by id")
            .unwrap();
        let stored = statement.query_map([], |row| row.get::<_, String>(0));
        stored
            .unwrap()
            .map(|uuid| uuid.unwrap().parse().unwrap())
            .collect()
    }

    #[test]
    fn the_provider_gets_the_stored_uuid() {
        let scratch = Scratch::new("uuid");
        let sessions = [scratch.session(), scratch.session()];
        let given = sessions.map(|session| session.preamble().session);
        assert_ne!(given[0], given[1]);
        assert_eq!(uuids(&scratch), given);
    }

    #[test]
    fn a_database_of_version_1_gets_uuids_and_keeps_its_sessions() {
        let scratch = Scratch::new("version-1");
        let mut session = scratch.session();
        session.append(&text("a")).unwrap();
        drop(session);
        scratch.session();
        Connection::open(scratch.0.join("fi.db"))
            .unwrap()
            .execute_batch("alter table session drop column uuid; pragma user_version = 1")
            .unwrap();

        let store = Store::open(&scratch.0).unwrap();
        let given = uuids(&scratch);
        assert_eq!(given.len(), 2);
        assert_ne!(given[0], given[1]);
        assert!(!given.contains(&Uuid::nil()));
        let entries: i64 = store
            .connection
            .query_row("select count(*) from entry where session = 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(entries, 1);
        // Only once.
        assert_eq!(scratch.session().id(), 3);
        assert_eq!(uuids(&scratch)[..2], given);
    }

    #[test]
    fn a_new_directory_has_mode_0700() {
        let scratch = Scratch::new("mode");
        let nested = scratch.0.join("data");
        Store::open(&nested).unwrap();
        for dir in [&scratch.0, &nested] {
            let mode = fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn two_stores_give_different_numbers_and_directories() {
        let scratch = Scratch::new("stores");
        // Both are open before either creates a session.
        let stores = [(); 2].map(|()| Store::open(&scratch.0).unwrap());
        let [first, second] =
            stores.map(|store| store.create(Path::new("/tmp"), "system", &[]).unwrap());
        assert_eq!((first.id(), second.id()), (1, 2));
        assert_eq!(first.directory(), scratch.0.join("sessions/1"));
        assert_eq!(second.directory(), scratch.0.join("sessions/2"));
        assert!(first.directory().is_dir() && second.directory().is_dir());
    }

    #[test]
    fn a_number_whose_directory_exists_is_skipped() {
        let scratch = Scratch::new("skipped");
        fs::create_dir_all(scratch.0.join("sessions/1")).unwrap();
        fs::create_dir_all(scratch.0.join("sessions/2")).unwrap();
        assert_eq!(scratch.session().id(), 3);
        assert_eq!(scratch.session().id(), 4);
    }

    #[test]
    fn a_session_without_a_place_for_its_directory_is_refused() {
        let scratch = Scratch::new("no-place");
        let store = Store::open(&scratch.0).unwrap();
        fs::remove_dir(scratch.0.join("sessions")).unwrap();
        let error = store.create(Path::new("/tmp"), "system", &[]).unwrap_err();
        assert!(matches!(error, StoreError::Directory { .. }), "{error:?}");
    }

    #[test]
    fn the_directory_of_a_session_has_mode_0700() {
        let scratch = Scratch::new("session-mode");
        let session = scratch.session();
        let mode = fs::metadata(session.directory())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_database_of_a_newer_version_is_refused() {
        let scratch = Scratch::new("version");
        fs::create_dir_all(&scratch.0).unwrap();
        Connection::open(scratch.0.join("fi.db"))
            .unwrap()
            .pragma_update(None, "user_version", 3_i64)
            .unwrap();
        let error = Store::open(&scratch.0).unwrap_err();
        assert!(matches!(error, StoreError::Version { found: 3, .. }));
    }
}
