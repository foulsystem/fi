// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sessions and their entries, in `SQLite`, and the directory of each session.

mod catalog;
mod children;
mod derived;
mod entries;
mod import;
mod machine;
mod project;
mod search;
mod sqlite;

use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    fs::{self, DirBuilder, File, TryLockError},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use fi_core::{Entry, Journal, Preamble, ToolRun, ToolSpec, Try};
use serde_json::value::RawValue;
use tracing::info;
use uuid::Uuid;

pub use catalog::ListedModel;
pub use children::{Child, Descendant};
pub use derived::estimated_tokens;
pub use import::{Emit, Ending, Imported, Source};
pub use project::{Checkout, Commit, Places, Project, TagKind, UnknownTagKind};
pub use search::{Hit, Search};

/// Where the sessions have their directories, beside `fi.db`.
const SESSIONS: &str = "sessions";

/// The file of a session directory that the process using the session holds locked.
const LOCK: &str = "lock";

/// How many times the lock of a session is asked for before the session is said to be in use, and
/// how long after one another. [`locked`] holds it too, for a moment.
const TRIES: u32 = 20;
const APART: Duration = Duration::from_millis(10);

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
    /// The database could not be copied before its upgrade.
    #[error("cannot copy {} before its upgrade", path.display())]
    Copy {
        /// The database.
        path: PathBuf,
        /// Why.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// An older fi uses a session, so the database cannot be upgraded.
    #[error(
        "session {session} is open in an older fi: close it, so that {} can be upgraded",
        path.display()
    )]
    Older {
        /// The session.
        session: i64,
        /// The database.
        path: PathBuf,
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
    /// No entry has this number.
    #[error("no entry {0}")]
    NoSuchEntry(i64),
    /// The first day of a search is not a date.
    #[error("{0} is not a date: write it as 2026-01-31")]
    Date(String),
    /// The sessions could not be searched.
    #[error("cannot search the sessions")]
    Search(#[source] Box<dyn Error + Send + Sync>),
    /// No project has this number.
    #[error("no project {0}")]
    NoProject(i64),
    /// A project cannot be merged into itself.
    #[error("cannot merge project {0} with itself")]
    MergeSelf(i64),
    /// An entry says it was written at a time that cannot be.
    #[error("an entry was written {0} milliseconds after 1970")]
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
    /// That the session is continued could not be stored.
    #[error("cannot continue the session")]
    Resume(#[source] Box<dyn Error + Send + Sync>),
    /// Something could not be written as JSON.
    #[error("cannot encode as JSON")]
    Encode(#[source] serde_json::Error),
    /// A session of another agent could not be stored.
    #[error("cannot import the session")]
    Import(#[source] Box<dyn Error + Send + Sync>),
    /// An entry could not be stored.
    #[error("cannot store an entry")]
    Append(#[source] Box<dyn Error + Send + Sync>),
    /// The entries could not be read.
    #[error("cannot read the entries")]
    Context(#[source] Box<dyn Error + Send + Sync>),
    /// A project could not be read or changed.
    #[error("cannot read or change the projects")]
    Project(#[source] Box<dyn Error + Send + Sync>),
    /// The models or their prices could not be read or stored.
    #[error("cannot read or store the models and their prices")]
    Models(#[source] Box<dyn Error + Send + Sync>),
    /// The cost of a session could not be read.
    #[error("cannot read the cost of session {0}")]
    Cost(i64, #[source] Box<dyn Error + Send + Sync>),
    /// What a session last knew of the subscription could not be read.
    #[error("cannot read the quota of session {0}")]
    Quota(i64, #[source] Box<dyn Error + Send + Sync>),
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

/// What a new session is stored with.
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
    /// The agent that made it.
    origin: String,
    /// The fi that made or continued it, unless it is older than that.
    fi_version: Option<String>,
}

impl Stored {
    /// Its id for the provider, and its tools.
    fn parsed(&self) -> Result<(Uuid, Vec<ToolSpec>), StoreError> {
        let uuid =
            Uuid::parse_str(&self.uuid).map_err(|source| StoreError::Context(source.into()))?;
        let tools = serde_json::from_str(&self.tools)
            .map_err(|source| StoreError::Context(source.into()))?;
        Ok((uuid, tools))
    }
}

/// What is stored of a session, as read by who did not take it.
#[derive(Debug)]
pub struct Snapshot {
    uuid: Uuid,
    system: String,
    tools: Vec<ToolSpec>,
    /// Where the session keeps its files.
    pub directory: PathBuf,
    /// Each entry from the first of the session to its head, oldest first.
    pub history: Vec<Record>,
    /// The sessions that the calls of `history` started.
    pub children: Vec<Child>,
}

impl Snapshot {
    /// What starts every request of the session.
    #[must_use]
    pub fn preamble(&self) -> Preamble<'_> {
        Preamble {
            session: self.uuid,
            system: &self.system,
            tools: &self.tools,
        }
    }
}

/// What a request that is no turn of its session was sent for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aside {
    /// A side question. No entry is its own.
    Question,
    /// Keeping the cache of the request that this entry, a response, answers.
    Refresh(i64),
}

/// An entry as stored: its number, that of its parent, when in milliseconds since 1970, its kind
/// and its body.
type Row = (i64, Option<i64>, u64, String, String);

/// An entry of a session, with where and when it was stored.
#[derive(Debug)]
pub struct Record {
    /// Its number.
    pub id: i64,
    /// The entry it follows. `None` for a first one.
    pub parent: Option<i64>,
    /// When it was stored, to the millisecond.
    pub created_at: SystemTime,
    /// The entry.
    pub entry: Entry,
}

/// A session as a list of them shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSession {
    /// Its number.
    pub id: i64,
    /// What was first asked in it.
    pub title: String,
    /// The number of its project.
    pub project: i64,
    /// The name of its project.
    pub project_name: String,
    /// The directory it was created in.
    pub cwd: PathBuf,
    /// When it was last used, to the millisecond.
    pub last_active_at: SystemTime,
}

/// All sessions.
#[derive(Debug)]
pub struct Store {
    database: sqlite::Database,
    /// Where `fi.db` is.
    data: PathBuf,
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
        let sessions = dir.join(SESSIONS);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&sessions)
            .map_err(|source| StoreError::Directory {
                path: sessions.clone(),
                source,
            })?;
        let database = sqlite::Database::open(dir.join("fi.db"))?;
        Ok(Self {
            database,
            data: dir.to_owned(),
            sessions,
        })
    }

    /// Stores with each request that this fi was built from `commit`, when that is known.
    #[must_use]
    pub fn built_from(self, commit: Option<&'static str>) -> Self {
        Self {
            database: self.database.built_from(commit),
            ..self
        }
    }

    /// Creates a session, with what starts every one of its requests, in the project of `places`.
    ///
    /// # Errors
    ///
    /// When `cwd` is not UTF-8, or the session cannot be stored.
    pub fn create(
        self,
        cwd: &Path,
        system: &str,
        tools: &[ToolSpec],
        places: &Places,
    ) -> Result<Session, StoreError> {
        self.start(None, cwd, system, tools, places)
    }

    /// As [`Self::create`], for a session that a call of another one starts: its child. `call` is
    /// the number of the entry with that call. A child is left out of the lists of sessions, and
    /// its parent is told how it ended by [`Self::owed`].
    ///
    /// # Errors
    ///
    /// As [`Self::create`], and when there is no entry `call`.
    pub fn create_child(
        self,
        call: i64,
        cwd: &Path,
        system: &str,
        tools: &[ToolSpec],
        places: &Places,
    ) -> Result<Session, StoreError> {
        self.start(Some(call), cwd, system, tools, places)
    }

    fn start(
        self,
        called_by: Option<i64>,
        cwd: &Path,
        system: &str,
        tools: &[ToolSpec],
        places: &Places,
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
        let journal = self.database.create(&new, called_by, places)?;
        Ok(Session {
            journal,
            id,
            uuid,
            directory,
            cwd: PathBuf::from(cwd),
            system: system.to_owned(),
            tools: tools.to_vec(),
            foreign: false,
            checkout: Checkout::default(),
            _lock: lock,
        })
    }

    /// Continues session `id`.
    ///
    /// # Errors
    ///
    /// When there is no such session, another process uses it, or it cannot be read.
    pub fn resume(self, id: i64) -> Result<Session, StoreError> {
        let (lock, stored) = self.claim(id)?;
        if !stored {
            return Err(StoreError::NoSession(id));
        }
        let directory: PathBuf = self.directory(id);
        let stored: Stored = self.database.stored(id)?;
        let (uuid, tools) = stored.parsed()?;
        // Another agent made it: it has no system prompt and no tools until fi gives it its own.
        let foreign: bool = stored.fi_version.is_none() && stored.origin != "fi";
        if !foreign {
            self.database.resumed(id)?;
        }
        let journal = self.database.journal(id);
        Ok(Session {
            journal,
            id,
            uuid,
            directory,
            cwd: PathBuf::from(stored.cwd),
            system: stored.system,
            tools,
            foreign,
            checkout: Checkout::default(),
            _lock: lock,
        })
    }

    /// What is stored of session `id`, without taking it: also while it is in use.
    ///
    /// # Errors
    ///
    /// When there is no such session, or it cannot be read.
    pub fn snapshot(&self, id: i64) -> Result<Snapshot, StoreError> {
        let stored: Stored = self.database.stored(id)?;
        let (uuid, tools) = stored.parsed()?;
        Ok(Snapshot {
            uuid,
            system: stored.system,
            tools,
            directory: self.directory(id),
            history: records(self.database.history(id, None)?)?,
            children: self.database.children(id)?,
        })
    }

    /// Stores requests that are no turn of session `id`, which is not said to be used.
    ///
    /// # Errors
    ///
    /// When they cannot be stored.
    pub fn side_tries(&self, id: i64, aside: Aside, tries: &[Try]) -> Result<(), StoreError> {
        self.database.side_tries(id, aside, tries)
    }

    /// The number of the session of the directory `cwd` used last, children left out.
    ///
    /// # Errors
    ///
    /// When the sessions cannot be listed.
    pub fn latest(&self, cwd: &Path) -> Result<Option<i64>, StoreError> {
        // No session has a directory that is not text.
        let Some(cwd) = cwd.to_str() else {
            return Ok(None);
        };
        self.database.latest(cwd)
    }

    /// Every session in which something was asked, the one used last first, children left out.
    ///
    /// # Errors
    ///
    /// When the sessions cannot be listed.
    pub fn sessions(&self) -> Result<Vec<ListedSession>, StoreError> {
        self.database.sessions()
    }

    /// Deletes session `id`, after its children and theirs: from the database, then its directory.
    /// It also finishes a deletion that was interrupted. Returns the numbers of those deleted.
    ///
    /// # Errors
    ///
    /// When there is no such session, or another process uses one of them: nothing is deleted then.
    /// When one cannot be deleted, which the error names.
    pub fn remove(self, id: i64) -> Result<Vec<i64>, StoreError> {
        let (_lock, stored) = self.claim(id)?;
        let mut removed: Vec<i64> = self.database.below(id)?;
        let mut locks: Vec<File> = Vec::with_capacity(removed.len());
        for &child in &removed {
            locks.push(self.claim(child)?.0);
        }
        // Each keeps its row until the end, so that running this again finds those left below `id`.
        for &child in &removed {
            self.remove_directory(child)?;
            self.database.remove(child)?;
        }
        if stored {
            self.database.remove(id)?;
        }
        // The copies hold the text too, and go even if the database cannot be cleaned.
        let cleaned = sqlite::remove_copies(&self.data)
            .map_err(Box::from)
            .and_then(|()| self.database.clean());
        // Last, since running this again finishes a deletion as long as the directory is there.
        self.remove_directory(id)?;
        cleaned.map_err(|source| StoreError::Traces { id, source })?;
        removed.push(id);
        Ok(removed)
    }

    fn remove_directory(&self, id: i64) -> Result<(), StoreError> {
        fs::remove_dir_all(self.directory(id)).map_err(|source| StoreError::Remove {
            id,
            source: source.into(),
        })
    }

    /// Writes every entry of session `id` to `out`, as JSON lines. It does not take the session.
    ///
    /// # Errors
    ///
    /// When there is no such session, it cannot be read, or `out` cannot be written.
    pub fn export(&self, id: i64, out: &mut impl Write) -> Result<(), StoreError> {
        if !self.database.has(id)? {
            return Err(StoreError::NoSession(id));
        }
        self.database.export(id, out)?;
        out.flush().map_err(StoreError::Write)
    }

    fn directory(&self, id: i64) -> PathBuf {
        self.sessions.join(id.to_string())
    }

    /// Takes a session, and says whether it is stored: not when its deletion was interrupted. All
    /// that is read of it is read after this.
    fn claim(&self, id: i64) -> Result<(File, bool), StoreError> {
        let directory: PathBuf = self.directory(id);
        // A session of the database may have lost its directory. A number with no session gets
        // none.
        if !directory.is_dir() {
            if !self.database.has(id)? {
                return Err(StoreError::NoSession(id));
            }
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
        Ok((lock, self.database.has(id)?))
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

/// One session, and the journal of its loop.
#[derive(Debug)]
pub struct Session {
    journal: sqlite::Journal,
    id: i64,
    uuid: Uuid,
    directory: PathBuf,
    cwd: PathBuf,
    system: String,
    tools: Vec<ToolSpec>,
    /// Whether another agent made it, and fi did not continue it yet.
    foreign: bool,
    checkout: Checkout,
    /// Held while the session lives. Last, so the journal is closed first.
    _lock: File,
}

/// Whether a process holds the lock at `path`. It creates no file and keeps no lock.
fn locked(path: &Path) -> io::Result<bool> {
    let lock = match File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        opened => opened?,
    };
    // Shared, so that two that ask at once do not take each other for its user. Dropping the file
    // releases it.
    match lock.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(source)) => Err(source),
    }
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
    for _ in 0..TRIES {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => thread::sleep(APART),
            Err(TryLockError::Error(source)) => return Err(failed(source)),
        }
    }
    Err(StoreError::InUse(id))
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

    /// Whether another agent made the session and fi did not continue it: it has nothing that
    /// starts its requests until [`Self::adopt`].
    #[must_use]
    pub fn is_foreign(&self) -> bool {
        self.foreign
    }

    /// Makes a session of another agent one of fi, with what starts every one of its requests.
    ///
    /// # Errors
    ///
    /// When it cannot be stored.
    pub fn adopt(&mut self, system: &str, tools: &[ToolSpec]) -> Result<(), StoreError> {
        let specs: String = serde_json::to_string(tools).map_err(StoreError::Encode)?;
        self.journal.adopt(system, &specs)?;
        system.clone_into(&mut self.system);
        self.tools = tools.to_vec();
        self.foreign = false;
        Ok(())
    }

    /// Each entry from the first of the session to `to`, or to the head, through compactions,
    /// oldest first.
    ///
    /// # Errors
    ///
    /// When the session has no entry `to`, or it cannot be read.
    pub fn history(&self, to: Option<i64>) -> Result<Vec<Record>, StoreError> {
        let stored: Vec<Row> = self.journal.history(to)?;
        if let Some(to) = to
            && stored.is_empty()
        {
            return Err(self.no_entry(to));
        }
        records(stored)
    }

    /// Every entry of the session, on all its branches, in the order of their numbers.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub fn entries(&self) -> Result<Vec<Record>, StoreError> {
        records(self.journal.entries()?)
    }

    /// The model that its last turn asked for, also when no response came. `None` before the first
    /// request.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub fn asked_model(&self) -> Result<Option<String>, StoreError> {
        self.journal.asked_model()
    }

    /// When the cache of a request was last refreshed, by the response that answers it. Those never
    /// refreshed are left out.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub fn refreshed(&self) -> Result<HashMap<i64, SystemTime>, StoreError> {
        self.journal.refreshed()
    }

    /// The number of the project of the session.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub fn project(&self) -> Result<i64, StoreError> {
        self.journal.project()
    }

    /// The number of the entry that what is appended next follows. `None` before the first one.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub fn head(&self) -> Result<Option<i64>, StoreError> {
        self.journal.head()
    }

    /// Moves the head to `entry`, or to before the first entry: what is appended next follows it.
    /// No entry changes.
    ///
    /// # Errors
    ///
    /// When the session has no such entry, or the head cannot be stored.
    pub fn branch(&mut self, entry: Option<i64>) -> Result<(), StoreError> {
        let moved: bool = self.journal.branch(entry)?;
        match entry {
            Some(entry) if !moved => Err(self.no_entry(entry)),
            _ => Ok(()),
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

/// The records of `stored`.
fn records(stored: Vec<Row>) -> Result<Vec<Record>, StoreError> {
    stored
        .into_iter()
        .map(|(id, parent, millis, kind, body)| {
            let since = Duration::from_millis(millis);
            Ok(Record {
                id,
                parent,
                created_at: UNIX_EPOCH
                    .checked_add(since)
                    .ok_or(StoreError::Time(millis))?,
                entry: decode((kind, body))?,
            })
        })
        .collect()
}

/// The entry of a kind and body as stored.
fn decode((kind, body): (String, String)) -> Result<Entry, StoreError> {
    serde_json::from_str(&format!(r#"{{"{kind}":{body}}}"#))
        .map_err(|source| StoreError::Decode { kind, source })
}

/// The kind and body of the entry written as `json`, to store.
fn tagged(json: &str) -> Result<BTreeMap<&str, &RawValue>, StoreError> {
    // An entry is externally tagged: one key, its kind, whose value is its body. The body is
    // borrowed as written, so `native` keeps its bytes.
    serde_json::from_str(json).map_err(StoreError::Encode)
}

impl Journal for Session {
    type Error = StoreError;

    fn context(&self) -> Result<Vec<Entry>, StoreError> {
        self.journal.context()?.into_iter().map(decode).collect()
    }

    fn append(&mut self, entry: &Entry) -> Result<(), StoreError> {
        let json: String = serde_json::to_string(entry).map_err(StoreError::Encode)?;
        let commit: Option<Commit> = self.checkout.current();
        for (kind, body) in tagged(&json)? {
            let entry: i64 = self.journal.append(entry, kind, body, commit.as_ref())?;
            info!(entry, kind, "stored");
        }
        Ok(())
    }

    fn tries(&mut self, tries: &[Try], replied: bool) -> Result<(), StoreError> {
        self.journal.tries(tries, replied)
    }

    fn calls(&mut self, calls: &[ToolRun]) -> Result<(), StoreError> {
        self.journal.calls(calls)
    }
}

#[cfg(test)]
mod properties;

#[cfg(test)]
mod tests {
    mod catalog;
    mod children;
    mod derived;
    mod import;
    mod projects;
    mod records;
    mod search;
    mod tokens;

    use std::{
        fs::{self, File},
        os::unix::fs::PermissionsExt as _,
        path::{Path, PathBuf},
        process, thread,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use diesel::{
        Connection as _, ExpressionMethods as _, QueryDsl as _, RunQueryDsl as _, SqliteConnection,
        connection::SimpleConnection as _, dsl::sql, sql_types::BigInt,
    };
    use fi_core::{
        Call, CallId, Compaction, Content, Effort, Ended, Entry, Journal, Origin, Part, ProviderId,
        Report, ToolResult, ToolSpec, Usage,
    };
    use serde_json::value::RawValue;
    use uuid::Uuid;

    use super::{
        Places, Session, Store, StoreError,
        sqlite::{
            self,
            schema::{entry, session},
        },
    };

    /// A directory that does not exist yet, removed when dropped.
    pub(crate) struct Scratch {
        pub(crate) path: PathBuf,
    }

    /// What a session holds, read without the store.
    struct Written {
        uuid: Uuid,
        system: String,
        tools: String,
        kinds: Vec<String>,
    }

    /// A new session of `store` in `/tmp`.
    fn create(store: Store, tools: &[ToolSpec]) -> Result<Session, StoreError> {
        store.create(Path::new("/tmp"), "system", tools, &Places::default())
    }

    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            let id = process::id();
            let path = std::env::temp_dir().join(format!("fi-store-{id}-{name}"));
            drop(fs::remove_dir_all(&path));
            Self { path }
        }

        pub(crate) fn session(&self) -> Session {
            create(Store::open(&self.path).unwrap(), &[]).unwrap()
        }

        fn store(&self) -> Store {
            Store::open(&self.path).unwrap()
        }

        fn resume(&self, id: i64) -> Result<Session, StoreError> {
            self.store().resume(id)
        }

        pub(crate) fn latest(&self, cwd: &str) -> Option<i64> {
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
        pub(crate) fn database(&self) -> SqliteConnection {
            let path = self.path.join("fi.db");
            SqliteConnection::establish(path.to_str().unwrap()).unwrap()
        }

        fn written(&self, id: i64) -> Written {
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
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.path));
        }
    }

    pub(crate) fn raw(json: &str) -> Box<RawValue> {
        RawValue::from_string(json.to_owned()).unwrap()
    }

    pub(crate) fn text(text: &str) -> Entry {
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
                    fast: false,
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
            Entry::Report(Report {
                session: 2,
                entry: 3,
                task: "t".to_owned(),
                ended: Ended::Failed("why".to_owned()),
                text: "a\nb".to_owned(),
            }),
        ]
    }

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
            deferred: false,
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

    #[test]
    fn a_resumed_session_is_the_one_that_was_left() {
        let scratch = Scratch::new("resumed");
        let mut session = create(scratch.store(), &[nu_spec("Runs.")]).unwrap();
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

    #[test]
    fn a_session_in_use_is_refused() {
        let scratch = Scratch::new("in-use");
        let mut session = scratch.session();
        append(&mut session, &["a"]);
        let id = session.id();
        let used = || {
            session::table
                .find(id)
                .select(session::last_active_at)
                .first::<i64>(&mut scratch.database())
                .unwrap()
        };
        scratch
            .database()
            .batch_execute("update session set last_active_at = 0")
            .unwrap();
        let before = (used(), scratch.exported(id));

        let refused = |result: Result<(), StoreError>| {
            assert!(
                matches!(result, Err(StoreError::InUse(found)) if found == id),
                "{result:?}"
            );
        };
        refused(scratch.resume(id).map(drop));
        refused(scratch.store().remove(id).map(drop));
        assert_eq!(scratch.latest("/tmp"), Some(id));
        assert_eq!((used(), scratch.exported(id)), before);

        drop(session);
        drop(scratch.resume(id).unwrap());
        scratch.store().remove(id).unwrap();
    }

    #[test]
    fn a_look_at_whether_a_session_is_used_does_not_keep_it_from_being_opened() {
        let scratch = Scratch::new("looked-at");
        let id = scratch.session().id();
        let look = File::open(scratch.lock(id)).unwrap();
        look.try_lock_shared().unwrap();
        let looking = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            drop(look);
        });
        drop(scratch.resume(id).unwrap());
        looking.join().unwrap();
    }

    #[test]
    fn a_number_with_no_session_is_refused() {
        let scratch = Scratch::new("no-session");
        drop(scratch.session());

        let refused = |result: Result<(), StoreError>| {
            assert!(
                matches!(result, Err(StoreError::NoSession(7))),
                "{result:?}"
            );
        };
        refused(scratch.resume(7).map(drop));
        refused(scratch.store().remove(7).map(drop));
        refused(scratch.store().export(7, &mut Vec::new()));
        assert!(!scratch.path.join("sessions/7").exists());
    }

    #[test]
    fn latest_is_the_session_of_the_directory_used_last() {
        let scratch = Scratch::new("latest");
        assert_eq!(scratch.latest("/tmp"), None);
        let mut first = scratch.session();
        drop(scratch.session());
        drop(
            scratch
                .store()
                .create(Path::new("/var"), "system", &[], &Places::default())
                .unwrap(),
        );
        // As if they were all used long ago.
        let age = || {
            scratch
                .database()
                .batch_execute("update session set last_active_at = 0")
                .unwrap();
        };

        age();
        assert_eq!(scratch.latest("/tmp"), Some(2), "the higher number");
        append(&mut first, &["a"]);
        assert_eq!(scratch.latest("/tmp"), Some(1), "an entry was added");
        drop(first);
        age();
        drop(scratch.resume(1).unwrap());
        assert_eq!(scratch.latest("/tmp"), Some(1), "it was resumed");
        assert_eq!(scratch.latest("/var"), Some(3));
        assert_eq!(scratch.latest("/nowhere"), None);
    }

    #[test]
    fn a_session_of_another_agent_is_the_latest_once_fi_has_continued_it() {
        let scratch = Scratch::new("imported");
        drop(scratch.session());
        drop(scratch.session());
        scratch
            .database()
            .batch_execute(
                "update session set origin = 'pi', fi_version = null,
                 last_active_at = last_active_at + 100000 where id = 2",
            )
            .unwrap();
        assert_eq!(scratch.latest("/tmp"), Some(1));

        // To resume it changes nothing, to continue it does.
        let mut foreign = scratch.resume(2).unwrap();
        assert_eq!(scratch.latest("/tmp"), Some(1));
        foreign.adopt("system", &[]).unwrap();
        drop(foreign);
        assert_eq!(scratch.latest("/tmp"), Some(2));
        // A session of another origin that fi made counts too.
        scratch
            .database()
            .batch_execute("update session set origin = 'pi' where id = 1")
            .unwrap();
        drop(scratch.resume(1).unwrap());
        scratch
            .database()
            .batch_execute(
                "update session set last_active_at = last_active_at + 200000 where id = 1",
            )
            .unwrap();
        assert_eq!(scratch.latest("/tmp"), Some(1));
    }

    #[test]
    fn a_branch_goes_on_from_an_older_entry() {
        let scratch = Scratch::new("branch");
        let mut other = scratch.session();
        append(&mut other, &["other"; 10]);
        let mut session = scratch.session();
        append(&mut session, &["a", "b", "c"]);
        let id = session.id();
        let numbers = scratch.numbers(id);

        session.branch(Some(numbers[0])).unwrap();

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
        refused(session.branch(Some(foreign)));
        refused(session.history(Some(foreign)).map(drop));
        assert_eq!(scratch.exported(id), before);
        drop(session);
        let resumed = scratch.resume(id).unwrap();
        assert_eq!(json(&resumed.context().unwrap()), branched);
    }

    #[test]
    fn every_entry_of_a_session_is_read_with_its_parent() {
        let scratch = Scratch::new("entries");
        let mut session = scratch.session();
        append(&mut session, &["a", "b"]);
        let id = session.id();
        let numbers = scratch.numbers(id);
        session.branch(Some(numbers[0])).unwrap();
        append(&mut session, &["c"]);
        // Before the first entry: a second root.
        session.branch(None).unwrap();
        assert_eq!(session.head().unwrap(), None);
        assert_eq!(json(&session.context().unwrap()), json(&[]));
        append(&mut session, &["d"]);

        let entries = session.entries().unwrap();

        let numbers = scratch.numbers(id);
        assert_eq!(session.head().unwrap(), Some(numbers[3]));
        let said: Vec<_> = entries.iter().map(|e| (e.id, e.parent)).collect();
        assert_eq!(
            said,
            [
                (numbers[0], None),
                (numbers[1], Some(numbers[0])),
                (numbers[2], Some(numbers[0])),
                (numbers[3], None),
            ]
        );
        let texts: Vec<Entry> = entries.into_iter().map(|e| e.entry).collect();
        let all = [text("a"), text("b"), text("c"), text("d")];
        assert_eq!(json(&texts), json(&all));
        assert_eq!(json(&session.context().unwrap()), json(&[text("d")]));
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

    /// Adds a request, a tool call and a commit to the last entry of session `id`, as later
    /// versions of fi will, with `text` in them.
    fn record(scratch: &Scratch, id: i64, text: &str) {
        let last = format!("(select max(id) from entry where session = {id})");
        scratch
            .database()
            .batch_execute(&format!(
                "insert into request (session, entry, purpose, provider, subscription, model,
                   started_at) values ({id}, {last}, 'turn', 'p', 0, '{text}', 0);
                 insert into tool_call (session, entry, call, tool, started_at, failed,
                   output_bytes) values ({id}, {last}, '{text}', 'nu', 0, 0, 0);
                 insert into git_commit (project, hash, subject)
                   select project, '{id}', '{text}' from session where id = {id};
                 update entry set git_commit = last_insert_rowid() where id = {last};"
            ))
            .unwrap();
    }

    /// That no file under `directory` holds `marker`.
    fn assert_no_trace(directory: &Path, marker: &str) {
        for file in files(directory) {
            let bytes = fs::read(&file).unwrap();
            assert!(
                !bytes
                    .windows(marker.len())
                    .any(|window| window == marker.as_bytes()),
                "{}",
                file.display()
            );
        }
    }

    #[test]
    fn the_search_forgets_the_words_of_a_removed_session() {
        let scratch = Scratch::new("forgotten");
        let mut kept = scratch.session();
        // So many that SQLite does not merge the index of its own accord for one deletion.
        append(&mut kept, &["kept"; 100]);
        let mut removed = scratch.session();
        append(&mut removed, &["zqmarker"]);
        let id = removed.id();
        drop(removed);

        scratch.store().remove(id).unwrap();

        assert_no_trace(&scratch.path, "zqmarker");
    }

    #[test]
    fn a_removed_session_leaves_nothing_behind() {
        // One word, as the search keeps words.
        let marker = "zqmarker";
        let scratch = Scratch::new("removed");
        let mut kept = scratch.session();
        let mut removed = scratch
            .store()
            .create(
                Path::new("/tmp"),
                marker,
                &[nu_spec(marker)],
                &Places::default(),
            )
            .unwrap();
        // Entries of both, of many sizes, so that they share pages and fill others.
        for size in (1..200).map(|step| step * 37 % 1500) {
            append(&mut kept, &[&"k".repeat(size)]);
            append(&mut removed, &[&marker.repeat(size / 8 + 1)]);
        }
        append(&mut removed, &[&marker.repeat(5000), marker]);
        removed
            .append(&Entry::Results(vec![ToolResult {
                call: CallId::new("c"),
                content: vec![Content::Text(marker.to_owned())],
                failed: false,
            }]))
            .unwrap();
        fs::write(removed.directory().join("1.txt"), marker).unwrap();
        // As an upgrade leaves it.
        fs::write(scratch.path.join("fi.db.v2"), marker).unwrap();
        record(&scratch, removed.id(), marker);
        record(&scratch, kept.id(), "kept");
        let left = (seen(&kept), scratch.exported(kept.id()));
        let (id, directory) = (removed.id(), removed.directory().to_owned());
        drop(removed);

        // `kept` holds its connection, so the WAL stays and is read below.
        scratch.store().remove(id).unwrap();

        assert_eq!((seen(&kept), scratch.exported(kept.id())), left);
        let dangling = sql::<BigInt>("select count(*) from pragma_foreign_key_check")
            .get_result::<i64>(&mut scratch.database());
        assert_eq!(dangling, Ok(0));
        for table in ["request", "tool_call", "git_commit"] {
            let left = sql::<BigInt>(&format!("select count(*) from {table}"))
                .get_result::<i64>(&mut scratch.database());
            assert_eq!(left, Ok(1), "{table}");
        }
        assert!(!directory.exists());
        assert_no_trace(&scratch.path, marker);
        let resumed = scratch.resume(id);
        assert!(
            matches!(resumed, Err(StoreError::NoSession(_))),
            "{resumed:?}"
        );
    }

    #[test]
    fn a_copy_that_stays_is_reported() {
        let scratch = Scratch::new("copy-stays");
        let id = scratch.session().id();
        // Not a file, so it cannot be deleted as one.
        fs::create_dir(scratch.path.join("fi.db.v9")).unwrap();

        let error = scratch.store().remove(id);

        assert!(
            matches!(error, Err(StoreError::Traces { id: found, .. }) if found == id),
            "{error:?}"
        );
        assert!(matches!(scratch.resume(id), Err(StoreError::NoSession(_))));
        assert!(!scratch.path.join(format!("sessions/{id}")).exists());
    }

    #[test]
    fn an_interrupted_deletion_can_be_finished() {
        // Stopped before each step of a deletion: after none of them, after the rows, after the
        // copies, and after the cleaning, when only the directory is left.
        for done in 0_u8..4 {
            let scratch = Scratch::new(&format!("interrupted-{done}"));
            let session = scratch.session();
            let (id, directory) = (session.id(), session.directory().to_owned());
            drop(session);
            fs::write(directory.join("1.txt"), "output").unwrap();
            let copy = scratch.path.join("fi.db.v2");
            fs::write(&copy, "copy").unwrap();
            let store = scratch.store();
            if done > 0 {
                store.database.remove(id).unwrap();
                assert!(matches!(scratch.resume(id), Err(StoreError::NoSession(_))));
            }
            if done > 1 {
                sqlite::remove_copies(&scratch.path).unwrap();
            }
            if done > 2 {
                store.database.clean().unwrap();
            }
            drop(store);

            scratch.store().remove(id).unwrap();

            assert!(!directory.exists(), "{done}");
            assert!(!copy.exists(), "{done}");
            assert!(matches!(
                scratch.store().remove(id),
                Err(StoreError::NoSession(_))
            ));
        }
    }

    #[test]
    fn the_export_is_a_line_for_the_session_one_per_entry_and_the_head() {
        let scratch = Scratch::new("export");
        let mut session = create(scratch.store(), &[nu_spec("Runs.")]).unwrap();
        session.append(&Entry::Effort(Effort::Low)).unwrap();
        session.append(&text("a\nb")).unwrap();
        let written = scratch.written(session.id());

        // The session is locked.
        let export = scratch.exported(session.id());

        // Without the times, which are of the moment.
        let lines: Vec<String> = export
            .lines()
            .map(|line| match line.split_once(r#""created_at":"#) {
                Some((before, after)) => {
                    let after = after.trim_start_matches(|digit: char| digit.is_ascii_digit());
                    format!("{before}{}", after.trim_start_matches(','))
                }
                None => line.to_owned(),
            })
            .collect();
        let (uuid, tools) = (written.uuid, written.tools);
        assert_eq!(
            lines,
            [
                format!(
                    r#"{{"version":1,"id":1,"uuid":"{uuid}","cwd":"/tmp","system":"system","tools":{tools}}}"#
                ),
                r#"{"id":1,"parent":null,"effort":"low"}"#.to_owned(),
                r#"{"id":2,"parent":1,"user":[{"text":"a\nb"}]}"#.to_owned(),
                r#"{"head":2}"#.to_owned(),
            ]
        );
    }

    #[test]
    fn a_directory_with_only_a_file_of_lines_is_no_session() {
        let scratch = Scratch::new("lines");
        let directory = scratch.path.join("sessions/1");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("session.jsonl"), "{\"version\":1}\n").unwrap();

        assert_eq!(scratch.latest("/tmp"), None);
        for refused in [
            scratch.store().export(1, &mut Vec::new()),
            scratch.resume(1).map(drop),
        ] {
            assert!(
                matches!(refused, Err(StoreError::NoSession(1))),
                "{refused:?}"
            );
        }
        assert_eq!(scratch.session().id(), 2);
    }

    #[test]
    fn a_session_without_lock_or_directory_is_resumed() {
        let scratch = Scratch::new("old");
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
        assert_eq!(
            scratch.written(session.id()).kinds,
            [
                "effort",
                "user",
                "assistant",
                "results",
                "compaction",
                "compaction",
                "report"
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
    fn the_history_goes_through_compactions_along_one_branch() {
        let scratch = Scratch::new("history");
        let mut other = scratch.session();
        // Numbers of another session.
        append(&mut other, &["other"; 10]);
        let mut session = scratch.session();
        assert!(session.history(None).unwrap().is_empty());
        let view = |view: &str| Entry::Compaction(Compaction::View(view.to_owned()));
        let entries = [text("a"), view("first"), text("b"), view("last"), text("c")];
        // The times are whole milliseconds.
        let before = SystemTime::now() - Duration::from_millis(1);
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

        session.branch(Some(ids[1])).unwrap();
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
            deferred: false,
        }];
        let session = create(Store::open(&scratch.path).unwrap(), &tools).unwrap();
        assert_eq!(session.preamble().system, "system");
        let written = scratch.written(session.id());
        assert_eq!(written.system, "system");
        assert_eq!(
            written.tools,
            r#"[{"name":"nu","description":"runs","input":{"type":  "object"}}]"#
        );
    }

    #[test]
    fn the_provider_gets_the_stored_uuid() {
        let scratch = Scratch::new("uuid");
        let sessions = [scratch.session(), scratch.session()];
        let given = sessions
            .each_ref()
            .map(|session| session.preamble().session);
        assert_ne!(given[0], given[1]);
        let written = sessions.map(|session| scratch.written(session.id()).uuid);
        assert_eq!(written, given);
    }

    #[test]
    fn a_new_directory_has_mode_0700() {
        let scratch = Scratch::new("mode");
        let nested = scratch.path.join("data");
        create(Store::open(&nested).unwrap(), &[]).unwrap();
        for dir in [&scratch.path, &nested] {
            let mode = fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn two_stores_give_different_numbers_and_directories() {
        let scratch = Scratch::new("stores");
        // Both are open before either creates a session.
        let stores = [(); 2].map(|()| Store::open(&scratch.path).unwrap());
        let [first, second] = stores.map(|store| create(store, &[]).unwrap());
        assert_eq!((first.id(), second.id()), (1, 2));
        assert_eq!(first.directory(), scratch.path.join("sessions/1"));
        assert_eq!(second.directory(), scratch.path.join("sessions/2"));
        assert!(first.directory().is_dir() && second.directory().is_dir());
    }

    #[test]
    fn a_number_whose_directory_exists_is_skipped() {
        let scratch = Scratch::new("skipped");
        fs::create_dir_all(scratch.path.join("sessions/1")).unwrap();
        fs::create_dir_all(scratch.path.join("sessions/2")).unwrap();
        assert_eq!(scratch.session().id(), 3);
        assert_eq!(scratch.session().id(), 4);
    }

    #[test]
    fn a_session_without_a_place_for_its_directory_is_refused() {
        let scratch = Scratch::new("no-place");
        let store = Store::open(&scratch.path).unwrap();
        fs::remove_dir(scratch.path.join("sessions")).unwrap();
        let error = create(store, &[]).unwrap_err();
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
    fn a_newer_version_is_refused() {
        let scratch = Scratch::new("version");
        fs::create_dir_all(&scratch.path).unwrap();
        scratch
            .database()
            .batch_execute("pragma user_version = 8")
            .unwrap();
        let (error, newer) = (Store::open(&scratch.path).unwrap_err(), 8);
        assert!(
            matches!(error, StoreError::Version { found, .. } if found == newer),
            "{error:?}"
        );
    }

    #[test]
    fn each_line_says_when_it_was_written() {
        let now = || {
            let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            u64::try_from(since.as_millis()).unwrap()
        };
        let scratch = Scratch::new("times");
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

    #[test]
    fn a_session_that_lost_its_directory_keeps_its_number() {
        let scratch = Scratch::new("lost");
        fs::remove_dir_all(scratch.session().directory()).unwrap();
        assert_eq!(scratch.session().id(), 2);
    }
}
