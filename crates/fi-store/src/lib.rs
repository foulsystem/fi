//! Sessions and their entries, in `SQLite` or as JSON lines, and the directory of each session.

mod jsonl;
mod sqlite;

use std::{
    collections::BTreeMap,
    error::Error,
    fs::DirBuilder,
    io,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
};

use fi_core::{Entry, Journal, Preamble, ToolSpec};
use serde_json::value::RawValue;
use tracing::info;
use uuid::Uuid;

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
            system: system.to_owned(),
            tools: tools.to_vec(),
        })
    }

    /// Takes a number for a new session by creating its directory, which only one process can do.
    fn reserve(&self) -> Result<(i64, PathBuf), StoreError> {
        let mut id: i64 = self.database.last_session()?;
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
        let stored = match self.journal {
            Backend::Sqlite(ref journal) => journal.context()?,
            Backend::Jsonl(ref journal) => journal.context()?,
        };
        stored
            .into_iter()
            .map(|(kind, body)| {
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
        time::{SystemTime, UNIX_EPOCH},
    };

    use fi_core::{
        Call, CallId, Compaction, Content, Effort, Entry, Journal, Origin, Part, ProviderId,
        ToolResult, ToolSpec, Usage,
    };
    use rusqlite::Connection;
    use serde_json::value::RawValue;
    use uuid::Uuid;

    use super::{Format, Session, Store, StoreError};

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

        /// The file of a session stored as JSON lines.
        fn file(&self, id: i64) -> PathBuf {
            self.path.join(format!("sessions/{id}/session.jsonl"))
        }

        fn written(&self, id: i64) -> Written {
            match self.format {
                Format::Sqlite => {
                    let database = Connection::open(self.path.join("fi.db")).unwrap();
                    let (uuid, system, tools): (String, String, String) = database
                        .query_row(
                            "select uuid, system, tools from session where id = ?1",
                            [id],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                        )
                        .unwrap();
                    let mut statement = database
                        .prepare("select kind from entry where session = ?1 order by id")
                        .unwrap();
                    let kinds: Vec<String> = statement
                        .query_map([id], |row| row.get(0))
                        .unwrap()
                        .map(Result::unwrap)
                        .collect();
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
    );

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
                Connection::open(scratch.path.join("fi.db"))
                    .unwrap()
                    .pragma_update(None, "user_version", 3_i64)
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
        let scratch = Scratch::new("times", Format::Jsonl);
        let before = now();
        let mut session = scratch.session();
        session.append(&text("a")).unwrap();
        let after = now();
        let file = fs::read_to_string(scratch.file(session.id())).unwrap();
        let times: Vec<u64> = file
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
        let scratch = Scratch::new("lost", Format::Sqlite);
        fs::remove_dir(scratch.session().directory()).unwrap();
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
