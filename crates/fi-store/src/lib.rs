// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sessions and their entries, in `SQLite` or as JSON lines, and the directory of each session.

mod jsonl;
mod sqlite;

use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, DirBuilder, File, TryLockError},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use fi_core::{Entry, Journal, Preamble, ToolSpec};
use serde_json::value::RawValue;
use tracing::info;
use uuid::Uuid;

/// The file of a session directory that the process using the session holds locked. It is
/// modified when the lock is taken.
const LOCK: &str = "lock";

/// How a session is stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    /// In `fi.db`, with the other sessions.
    #[default]
    Sqlite,
    /// In `session.jsonl`, in the directory of the session.
    Jsonl,
}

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
    /// The store could not be opened or prepared.
    #[error("cannot open {}", path.display())]
    Open {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// Another version of fi wrote the file.
    #[error("{} has version {found}, this fi reads version {reads}", path.display())]
    Version {
        /// The file.
        path: PathBuf,
        /// Its version.
        found: i64,
        /// The one this fi reads.
        reads: i64,
    },
    /// The working directory cannot be stored as text.
    #[error("the working directory {} is not UTF-8", .0.display())]
    Cwd(PathBuf),
    /// Another process uses the session.
    #[error("session {0} is in use")]
    InUse(i64),
    /// The session could not be locked.
    #[error("cannot lock {}", path.display())]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// No session has this number.
    #[error("no session {0}")]
    NoSession(i64),
    /// An entry says it was written at a time that cannot be.
    #[error("an entry was written {0} seconds after 1970")]
    Time(u64),
    /// The session has no entry with this number.
    #[error("entry {entry} is not of session {session}")]
    NoEntry {
        /// The number asked for.
        entry: i64,
        /// The session.
        session: i64,
    },
    /// The sessions could not be listed.
    #[error("cannot list the sessions")]
    List(#[source] Box<dyn Error + Send + Sync>),
    /// A session could not be deleted.
    #[error("cannot delete session {id}")]
    Remove {
        /// The session.
        id: i64,
        /// Why.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// A session was deleted, but the database could not be cleaned of its text.
    #[error(
        "session {id} is deleted, but the database may still hold its text until the next fi rm"
    )]
    Traces {
        /// The session.
        id: i64,
        /// Why.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// An exported session could not be written.
    #[error("cannot write the session")]
    Write(#[source] io::Error),
    /// The session could not be created.
    #[error("cannot create a session")]
    Create(#[source] Box<dyn Error + Send + Sync>),
    /// Something could not be written as JSON.
    #[error("cannot encode as JSON")]
    Encode(#[source] serde_json::Error),
    /// An entry could not be stored.
    #[error("cannot store an entry")]
    Append(#[source] Box<dyn Error + Send + Sync>),
    /// The entries could not be read.
    #[error("cannot read the entries")]
    Context(#[source] Box<dyn Error + Send + Sync>),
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

/// What a new session is stored with, in every format.
#[derive(Clone, Copy, Debug)]
struct NewSession<'a> {
    id: i64,
    uuid: Uuid,
    cwd: &'a str,
    system: &'a str,
    /// The specs of the tools, as JSON.
    tools: &'a str,
}

/// What a stored session holds besides its entries, as read.
#[derive(Debug, diesel::Queryable, diesel::Selectable)]
#[diesel(table_name = crate::sqlite::schema::session)]
struct Stored {
    uuid: String,
    cwd: String,
    system: String,
    /// The specs of the tools, as JSON.
    tools: String,
}

/// An entry of a history as stored: its number, when in seconds since 1970, its kind and its body.
type Row = (i64, u64, String, String);

/// An entry of a session, with where and when it was stored.
#[derive(Debug)]
pub struct Record {
    /// Its number.
    pub id: i64,
    /// When it was stored, to the second.
    pub created_at: SystemTime,
    /// The entry.
    pub entry: Entry,
}

/// All sessions.
#[derive(Debug)]
pub struct Store {
    database: sqlite::Database,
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
        let database = sqlite::Database::open(dir.join("fi.db"))?;
        Ok(Self { database, sessions })
    }

    /// Creates a session, stored in `format`, with what starts every one of its requests.
    ///
    /// # Errors
    ///
    /// When `cwd` is not UTF-8, or the session cannot be stored.
    pub fn create(
        self,
        format: Format,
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
        let lock = lock(id, &directory)?;
        let new = NewSession {
            id,
            uuid,
            cwd,
            system,
            tools: &specs,
        };
        let journal = match format {
            Format::Sqlite => Backend::Sqlite(self.database.create(&new)?),
            Format::Jsonl => Backend::Jsonl(jsonl::Journal::create(&directory, &new)?),
        };
        Ok(Session {
            journal,
            id,
            uuid,
            directory,
            cwd: PathBuf::from(cwd),
            system: system.to_owned(),
            tools: tools.to_vec(),
            _lock: lock,
        })
    }

    /// Continues session `id`, in the format it is stored in.
    ///
    /// # Errors
    ///
    /// When there is no such session, another process uses it, or it cannot be read.
    pub fn resume(self, id: i64) -> Result<Session, StoreError> {
        let (lock, format) = self.claim(id)?;
        let directory: PathBuf = self.directory(id);
        let (journal, stored) = match format.ok_or(StoreError::NoSession(id))? {
            Format::Sqlite => {
                let stored: Stored = self.database.stored(id)?;
                (Backend::Sqlite(self.database.journal(id)), stored)
            }
            Format::Jsonl => {
                let journal = jsonl::Journal::at(&directory);
                let stored: Stored = journal.stored()?;
                (Backend::Jsonl(journal), stored)
            }
        };
        let uuid =
            Uuid::parse_str(&stored.uuid).map_err(|source| StoreError::Context(source.into()))?;
        let tools: Vec<ToolSpec> = serde_json::from_str(&stored.tools)
            .map_err(|source| StoreError::Context(source.into()))?;
        Ok(Session {
            journal,
            id,
            uuid,
            directory,
            cwd: PathBuf::from(stored.cwd),
            system: stored.system,
            tools,
            _lock: lock,
        })
    }

    /// The number of the session of the directory `cwd` used last, among those that can be read.
    ///
    /// # Errors
    ///
    /// When the sessions cannot be listed.
    pub fn latest(&self, cwd: &Path) -> Result<Option<i64>, StoreError> {
        // No session has a directory that is not text.
        let Some(cwd) = cwd.to_str() else {
            return Ok(None);
        };
        let failed = |source: io::Error| StoreError::List(source.into());
        let mut sessions: Vec<i64> = self.database.sessions_of(cwd)?;
        for entry in fs::read_dir(&self.sessions).map_err(failed)? {
            let directory: PathBuf = entry.map_err(failed)?.path();
            let name = directory.file_name().and_then(|name| name.to_str());
            let Some(id) = name.and_then(|name| name.parse().ok()) else {
                continue;
            };
            if jsonl::Journal::at(&directory)
                .stored()
                .is_ok_and(|stored| stored.cwd == cwd)
            {
                sessions.push(id);
            }
        }
        // By when it was used, then by number. One without a lock has no time, which is first.
        let mut used: Vec<(Option<SystemTime>, i64)> = sessions
            .into_iter()
            .map(|id| {
                let lock = fs::metadata(self.directory(id).join(LOCK));
                (lock.and_then(|lock| lock.modified()).ok(), id)
            })
            .collect();
        used.sort_unstable();
        Ok(used
            .into_iter()
            .rev()
            .map(|(_, id)| id)
            .find(|&id| self.context(id).is_ok()))
    }

    /// Deletes session `id`: from its store, then its directory. It also finishes a deletion that
    /// was interrupted.
    ///
    /// # Errors
    ///
    /// When there is no such session, another process uses it, or it cannot be deleted.
    pub fn remove(self, id: i64) -> Result<(), StoreError> {
        let (_lock, format) = self.claim(id)?;
        let directory: PathBuf = self.directory(id);
        let failed = |source: io::Error| StoreError::Remove {
            id,
            source: source.into(),
        };
        match format {
            Some(Format::Sqlite) => self.database.remove(id)?,
            // First, so that what is left of an interrupted deletion is no session.
            Some(Format::Jsonl) => fs::remove_file(directory.join(jsonl::FILE)).map_err(failed)?,
            None => {}
        }
        fs::remove_dir_all(&directory).map_err(failed)?;
        if format == Some(Format::Jsonl) {
            return Ok(());
        }
        self.database
            .clean()
            .map_err(|source| StoreError::Traces { id, source })
    }

    /// Writes every entry of session `id` to `out`, as the lines of its `session.jsonl`. It does
    /// not take the session.
    ///
    /// # Errors
    ///
    /// When there is no such session, it cannot be read, or `out` cannot be written.
    pub fn export(&self, id: i64, out: &mut impl Write) -> Result<(), StoreError> {
        match self.format(id)?.ok_or(StoreError::NoSession(id))? {
            Format::Sqlite => self.database.export(id, out)?,
            Format::Jsonl => jsonl::Journal::at(&self.directory(id)).export(out)?,
        }
        out.flush().map_err(StoreError::Write)
    }

    fn directory(&self, id: i64) -> PathBuf {
        self.sessions.join(id.to_string())
    }

    /// Where session `id` is stored: the database, else its `session.jsonl`.
    fn format(&self, id: i64) -> Result<Option<Format>, StoreError> {
        Ok(if self.database.has(id)? {
            Some(Format::Sqlite)
        } else if jsonl::Journal::at(&self.directory(id)).exists() {
            Some(Format::Jsonl)
        } else {
            None
        })
    }

    /// Takes a session, and says where it is stored: nowhere when its deletion was interrupted. All
    /// that is read of it is read after this.
    fn claim(&self, id: i64) -> Result<(File, Option<Format>), StoreError> {
        let directory: PathBuf = self.directory(id);
        // A session of the database may have lost its directory. A number with no session gets
        // none.
        if !directory.is_dir() {
            self.format(id)?.ok_or(StoreError::NoSession(id))?;
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&directory)
                .map_err(|source| StoreError::Directory {
                    path: directory.clone(),
                    source,
                })?;
        }
        let lock = lock(id, &directory)?;
        Ok((lock, self.format(id)?))
    }

    /// The context of session `id`, read without taking it.
    fn context(&self, id: i64) -> Result<Vec<Entry>, StoreError> {
        let stored = match self.format(id)?.ok_or(StoreError::NoSession(id))? {
            Format::Sqlite => self.database.context(id)?,
            Format::Jsonl => jsonl::Journal::at(&self.directory(id)).context()?,
        };
        stored.into_iter().map(decode).collect()
    }

    /// Takes a number for a new session by creating its directory, which only one process can do.
    fn reserve(&self) -> Result<(i64, PathBuf), StoreError> {
        let mut id: i64 = self.database.last_session()?;
        loop {
            id = id.saturating_add(1);
            let directory = self.directory(id);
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

/// Where the entries of a session are.
#[derive(Debug)]
enum Backend {
    Sqlite(sqlite::Journal),
    Jsonl(jsonl::Journal),
}

/// One session, and the journal of its loop.
#[derive(Debug)]
pub struct Session {
    journal: Backend,
    id: i64,
    uuid: Uuid,
    directory: PathBuf,
    cwd: PathBuf,
    system: String,
    tools: Vec<ToolSpec>,
    /// Held while the session lives. Last, so the journal is closed first.
    _lock: File,
}

/// Takes the session for this process, until the file is closed.
fn lock(id: i64, directory: &Path) -> Result<File, StoreError> {
    let path: PathBuf = directory.join(LOCK);
    let failed = |source| StoreError::Lock {
        path: path.clone(),
        source,
    };
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(failed)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(StoreError::InUse(id)),
        Err(TryLockError::Error(source)) => return Err(failed(source)),
    }
    file.set_modified(SystemTime::now()).map_err(failed)?;
    Ok(file)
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

    /// The directory the session was created in.
    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Each entry from the first of the session to `to`, or to the head, through compactions,
    /// oldest first.
    ///
    /// # Errors
    ///
    /// When the session has no entry `to`, or it cannot be read.
    pub fn history(&self, to: Option<i64>) -> Result<Vec<Record>, StoreError> {
        let stored: Vec<Row> = match self.journal {
            Backend::Sqlite(ref journal) => journal.history(to)?,
            Backend::Jsonl(ref journal) => journal.history(to)?,
        };
        if let Some(to) = to
            && stored.is_empty()
        {
            return Err(self.no_entry(to));
        }
        stored
            .into_iter()
            .map(|(id, seconds, kind, body)| {
                let since = Duration::from_secs(seconds);
                Ok(Record {
                    id,
                    created_at: UNIX_EPOCH
                        .checked_add(since)
                        .ok_or(StoreError::Time(seconds))?,
                    entry: decode((kind, body))?,
                })
            })
            .collect()
    }

    /// Moves the head to `entry`: what is appended next follows it. No entry changes.
    ///
    /// # Errors
    ///
    /// When the session has no such entry, or the head cannot be stored.
    pub fn branch(&mut self, entry: i64) -> Result<(), StoreError> {
        let moved: bool = match self.journal {
            Backend::Sqlite(ref journal) => journal.branch(entry)?,
            Backend::Jsonl(ref journal) => journal.branch(entry)?,
        };
        if moved {
            Ok(())
        } else {
            Err(self.no_entry(entry))
        }
    }

    fn no_entry(&self, entry: i64) -> StoreError {
        StoreError::NoEntry {
            entry,
            session: self.id,
        }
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

/// The entry of a kind and body as stored.
fn decode((kind, body): (String, String)) -> Result<Entry, StoreError> {
    serde_json::from_str(&format!(r#"{{"{kind}":{body}}}"#))
        .map_err(|source| StoreError::Decode { kind, source })
}

impl Journal for Session {
    type Error = StoreError;

    fn context(&self) -> Result<Vec<Entry>, StoreError> {
        let stored = match self.journal {
            Backend::Sqlite(ref journal) => journal.context()?,
            Backend::Jsonl(ref journal) => journal.context()?,
        };
        stored.into_iter().map(decode).collect()
    }

    fn append(&mut self, entry: &Entry) -> Result<(), StoreError> {
        let json: String = serde_json::to_string(entry).map_err(StoreError::Encode)?;
        // An entry is externally tagged: one key, its kind, whose value is its body. The body
        // is borrowed as written, so `native` keeps its bytes.
        let tagged: BTreeMap<&str, &RawValue> =
            serde_json::from_str(&json).map_err(StoreError::Encode)?;
        for (kind, body) in tagged {
            let entry: i64 = match self.journal {
                Backend::Sqlite(ref mut journal) => journal.append(kind, body)?,
                Backend::Jsonl(ref journal) => journal.append(kind, body)?,
            };
            info!(entry, kind, "stored");
        }
        Ok(())
    }
}

#[cfg(test)]
mod properties;

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs::{self, File},
        io::Write as _,
        os::unix::fs::PermissionsExt as _,
        path::{Path, PathBuf},
        process,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use diesel::{
        Connection as _, ExpressionMethods as _, QueryDsl as _, RunQueryDsl as _, SqliteConnection,
        connection::SimpleConnection as _, dsl::sql, sql_types::BigInt,
    };
    use fi_core::{
        Call, CallId, Compaction, Content, Effort, Entry, Journal, Origin, Part, ProviderId,
        ToolResult, ToolSpec, Usage,
    };
    use serde_json::value::RawValue;
    use uuid::Uuid;

    use super::{
        Format, Session, Store, StoreError,
        sqlite::schema::{entry, session},
    };

    /// A directory that does not exist yet, removed when dropped, and the format of its sessions.
    pub(crate) struct Scratch {
        path: PathBuf,
        format: Format,
    }

    /// What a session holds, read without the store.
    struct Written {
        uuid: Uuid,
        system: String,
        tools: String,
        kinds: Vec<String>,
    }

    impl Scratch {
        pub(crate) fn new(name: &str, format: Format) -> Self {
            let id = process::id();
            let path = std::env::temp_dir().join(format!("fi-store-{id}-{name}-{format:?}"));
            drop(fs::remove_dir_all(&path));
            Self { path, format }
        }

        pub(crate) fn session(&self) -> Session {
            self.create(Store::open(&self.path).unwrap(), &[]).unwrap()
        }

        fn create(&self, store: Store, tools: &[ToolSpec]) -> Result<Session, StoreError> {
            store.create(self.format, Path::new("/tmp"), "system", tools)
        }

        fn store(&self) -> Store {
            Store::open(&self.path).unwrap()
        }

        fn resume(&self, id: i64) -> Result<Session, StoreError> {
            self.store().resume(id)
        }

        fn latest(&self, cwd: &str) -> Option<i64> {
            self.store().latest(Path::new(cwd)).unwrap()
        }

        fn exported(&self, id: i64) -> String {
            let mut out: Vec<u8> = Vec::new();
            self.store().export(id, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        }

        /// The numbers of the entries of a session, on every branch.
        fn numbers(&self, id: i64) -> Vec<i64> {
            self.exported(id)
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .skip(1)
                .filter_map(|line| line["id"].as_i64())
                .collect()
        }

        fn lock(&self, id: i64) -> PathBuf {
            self.path.join(format!("sessions/{id}/lock"))
        }

        /// A connection of its own to the database.
        fn database(&self) -> SqliteConnection {
            let path = self.path.join("fi.db");
            SqliteConnection::establish(path.to_str().unwrap()).unwrap()
        }

        /// The file of a session stored as JSON lines.
        fn file(&self, id: i64) -> PathBuf {
            self.path.join(format!("sessions/{id}/session.jsonl"))
        }

        fn written(&self, id: i64) -> Written {
            match self.format {
                Format::Sqlite => {
                    let mut database = self.database();
                    let (uuid, system, tools): (String, String, String) = session::table
                        .find(id)
                        .select((session::uuid, session::system, session::tools))
                        .first(&mut database)
                        .unwrap();
                    let kinds: Vec<String> = entry::table
                        .filter(entry::session.eq(id))
                        .order(entry::id)
                        .select(entry::kind)
                        .load(&mut database)
                        .unwrap();
                    Written {
                        uuid: uuid.parse().unwrap(),
                        system,
                        tools,
                        kinds,
                    }
                }
                Format::Jsonl => {
                    let file = fs::read_to_string(self.file(id)).unwrap();
                    let mut lines = file.lines().map(|line| {
                        serde_json::from_str::<BTreeMap<String, Box<RawValue>>>(line).unwrap()
                    });
                    let header = lines.next().unwrap();
                    let string =
                        |field: &str| serde_json::from_str::<String>(header[field].get()).unwrap();
                    let kinds: Vec<String> = lines
                        .flat_map(BTreeMap::into_keys)
                        .filter(|key| !["id", "parent", "created_at"].contains(&key.as_str()))
                        .collect();
                    Written {
                        uuid: string("uuid").parse().unwrap(),
                        system: string("system"),
                        tools: header["tools"].get().to_owned(),
                        kinds,
                    }
                }
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.path));
        }
    }

    pub(crate) fn raw(json: &str) -> Box<RawValue> {
        RawValue::from_string(json.to_owned()).unwrap()
    }

    fn text(text: &str) -> Entry {
        Entry::User(vec![Content::Text(text.to_owned())])
    }

    pub(crate) fn json(entries: &[Entry]) -> Vec<String> {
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

    /// Runs each test on each format.
    macro_rules! on_each_format {
        ($($test:ident),* $(,)?) => {
            mod sqlite {
                $(#[test]
                fn $test() {
                    super::$test(crate::Format::Sqlite);
                })*
            }
            mod jsonl {
                $(#[test]
                fn $test() {
                    super::$test(crate::Format::Jsonl);
                })*
            }
        };
    }

    on_each_format!(
        every_kind_of_entry_comes_back_as_stored,
        the_context_starts_at_the_last_compaction,
        two_sessions_do_not_see_each_other,
        the_preamble_is_stored,
        the_provider_gets_the_stored_uuid,
        a_new_directory_has_mode_0700,
        two_stores_give_different_numbers_and_directories,
        a_number_whose_directory_exists_is_skipped,
        a_session_without_a_place_for_its_directory_is_refused,
        the_directory_of_a_session_has_mode_0700,
        a_newer_version_is_refused,
        a_resumed_session_is_the_one_that_was_left,
        a_session_in_use_is_refused,
        a_number_with_no_session_is_refused,
        latest_is_the_session_of_the_directory_used_last,
        a_branch_goes_on_from_an_older_entry,
        a_removed_session_leaves_nothing_behind,
        an_interrupted_deletion_can_be_finished,
        the_history_goes_through_compactions_along_one_branch,
    );

    /// What a session is, as the loop and the runtime see it.
    fn seen(session: &Session) -> (i64, Uuid, String, String, PathBuf, PathBuf, Vec<String>) {
        let preamble = session.preamble();
        (
            session.id(),
            preamble.session,
            preamble.system.to_owned(),
            serde_json::to_string(preamble.tools).unwrap(),
            session.directory().to_owned(),
            session.cwd().to_owned(),
            json(&session.context().unwrap()),
        )
    }

    fn nu_spec(description: &str) -> ToolSpec {
        ToolSpec {
            name: "nu".to_owned(),
            description: description.to_owned(),
            input: raw(r#"{"type":  "object"}"#),
        }
    }

    fn append(session: &mut Session, texts: &[&str]) {
        for entry in texts {
            session.append(&text(entry)).unwrap();
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn a_resumed_session_is_the_one_that_was_left(format: Format) {
        let scratch = Scratch::new("resumed", format);
        let mut session = scratch
            .create(scratch.store(), &[nu_spec("Runs.")])
            .unwrap();
        for entry in every_kind() {
            session.append(&entry).unwrap();
        }
        let left = seen(&session);
        drop(session);
        fs::remove_file(scratch.lock(left.0)).unwrap();

        let mut resumed = scratch.resume(left.0).unwrap();

        assert_eq!(seen(&resumed), left);
        assert_eq!(resumed.cwd(), Path::new("/tmp"));
        assert_eq!(mode(&scratch.lock(left.0)), 0o600);
        append(&mut resumed, &["next"]);
        let mut context = left.6;
        context.extend(json(&[text("next")]));
        assert_eq!(json(&resumed.context().unwrap()), context);
    }

    fn a_session_in_use_is_refused(format: Format) {
        let scratch = Scratch::new("in-use", format);
        let mut session = scratch.session();
        append(&mut session, &["a"]);
        let id = session.id();
        let used = || fs::metadata(scratch.lock(id)).unwrap().modified().unwrap();
        let before = (used(), scratch.exported(id));

        let refused = |result: Result<(), StoreError>| {
            assert!(
                matches!(result, Err(StoreError::InUse(found)) if found == id),
                "{result:?}"
            );
        };
        refused(scratch.resume(id).map(drop));
        refused(scratch.store().remove(id));
        assert_eq!(scratch.latest("/tmp"), Some(id));
        assert_eq!((used(), scratch.exported(id)), before);

        drop(session);
        drop(scratch.resume(id).unwrap());
        scratch.store().remove(id).unwrap();
    }

    fn a_number_with_no_session_is_refused(format: Format) {
        let scratch = Scratch::new("no-session", format);
        drop(scratch.session());

        let refused = |result: Result<(), StoreError>| {
            assert!(
                matches!(result, Err(StoreError::NoSession(7))),
                "{result:?}"
            );
        };
        refused(scratch.resume(7).map(drop));
        refused(scratch.store().remove(7));
        refused(scratch.store().export(7, &mut Vec::new()));
        assert!(!scratch.path.join("sessions/7").exists());
    }

    fn latest_is_the_session_of_the_directory_used_last(format: Format) {
        let scratch = Scratch::new("latest", format);
        assert_eq!(scratch.latest("/tmp"), None);
        drop(scratch.session());
        drop(scratch.session());
        drop(
            scratch
                .store()
                .create(format, Path::new("/var"), "system", &[])
                .unwrap(),
        );
        assert_eq!(scratch.latest("/tmp"), Some(2));
        drop(scratch.resume(1).unwrap());
        assert_eq!(scratch.latest("/tmp"), Some(1));
        assert_eq!(scratch.latest("/var"), Some(3));
        assert_eq!(scratch.latest("/nowhere"), None);

        let time = SystemTime::now();
        for id in [1, 2] {
            let lock = File::options().write(true).open(scratch.lock(id)).unwrap();
            lock.set_modified(time).unwrap();
        }
        assert_eq!(scratch.latest("/tmp"), Some(2), "the higher number");
        fs::remove_file(scratch.lock(2)).unwrap();
        assert_eq!(scratch.latest("/tmp"), Some(1), "before any with a lock");
        fs::remove_file(scratch.lock(1)).unwrap();
        assert_eq!(scratch.latest("/tmp"), Some(2), "the higher number");
    }

    fn a_branch_goes_on_from_an_older_entry(format: Format) {
        let scratch = Scratch::new("branch", format);
        let mut other = scratch.session();
        append(&mut other, &["other"; 10]);
        let mut session = scratch.session();
        append(&mut session, &["a", "b", "c"]);
        let id = session.id();
        let numbers = scratch.numbers(id);

        session.branch(numbers[0]).unwrap();

        assert_eq!(json(&session.context().unwrap()), json(&[text("a")]));
        append(&mut session, &["d"]);
        let branched = json(&[text("a"), text("d")]);
        assert_eq!(json(&session.context().unwrap()), branched);
        assert_eq!(scratch.numbers(id).len(), 4);
        let left = session.history(Some(numbers[2])).unwrap();
        let last = std::slice::from_ref(&left.last().unwrap().entry);
        assert_eq!(json(last), json(&[text("c")]));

        let foreign = *scratch.numbers(other.id()).last().unwrap();
        let before = scratch.exported(id);
        let refused = |result: Result<(), StoreError>| {
            assert!(
                matches!(result, Err(StoreError::NoEntry { entry, session })
                    if entry == foreign && session == id),
                "{result:?}"
            );
        };
        refused(session.branch(foreign));
        refused(session.history(Some(foreign)).map(drop));
        assert_eq!(scratch.exported(id), before);
        drop(session);
        let resumed = scratch.resume(id).unwrap();
        assert_eq!(json(&resumed.context().unwrap()), branched);
    }

    /// Every file under `directory`.
    fn files(directory: &Path) -> Vec<PathBuf> {
        fs::read_dir(directory)
            .unwrap()
            .flat_map(|entry| {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files(&path)
                } else {
                    vec![path]
                }
            })
            .collect()
    }

    fn a_removed_session_leaves_nothing_behind(format: Format) {
        let marker = "zq-marker";
        let scratch = Scratch::new("removed", format);
        let mut kept = scratch.session();
        let mut removed = scratch
            .store()
            .create(format, Path::new("/tmp"), marker, &[nu_spec(marker)])
            .unwrap();
        // Entries of both, of many sizes, so that they share pages and fill others.
        for size in (1..200).map(|step| step * 37 % 1500) {
            append(&mut kept, &[&"k".repeat(size)]);
            append(&mut removed, &[&marker.repeat(size / 8 + 1)]);
        }
        append(&mut removed, &[&marker.repeat(5000)]);
        fs::write(removed.directory().join("1.txt"), marker).unwrap();
        let left = (seen(&kept), scratch.exported(kept.id()));
        let (id, directory) = (removed.id(), removed.directory().to_owned());
        drop(removed);

        // `kept` holds its connection, so the WAL stays and is read below.
        scratch.store().remove(id).unwrap();

        assert_eq!((seen(&kept), scratch.exported(kept.id())), left);
        let dangling = sql::<BigInt>("select count(*) from pragma_foreign_key_check")
            .get_result::<i64>(&mut scratch.database());
        assert_eq!(dangling, Ok(0));
        assert!(!directory.exists());
        for file in files(&scratch.path) {
            let bytes = fs::read(&file).unwrap();
            assert!(
                !bytes
                    .windows(marker.len())
                    .any(|window| window == marker.as_bytes()),
                "{}",
                file.display()
            );
        }
        let resumed = scratch.resume(id);
        assert!(
            matches!(resumed, Err(StoreError::NoSession(_))),
            "{resumed:?}"
        );
    }

    fn an_interrupted_deletion_can_be_finished(format: Format) {
        let scratch = Scratch::new("interrupted", format);
        let session = scratch.session();
        let (id, directory) = (session.id(), session.directory().to_owned());
        drop(session);
        fs::write(directory.join("1.txt"), "output").unwrap();
        match format {
            Format::Sqlite => scratch.store().database.remove(id).unwrap(),
            Format::Jsonl => fs::remove_file(scratch.file(id)).unwrap(),
        }
        assert!(matches!(scratch.resume(id), Err(StoreError::NoSession(_))));

        scratch.store().remove(id).unwrap();

        assert!(!directory.exists());
        assert!(matches!(
            scratch.store().remove(id),
            Err(StoreError::NoSession(_))
        ));
    }

    #[test]
    fn latest_ranges_over_both_formats() {
        let scratch = Scratch::new("mixed", Format::Sqlite);
        let create = |format| {
            scratch
                .store()
                .create(format, Path::new("/tmp"), "system", &[])
                .unwrap()
                .id()
        };
        assert_eq!(create(Format::Sqlite), 1);
        assert_eq!(create(Format::Jsonl), 2);
        assert_eq!(scratch.latest("/tmp"), Some(2));
        drop(scratch.resume(1).unwrap());
        assert_eq!(scratch.latest("/tmp"), Some(1));
        drop(scratch.resume(2).unwrap());
        assert_eq!(scratch.latest("/tmp"), Some(2));
    }

    #[test]
    fn latest_skips_a_session_that_cannot_be_read() {
        let scratch = Scratch::new("unreadable", Format::Jsonl);
        for _ in 0..3_u8 {
            drop(scratch.session());
        }
        let mut stored = scratch
            .store()
            .create(Format::Sqlite, Path::new("/tmp"), "system", &[])
            .unwrap();
        append(&mut stored, &["a"]);
        drop(stored);
        diesel::update(entry::table)
            .set(entry::kind.eq("nonsense"))
            .execute(&mut scratch.database())
            .unwrap();
        let mut broken = File::options().append(true).open(scratch.file(2)).unwrap();
        broken.write_all(b"garbage\n").unwrap();
        fs::write(scratch.file(3), "{\"version\":2}\n").unwrap();

        assert_eq!(scratch.latest("/tmp"), Some(1));
    }

    #[test]
    fn both_formats_export_the_same_lines() {
        // Every line without what is of the moment or of the run, and without the head, which a
        // file only says after a branch.
        let lines = |export: &str| -> Vec<Vec<(String, String)>> {
            export
                .lines()
                .map(|line| serde_json::from_str::<BTreeMap<String, Box<RawValue>>>(line).unwrap())
                .filter(|fields| !fields.contains_key("head"))
                .map(|fields| {
                    fields
                        .into_iter()
                        .filter(|field| !["uuid", "created_at"].contains(&field.0.as_str()))
                        .map(|(name, value)| (name, value.get().to_owned()))
                        .collect()
                })
                .collect()
        };
        let filled = |format| {
            let scratch = Scratch::new("export", format);
            let mut session = scratch
                .create(scratch.store(), &[nu_spec("Runs.")])
                .unwrap();
            for entry in every_kind() {
                session.append(&entry).unwrap();
            }
            (scratch, session)
        };
        let (sqlite, stored) = filled(Format::Sqlite);
        let (jsonl, written) = filled(Format::Jsonl);

        // Both sessions are locked.
        let export = sqlite.exported(stored.id());

        assert_eq!(lines(&export), lines(&jsonl.exported(written.id())));
        assert_eq!(export.lines().last(), Some(r#"{"head":6}"#));

        let copy = Scratch::new("export-copy", Format::Jsonl);
        let directory = copy.path.join("sessions/1");
        fs::create_dir_all(&directory).unwrap();
        fs::write(copy.file(1), &export).unwrap();
        let mut left = seen(&stored);
        left.4 = directory;
        assert_eq!(seen(&copy.resume(1).unwrap()), left);
    }

    #[test]
    fn a_branch_after_a_cut_line_keeps_the_file_whole() {
        let scratch = Scratch::new("cut-branch", Format::Jsonl);
        let mut session = scratch.session();
        append(&mut session, &["a", "b"]);
        drop(session);
        let mut file = File::options().append(true).open(scratch.file(1)).unwrap();
        file.write_all(br#"{"id":3,"par"#).unwrap();
        assert!(scratch.exported(1).ends_with("]}\n"));

        let mut resumed = scratch.resume(1).unwrap();
        resumed.branch(1).unwrap();
        append(&mut resumed, &["c"]);

        assert_eq!(
            json(&resumed.context().unwrap()),
            json(&[text("a"), text("c")])
        );
        assert_eq!(scratch.numbers(1), [1, 2, 3]);
    }

    #[test]
    fn a_session_without_lock_or_directory_is_resumed() {
        let scratch = Scratch::new("old", Format::Sqlite);
        let mut session = scratch.session();
        append(&mut session, &["a"]);
        let left = seen(&session);
        drop(session);
        fs::remove_dir_all(&left.4).unwrap();
        assert_eq!(scratch.latest("/tmp"), Some(1));

        let resumed = scratch.resume(1).unwrap();

        assert_eq!(seen(&resumed), left);
        assert_eq!(mode(&left.4), 0o700);
        assert_eq!(mode(&scratch.lock(1)), 0o600);
    }

    fn every_kind_of_entry_comes_back_as_stored(format: Format) {
        let scratch = Scratch::new("kinds", format);
        let mut session = scratch.session();
        for entry in every_kind() {
            // A compaction hides what is before it, so each entry is read right away.
            session.append(&entry).unwrap();
            let last: Option<Entry> = session.context().unwrap().pop();
            assert_eq!(json(&[last.unwrap()]), json(&[entry]));
        }
        assert_eq!(
            scratch.written(session.id()).kinds,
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

    fn the_context_starts_at_the_last_compaction(format: Format) {
        let scratch = Scratch::new("compaction", format);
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

    fn the_history_goes_through_compactions_along_one_branch(format: Format) {
        let scratch = Scratch::new("history", format);
        let mut other = scratch.session();
        // More than this session will have: JSON lines numbers each session from 1.
        append(&mut other, &["other"; 10]);
        let mut session = scratch.session();
        assert!(session.history(None).unwrap().is_empty());
        let view = |view: &str| Entry::Compaction(Compaction::View(view.to_owned()));
        let entries = [text("a"), view("first"), text("b"), view("last"), text("c")];
        // The times are whole seconds.
        let before = SystemTime::now() - Duration::from_secs(1);
        for entry in &entries {
            session.append(entry).unwrap();
        }
        let ids = scratch.numbers(session.id());
        let history = |session: &Session, to: Option<i64>| {
            let records = session.history(to).unwrap();
            assert!(records.iter().all(|record| {
                record.created_at >= before && record.created_at <= SystemTime::now()
            }));
            let (ids, entries): (Vec<i64>, Vec<Entry>) = records
                .into_iter()
                .map(|record| (record.id, record.entry))
                .unzip();
            (ids, json(&entries))
        };
        assert_eq!(history(&session, None), (ids.clone(), json(&entries)));
        assert_eq!(
            history(&session, Some(ids[2])),
            (ids[..3].to_vec(), json(&entries[..3]))
        );

        session.branch(ids[1]).unwrap();
        append(&mut session, &["d"]);
        let added = scratch.numbers(session.id())[5];
        assert_eq!(
            history(&session, None),
            (
                vec![ids[0], ids[1], added],
                json(&[text("a"), view("first"), text("d")])
            )
        );
        // The branch left behind is still there.
        assert_eq!(history(&session, Some(ids[4])).0, ids);

        let of_other = scratch.numbers(other.id())[9];
        for unknown in [of_other, added + 1] {
            let refused = session.history(Some(unknown)).map(drop);
            assert!(
                matches!(refused, Err(StoreError::NoEntry { entry, .. }) if entry == unknown),
                "{refused:?}"
            );
        }
    }

    fn two_sessions_do_not_see_each_other(format: Format) {
        let scratch = Scratch::new("sessions", format);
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

    fn the_preamble_is_stored(format: Format) {
        let scratch = Scratch::new("preamble", format);
        let tools = [ToolSpec {
            name: "nu".to_owned(),
            description: "runs".to_owned(),
            input: raw(r#"{"type":  "object"}"#),
        }];
        let session = scratch
            .create(Store::open(&scratch.path).unwrap(), &tools)
            .unwrap();
        assert_eq!(session.preamble().system, "system");
        let written = scratch.written(session.id());
        assert_eq!(written.system, "system");
        assert_eq!(written.tools, serde_json::to_string(&tools).unwrap());
    }

    fn the_provider_gets_the_stored_uuid(format: Format) {
        let scratch = Scratch::new("uuid", format);
        let sessions = [scratch.session(), scratch.session()];
        let given = sessions
            .each_ref()
            .map(|session| session.preamble().session);
        assert_ne!(given[0], given[1]);
        let written = sessions.map(|session| scratch.written(session.id()).uuid);
        assert_eq!(written, given);
    }

    fn a_new_directory_has_mode_0700(format: Format) {
        let scratch = Scratch::new("mode", format);
        let nested = scratch.path.join("data");
        scratch.create(Store::open(&nested).unwrap(), &[]).unwrap();
        for dir in [&scratch.path, &nested] {
            let mode = fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    fn two_stores_give_different_numbers_and_directories(format: Format) {
        let scratch = Scratch::new("stores", format);
        // Both are open before either creates a session.
        let stores = [(); 2].map(|()| Store::open(&scratch.path).unwrap());
        let [first, second] = stores.map(|store| scratch.create(store, &[]).unwrap());
        assert_eq!((first.id(), second.id()), (1, 2));
        assert_eq!(first.directory(), scratch.path.join("sessions/1"));
        assert_eq!(second.directory(), scratch.path.join("sessions/2"));
        assert!(first.directory().is_dir() && second.directory().is_dir());
    }

    fn a_number_whose_directory_exists_is_skipped(format: Format) {
        let scratch = Scratch::new("skipped", format);
        fs::create_dir_all(scratch.path.join("sessions/1")).unwrap();
        fs::create_dir_all(scratch.path.join("sessions/2")).unwrap();
        assert_eq!(scratch.session().id(), 3);
        assert_eq!(scratch.session().id(), 4);
    }

    fn a_session_without_a_place_for_its_directory_is_refused(format: Format) {
        let scratch = Scratch::new("no-place", format);
        let store = Store::open(&scratch.path).unwrap();
        fs::remove_dir(scratch.path.join("sessions")).unwrap();
        let error = scratch.create(store, &[]).unwrap_err();
        assert!(matches!(error, StoreError::Directory { .. }), "{error:?}");
    }

    fn the_directory_of_a_session_has_mode_0700(format: Format) {
        let scratch = Scratch::new("session-mode", format);
        let session = scratch.session();
        let mode = fs::metadata(session.directory())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    fn a_newer_version_is_refused(format: Format) {
        let scratch = Scratch::new("version", format);
        let (error, newer) = match format {
            Format::Sqlite => {
                fs::create_dir_all(&scratch.path).unwrap();
                scratch
                    .database()
                    .batch_execute("pragma user_version = 3")
                    .unwrap();
                (Store::open(&scratch.path).unwrap_err(), 3)
            }
            Format::Jsonl => {
                let session = scratch.session();
                fs::write(scratch.file(session.id()), "{\"version\":2}\n").unwrap();
                (session.context().unwrap_err(), 2)
            }
        };
        assert!(
            matches!(error, StoreError::Version { found, .. } if found == newer),
            "{error:?}"
        );
    }

    #[test]
    fn a_file_cut_in_its_last_line_keeps_the_entries_before_it() {
        let scratch = Scratch::new("cut", Format::Jsonl);
        let mut session = scratch.session();
        session.append(&text("a")).unwrap();
        // Cuts inside a character too.
        session.append(&text("é€🎉")).unwrap();
        let file = scratch.file(session.id());
        let whole = fs::read(&file).unwrap();
        let last = whole[..whole.len() - 1]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .unwrap()
            + 1;
        for cut in last..whole.len() {
            fs::write(&file, &whole[..cut]).unwrap();
            let read = session.context().unwrap();
            assert_eq!(json(&read), json(&[text("a")]), "cut at {cut}");
            session.append(&text("c")).unwrap();
            let read = session.context().unwrap();
            assert_eq!(json(&read), json(&[text("a"), text("c")]), "cut at {cut}");
            let after = fs::read_to_string(&file).unwrap();
            assert!(after.ends_with('\n') && after.lines().count() == 3);
            for line in after.lines() {
                serde_json::from_str::<serde_json::Value>(line).unwrap();
            }
        }
    }

    #[test]
    fn a_broken_line_before_the_end_is_an_error() {
        let scratch = Scratch::new("broken", Format::Jsonl);
        let mut session = scratch.session();
        session.append(&text("a")).unwrap();
        session.append(&text("b")).unwrap();
        let file = scratch.file(session.id());
        let whole = fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = whole.lines().collect();
        for broken in [
            "",
            "{\"id\":1,",
            r#"{"id":1,"parent":7,"created_at":0,"user":[]}"#,
            r#"{"head":7}"#,
        ] {
            let text_of_file = format!("{}\n{broken}\n{}\n", lines[0], lines[2]);
            fs::write(&file, &text_of_file).unwrap();
            for error in [
                session.context().unwrap_err(),
                session.append(&text("c")).unwrap_err(),
            ] {
                let StoreError::Context(cause) = error else {
                    panic!("{error:?}");
                };
                assert!(cause.to_string().starts_with("line 2 of "), "{cause}");
            }
            assert_eq!(fs::read_to_string(&file).unwrap(), text_of_file);
        }
    }

    #[test]
    fn a_head_line_moves_the_head() {
        let scratch = Scratch::new("head", Format::Jsonl);
        let mut session = scratch.session();
        session.append(&text("a")).unwrap();
        session.append(&text("b")).unwrap();
        let mut file = File::options()
            .append(true)
            .open(scratch.file(session.id()))
            .unwrap();
        file.write_all(b"{\"head\": 1}\n").unwrap();
        assert_eq!(json(&session.context().unwrap()), json(&[text("a")]));
        session.append(&text("c")).unwrap();
        assert_eq!(
            json(&session.context().unwrap()),
            json(&[text("a"), text("c")])
        );
    }

    #[test]
    fn each_line_says_when_it_was_written() {
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
        };
        for format in [Format::Sqlite, Format::Jsonl] {
            let scratch = Scratch::new("times", format);
            let before = now();
            let mut session = scratch.session();
            session.append(&text("a")).unwrap();
            let after = now();
            let times: Vec<u64> = scratch
                .exported(session.id())
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter_map(|line| line["created_at"].as_u64())
                .collect();
            assert_eq!(times.len(), 2);
            assert!(
                times.iter().all(|time| (before..=after).contains(time)),
                "{times:?}"
            );
        }
    }

    #[test]
    fn a_session_that_lost_its_directory_keeps_its_number() {
        let scratch = Scratch::new("lost", Format::Sqlite);
        fs::remove_dir_all(scratch.session().directory()).unwrap();
        assert_eq!(scratch.session().id(), 2);
    }

    #[test]
    fn the_file_of_a_session_has_mode_0600() {
        let scratch = Scratch::new("file-mode", Format::Jsonl);
        let session = scratch.session();
        let file = fs::metadata(scratch.file(session.id())).unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }
}
