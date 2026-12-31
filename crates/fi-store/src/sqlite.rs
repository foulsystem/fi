// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! All sessions in `fi.db`. Its schema has one module per version, each changing what the one
//! before it left. A released module never changes, so every database gets the same schema, new
//! or old.

mod catalog;
mod children;
mod import;
mod project;
mod records;
pub(crate) mod schema;
mod search;
mod v1;
mod v2;
mod v3;
mod v4;
mod v5;
mod v6;
mod v7;

use std::{
    cell::{RefCell, RefMut},
    error::Error,
    fmt,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use diesel::{
    BoolExpressionMethods as _, Connection as _, ExpressionMethods as _, JoinOnDsl as _,
    OptionalExtension as _, QueryDsl as _, QueryResult, QueryableByName, RunQueryDsl as _,
    SelectableHelper as _, SqliteConnection,
    connection::SimpleConnection as _,
    dsl::{exists, max, select, sql},
    sql_query,
    sql_types::{BigInt, Bool, Integer, Nullable, Text},
};
use fi_core::{Entry, Origin, Usage};
// Builds SQLite into the program.
use libsqlite3_sys as _;
use serde::Deserialize;
use serde_json::value::RawValue;
use uuid::Uuid;

use self::{
    project::{commit_of, project_of},
    schema::{entry, machine as machines, project as projects, session},
};
use crate::{
    Commit, LOCK, ListedSession, NewSession, Places, Row, SESSIONS, StoreError, Stored,
    catalog::since_1970, derived, entries, locked, machine::Machine,
};

/// The version this fi reads, kept in `user_version`.
const VERSION: i64 = 7;

/// What `session.fi_version` says of this fi.
const FI: &str = env!("CARGO_PKG_VERSION");

/// How each connection starts: how many milliseconds to wait for another process, as
/// [`Database::clean`] holds a large database for seconds.
const START: &str = "pragma busy_timeout = 30000";

/// From the head of a session back to its last compaction, oldest first.
///
/// The path holds no body, here and in [`HISTORY`]: SQLite would copy each one into the path, then
/// again to sort them.
const CONTEXT: &str = "
with recursive path(id, parent, kind) as (
  select e.id, e.parent, e.kind from session s join entry e on e.id = s.head where s.id = $1
  union all
  select e.id, e.parent, e.kind from path p join entry e on e.id = p.parent where p.kind <> 'compaction'
) select kind, body from entry where id in (select id from path) order by id
";

/// From an entry of a session, or from its head, back to its first, or to the one after `?3`.
/// Oldest first.
const HISTORY: &str = "
with recursive path(id, parent) as (
  select e.id, e.parent from session s
  join entry e on e.id = coalesce(?2, s.head) and e.session = s.id
  where s.id = ?1 and e.id > coalesce(?3, 0)
  union all
  select e.id, e.parent from path p join entry e on e.id = p.parent
  where e.id > coalesce(?3, 0)
) select id, parent, created_at, kind, body from entry where id in (select id from path) order by id
";

/// Every entry of a session.
const ENTRIES: &str = "
select id, parent, created_at, kind, body from entry where session = ?1 order by id
";

/// Moves the head of the session `?1` to its entry `?2`, or to none. No row changes when `?2` is
/// not one of its entries.
const BRANCH: &str = "
update session set head = ?2 where id = ?1
  and (?2 is null or exists (select 1 from entry where id = ?2 and session = ?1))
";

/// From an entry back to the response before it, or to a compaction: what was added since that
/// response, newest first, then the response with its body. An effort is nothing added.
const ADDED: &str = "
with recursive back(id, parent, kind, response) as (
  select id, parent, kind, iif(kind = 'assistant', body, null) from entry where id = ?
  union all
  select e.id, e.parent, e.kind, iif(e.kind = 'assistant', e.body, null)
  from back b join entry e on e.id = b.parent where b.kind not in ('assistant', 'compaction')
) select id, response from back where kind <> 'effort' order by id desc
";

/// The database.
#[derive(Debug)]
pub(crate) struct Database(Connection);

/// One session in the database.
#[derive(Debug)]
pub(crate) struct Journal {
    connection: Connection,
    session: i64,
}

/// Diesel changes the connection even to read, which callers need not know.
struct Connection {
    sqlite: RefCell<SqliteConnection>,
    /// The commit this fi was built from.
    commit: Option<&'static str>,
}

impl Connection {
    /// The connection, for one query or transaction.
    fn get(&self) -> RefMut<'_, SqliteConnection> {
        self.sqlite.borrow_mut()
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Connection")
    }
}

/// An entry as [`CONTEXT`] gives it.
#[derive(QueryableByName)]
struct Current {
    #[diesel(sql_type = Text)]
    kind: String,
    #[diesel(sql_type = Text)]
    body: String,
}

/// An entry as [`HISTORY`] and [`ENTRIES`] give it.
#[derive(QueryableByName)]
struct Past {
    #[diesel(sql_type = BigInt)]
    id: i64,
    #[diesel(sql_type = Nullable<BigInt>)]
    parent: Option<i64>,
    #[diesel(sql_type = BigInt)]
    created_at: i64,
    #[diesel(sql_type = Text)]
    kind: String,
    #[diesel(sql_type = Text)]
    body: String,
}

/// An entry as [`ADDED`] gives it.
#[derive(QueryableByName)]
struct Step {
    #[diesel(sql_type = BigInt)]
    id: i64,
    /// Its body, when it is a response.
    #[diesel(sql_type = Nullable<Text>)]
    response: Option<String>,
}

/// Why an upgrade did not happen.
#[derive(Debug, thiserror::Error)]
enum UpgradeError {
    #[error(transparent)]
    Database(#[from] diesel::result::Error),
    #[error(transparent)]
    Refused(#[from] StoreError),
}

/// What of a stored response tells the size of what came after it.
#[derive(Deserialize)]
struct Answered {
    origin: Origin,
    usage: Usage,
}

impl Database {
    /// Opens the database at `path`, and creates or upgrades it.
    pub(crate) fn open(path: PathBuf) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open {
            path: path.clone(),
            source,
        };
        let connected = || -> Result<(SqliteConnection, i64), Box<dyn Error + Send + Sync>> {
            let mut connection =
                SqliteConnection::establish(path.to_str().ok_or("the path is not UTF-8")?)?;
            connection.batch_execute(START)?;
            let found = version(&mut connection)?;
            Ok((connection, found))
        };
        let (mut connection, found) = connected().map_err(failed)?;
        if (1..VERSION).contains(&found) {
            // So that a refused upgrade leaves no copy. The upgrade looks again.
            refuse_older(&path)?;
            copy(&mut connection, &path, found).map_err(|source| StoreError::Copy {
                path: path.clone(),
                source,
            })?;
        }
        let version = upgrade(&mut connection, &path).map_err(|error| match error {
            UpgradeError::Database(source) => failed(source.into()),
            UpgradeError::Refused(refused) => refused,
        })?;
        if version != VERSION {
            return Err(StoreError::Version {
                path,
                found: version,
                reads: VERSION,
            });
        }
        // After the version check, so that a database of another version stays as it is.
        connection
            .batch_execute("pragma journal_mode = wal")
            .map_err(|source| failed(source.into()))?;
        Ok(Self(Connection {
            sqlite: RefCell::new(connection),
            commit: None,
        }))
    }

    /// Stores with each request that this fi was built from `commit`.
    pub(crate) fn built_from(self, commit: Option<&'static str>) -> Self {
        Self(Connection { commit, ..self.0 })
    }

    /// The highest number of a session of the database, or 0.
    pub(crate) fn last_session(&self) -> Result<i64, StoreError> {
        session::table
            .select(max(session::id))
            .first(&mut *self.0.get())
            .map(|last: Option<i64>| last.unwrap_or(0))
            .map_err(|source| StoreError::Create(source.into()))
    }

    /// Whether session `id` is in the database.
    pub(crate) fn has(&self, id: i64) -> Result<bool, StoreError> {
        select(exists(session::table.find(id)))
            .get_result(&mut *self.0.get())
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// The number of the session of the directory `cwd` used last, among those that fi made or
    /// continued, or could have, and that no call started.
    pub(crate) fn latest(&self, cwd: &str) -> Result<Option<i64>, StoreError> {
        session::table
            .filter(session::cwd.eq(cwd))
            .filter(session::called_by.is_null())
            .filter(
                session::fi_version
                    .is_not_null()
                    .or(session::origin.eq("fi")),
            )
            .order((session::last_active_at.desc(), session::id.desc()))
            .select(session::id)
            .first(&mut *self.0.get())
            .optional()
            .map_err(|source| StoreError::List(source.into()))
    }

    /// The sessions that have a title and that no call started, the one used last first.
    pub(crate) fn sessions(&self) -> Result<Vec<ListedSession>, StoreError> {
        let rows: Vec<(i64, Option<String>, i64, String, String, i64)> = session::table
            .inner_join(projects::table.on(projects::id.eq(session::project)))
            .filter(session::title.is_not_null())
            .filter(session::called_by.is_null())
            .order((session::last_active_at.desc(), session::id.desc()))
            .select((
                session::id,
                session::title,
                projects::id,
                projects::name,
                session::cwd,
                session::last_active_at,
            ))
            .load(&mut *self.0.get())
            .map_err(|source| StoreError::List(source.into()))?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, title, project, project_name, cwd, at)| {
                Some(ListedSession {
                    id,
                    title: title?,
                    project,
                    project_name,
                    cwd: cwd.into(),
                    last_active_at: since_1970(unsigned(at)),
                })
            })
            .collect())
    }

    /// Records that session `id` is continued.
    pub(crate) fn resumed(&self, id: i64) -> Result<(), StoreError> {
        self.0
            .get()
            .immediate_transaction(|connection| {
                let now = time();
                // The session stays of the machine it was made on.
                machine_of(connection, Machine::this().as_ref(), now)?;
                sql_query(
                    "update session set last_active_at = ?, fi_version = coalesce(fi_version, ?) \
                     where id = ?",
                )
                .bind::<BigInt, _>(now)
                .bind::<Text, _>(FI)
                .bind::<BigInt, _>(id)
                .execute(connection)
            })
            .map(|_| ())
            .map_err(|source: diesel::result::Error| StoreError::Resume(source.into()))
    }

    /// What session `id` is stored with.
    pub(crate) fn stored(&self, id: i64) -> Result<Stored, StoreError> {
        session::table
            .find(id)
            .select(Stored::as_select())
            .first(&mut *self.0.get())
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// Each entry of session `id` from the one after `after`, or from the first, to its head, oldest
    /// first.
    pub(crate) fn history(&self, id: i64, after: Option<i64>) -> Result<Vec<Row>, StoreError> {
        history(&self.0, id, None, after)
    }

    /// The journal of the stored session `id`.
    pub(crate) fn journal(self, id: i64) -> Journal {
        Journal {
            connection: self.0,
            session: id,
        }
    }

    /// Writes session `id` as the lines of `fi entries`.
    pub(crate) fn export(&self, id: i64, out: &mut impl Write) -> Result<(), StoreError> {
        type Rows = Vec<(i64, Option<i64>, i64, String, String)>;
        // One transaction, so that the head is one of the entries written. It ends before the
        // writing, which a slow reader can hold up for long.
        let (stored, created_at, head, rows): (Stored, i64, Option<i64>, Rows) = self
            .0
            .get()
            .transaction(|connection| {
                let (stored, created_at, head) = session::table
                    .find(id)
                    .select((Stored::as_select(), session::created_at, session::head))
                    .first(connection)?;
                let rows = entry::table
                    .filter(entry::session.eq(id))
                    .order(entry::id)
                    .select((
                        entry::id,
                        entry::parent,
                        entry::created_at,
                        entry::kind,
                        entry::body,
                    ))
                    .load(connection)?;
                Ok((stored, created_at, head, rows))
            })
            .map_err(|source: diesel::result::Error| StoreError::Context(source.into()))?;
        let session = NewSession {
            id,
            uuid: Uuid::parse_str(&stored.uuid)
                .map_err(|source| StoreError::Context(source.into()))?,
            cwd: &stored.cwd,
            system: &stored.system,
            tools: &stored.tools,
        };
        let mut lines: String = entries::header(&session, unsigned(created_at));
        for (id, parent, created_at, kind, body) in rows {
            let body: &RawValue = serde_json::from_str(&body).map_err(StoreError::Encode)?;
            let entry = entries::Entry {
                parent,
                created_at: unsigned(created_at),
                kind: &kind,
                body,
            };
            lines.push_str(&entries::entry(id, &entry));
        }
        lines.extend(head.map(entries::head));
        out.write_all(lines.as_bytes()).map_err(StoreError::Write)
    }

    /// Deletes all that is of session `id`, and the commits that no entry names any more. Some of
    /// their bytes stay until [`Self::clean`].
    pub(crate) fn remove(&self, id: i64) -> Result<(), StoreError> {
        let delete = format!(
            "{}
             delete from session where id = {id};
             delete from git_commit where not exists
               (select 1 from entry where entry.git_commit = git_commit.id);",
            erase(id)
        );
        self.0
            .get()
            .immediate_transaction(|connection| connection.batch_execute(&delete))
            .map_err(|source| StoreError::Remove {
                id,
                source: source.into(),
            })
    }

    /// Writes the files again without what was deleted. Overwriting it instead would miss the
    /// copies that SQLite leaves in its pages when it moves entries. The search keeps the words
    /// of deleted rows until it is optimised.
    pub(crate) fn clean(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        let mut connection = self.0.get();
        connection.batch_execute("insert into search (search) values ('optimize'); vacuum")?;
        // The old pages stay in the database until the WAL is copied over them.
        let (blocked, _, _): (i32, i32, i32) =
            sql::<(Integer, Integer, Integer)>("pragma wal_checkpoint(truncate)")
                .get_result(&mut *connection)?;
        if blocked != 0_i32 {
            return Err("another process is reading the database".into());
        }
        Ok(())
    }

    /// Stores a new session, in the project of its places. `called_by` is the entry with the call
    /// that started it, if one did.
    pub(crate) fn create(
        self,
        new: &NewSession<'_>,
        called_by: Option<i64>,
        places: &Places,
    ) -> Result<Journal, StoreError> {
        let NewSession {
            id,
            uuid,
            cwd,
            system,
            tools,
        } = *new;
        self.0
            .get()
            .immediate_transaction(|connection| {
                let now = time();
                let path = places.directory.as_deref().unwrap_or(cwd);
                let project = project_of(connection, path, places.remote.as_deref(), now)?;
                let machine = machine_of(connection, Machine::this().as_ref(), now)?;
                diesel::insert_into(session::table)
                    .values((
                        session::id.eq(id),
                        session::uuid.eq(uuid.to_string()),
                        session::project.eq(project),
                        session::fi_version.eq(FI),
                        session::cwd.eq(cwd),
                        session::created_at.eq(now),
                        session::last_active_at.eq(now),
                        session::system.eq(system),
                        session::tools.eq(tools),
                        session::machine.eq(machine),
                        session::called_by.eq(called_by),
                    ))
                    .execute(connection)
            })
            .map_err(|source: diesel::result::Error| StoreError::Create(source.into()))?;
        Ok(self.journal(id))
    }
}

impl Journal {
    /// Gives a session of another agent what starts its requests, and records that fi continues
    /// it. `tools` are their specs, as JSON.
    pub(crate) fn adopt(&self, system: &str, tools: &str) -> Result<(), StoreError> {
        self.connection
            .get()
            .immediate_transaction(|connection| {
                let now = time();
                machine_of(connection, Machine::this().as_ref(), now)?;
                diesel::update(session::table.find(self.session))
                    .set((
                        session::system.eq(system),
                        session::tools.eq(tools),
                        session::fi_version.eq(FI),
                        session::last_active_at.eq(now),
                    ))
                    .execute(connection)
            })
            .map(|_| ())
            .map_err(|source: diesel::result::Error| StoreError::Resume(source.into()))
    }

    /// The kind and body of each entry from the last compaction to the head, oldest first.
    pub(crate) fn context(&self) -> Result<Vec<(String, String)>, StoreError> {
        context(&self.connection, self.session)
    }

    /// Each entry from the first to `to`, or to the head, oldest first. Nothing when `to` is not
    /// one of the session.
    pub(crate) fn history(&self, to: Option<i64>) -> Result<Vec<Row>, StoreError> {
        history(&self.connection, self.session, to, None)
    }

    pub(crate) fn entries(&self) -> Result<Vec<Row>, StoreError> {
        let rows: Vec<Past> = sql_query(ENTRIES)
            .bind::<BigInt, _>(self.session)
            .load(&mut *self.connection.get())
            .map_err(|source| StoreError::Context(source.into()))?;
        Ok(rows.into_iter().map(row).collect())
    }

    pub(crate) fn project(&self) -> Result<i64, StoreError> {
        session::table
            .find(self.session)
            .select(session::project)
            .first(&mut *self.connection.get())
            .map_err(|source| StoreError::Context(source.into()))
    }

    pub(crate) fn head(&self) -> Result<Option<i64>, StoreError> {
        session::table
            .find(self.session)
            .select(session::head)
            .first(&mut *self.connection.get())
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// Moves the head to entry `id`, or to none. False when it is not one of the session.
    pub(crate) fn branch(&self, id: Option<i64>) -> Result<bool, StoreError> {
        sql_query(BRANCH)
            .bind::<BigInt, _>(self.session)
            .bind::<Nullable<BigInt>, _>(id)
            .execute(&mut *self.connection.get())
            .map(|moved| moved == 1)
            .map_err(|source| StoreError::Append(source.into()))
    }

    /// Adds an entry after the head, with what is computed from it, and returns its number. `kind`
    /// and `body` are those of `entry`, as stored, and `commit` is what was checked out.
    pub(crate) fn append(
        &self,
        entry: &Entry,
        kind: &str,
        body: &RawValue,
        commit: Option<&Commit>,
    ) -> Result<i64, StoreError> {
        let session = session::table.find(self.session);
        self.connection
            .get()
            .immediate_transaction(|connection| {
                let parent: Option<i64> = session.select(session::head).first(connection)?;
                let mut output: Option<i64> = None;
                if let Entry::Assistant {
                    ref origin, usage, ..
                } = *entry
                {
                    count_added(connection, parent, origin, usage)?;
                    output = counted(usage.output);
                }
                let git_commit: Option<i64> = commit
                    .map(|commit| commit_of(connection, self.session, commit))
                    .transpose()?;
                let now = time();
                let id: i64 = diesel::insert_into(entry::table)
                    .values((
                        entry::session.eq(self.session),
                        entry::parent.eq(parent),
                        entry::created_at.eq(now),
                        entry::kind.eq(kind),
                        entry::body.eq(body.get()),
                        entry::message_tokens.eq(output),
                        entry::git_commit.eq(git_commit),
                        entry::git_branch.eq(commit.and_then(|commit| commit.branch.as_deref())),
                        entry::git_dirty.eq(commit.map(|commit| commit.dirty)),
                    ))
                    .returning(entry::id)
                    .get_result(connection)?;
                derived::store(connection, self.session, id, entry)?;
                diesel::update(session)
                    .set((session::head.eq(id), session::last_active_at.eq(now)))
                    .execute(connection)?;
                Ok(id)
            })
            .map_err(|source: diesel::result::Error| StoreError::Append(source.into()))
    }
}

/// Each entry of `session` from the one after `after`, or from the first, to `to`, or to the head,
/// oldest first.
fn history(
    connection: &Connection,
    session: i64,
    to: Option<i64>,
    after: Option<i64>,
) -> Result<Vec<Row>, StoreError> {
    let rows: Vec<Past> = sql_query(HISTORY)
        .bind::<BigInt, _>(session)
        .bind::<Nullable<BigInt>, _>(to)
        .bind::<Nullable<BigInt>, _>(after)
        .load(&mut *connection.get())
        .map_err(|source| StoreError::Context(source.into()))?;
    Ok(rows.into_iter().map(row).collect())
}

/// The row of `past`.
fn row(past: Past) -> Row {
    let created_at: u64 = unsigned(past.created_at);
    (past.id, past.parent, created_at, past.kind, past.body)
}

/// Deletes the entries of session `id`, and all that is of them.
fn erase(id: i64) -> String {
    // The head first: it names an entry.
    format!(
        "update session set head = null where id = {id};
         delete from search where rowid in (select id from entry where session = {id});
         delete from request where session = {id};
         delete from tool_call where session = {id};
         delete from entry where session = {id};"
    )
}

/// The number of `machine`, which is stored when it is new, and is seen at `now`.
fn machine_of(
    connection: &mut SqliteConnection,
    machine: Option<&Machine>,
    now: i64,
) -> QueryResult<Option<i64>> {
    let Some(machine) = machine else {
        return Ok(None);
    };
    // All but the id can change.
    let seen = (
        machines::name.eq(&machine.name),
        machines::os.eq(machine.os),
        machines::arch.eq(machine.arch),
        machines::last_seen.eq(now),
    );
    diesel::insert_into(machines::table)
        .values((
            machines::uid.eq(&machine.uid),
            machines::first_seen.eq(now),
            seen,
        ))
        .on_conflict(machines::uid)
        .do_update()
        .set(seen)
        .returning(machines::id)
        .get_result(connection)
        .map(Some)
}

/// A count of tokens to store: 0 is none.
fn counted(tokens: u64) -> Option<i64> {
    i64::try_from(tokens).ok().filter(|tokens| *tokens > 0)
}

/// Counts the tokens of the entry added before a response of `origin`, after `parent`: what its
/// prompt holds beyond the prompt and the output of the response before. Only when one entry was
/// added, both responses are of one model, and no compaction is between them.
fn count_added(
    connection: &mut SqliteConnection,
    parent: Option<i64>,
    origin: &Origin,
    usage: Usage,
) -> QueryResult<()> {
    let steps: Vec<Step> = sql_query(ADDED)
        .bind::<Nullable<BigInt>, _>(parent)
        .load(connection)?;
    let [ref added, ref before] = *steps.as_slice() else {
        return Ok(());
    };
    let Some(ref body) = before.response else {
        return Ok(());
    };
    let before: Answered = serde_json::from_str(body)
        .map_err(|source| diesel::result::Error::DeserializationError(Box::new(source)))?;
    if before.origin != *origin {
        return Ok(());
    }
    // The context after a response is its prompt and its output.
    let prompt = usage.context().saturating_sub(usage.output);
    if let Some(tokens) = counted(prompt.saturating_sub(before.usage.context())) {
        let uncounted = entry::table
            .find(added.id)
            .filter(entry::message_tokens.is_null());
        diesel::update(uncounted)
            .set(entry::message_tokens.eq(tokens))
            .execute(connection)?;
    }
    Ok(())
}

/// The kind and body of each entry from the last compaction to the head of `session`, oldest first.
fn context(connection: &Connection, session: i64) -> Result<Vec<(String, String)>, StoreError> {
    let rows: Vec<Current> = sql_query(CONTEXT)
        .bind::<BigInt, _>(session)
        .load(&mut *connection.get())
        .map_err(|source| StoreError::Context(source.into()))?;
    Ok(rows.into_iter().map(|row| (row.kind, row.body)).collect())
}

/// Now, as the database keeps it.
fn time() -> i64 {
    millis(SystemTime::now())
}

/// `time`, as the database keeps it: in milliseconds since 1970.
fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| {
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
    })
}

/// A time of the database, which is never before 1970.
pub(crate) fn unsigned(time: i64) -> u64 {
    u64::try_from(time).unwrap_or_default()
}

/// The version of the schema of a database.
fn version(connection: &mut SqliteConnection) -> QueryResult<i64> {
    sql::<BigInt>("pragma user_version").get_result(connection)
}

/// Copies the database at `path`, of version `old`, to `<path>.v<old>` if it has sessions, for the
/// fi that wrote it. Two processes may do it at once: each writes its own file, and renames it only
/// if it still has that version.
fn copy(
    connection: &mut SqliteConnection,
    path: &Path,
    old: i64,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let used: bool = sql::<Bool>("select exists (select 1 from session)").get_result(connection)?;
    if !used {
        return Ok(());
    }
    let mut copy = path.as_os_str().to_owned();
    copy.push(format!(".v{old}"));
    let mut temporary = copy.clone();
    temporary.push(format!(".{}", Uuid::new_v4()));
    let temporary = temporary.to_str().ok_or("the path is not UTF-8")?;
    // SQLite writes into an empty file, and keeps its mode.
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(temporary)?;
    let copied = || -> Result<(), Box<dyn Error + Send + Sync>> {
        sql_query("vacuum into ?")
            .bind::<Text, _>(temporary)
            .execute(connection)?;
        // Another process may have upgraded the database before this copy was made.
        if version(&mut SqliteConnection::establish(temporary)?)? == old {
            fs::rename(temporary, copy)?;
        } else {
            fs::remove_file(temporary)?;
        }
        Ok(())
    }();
    if copied.is_err() {
        // The error of the copy says more than one of this.
        drop(fs::remove_file(temporary));
    }
    copied
}

/// Deletes the copies made before upgrades in `directory`, which would keep the text of what was
/// deleted since.
pub(crate) fn remove_copies(directory: &Path) -> io::Result<()> {
    for file in fs::read_dir(directory)? {
        let file = file?;
        if !file.file_name().as_encoded_bytes().starts_with(b"fi.db.v") {
            continue;
        }
        unless_gone(fs::remove_file(file.path()))?;
    }
    Ok(())
}

/// `removed`, unless another process removed the file first.
fn unless_gone(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// Fails when a session of the database at `database` is locked: the older fi that holds it would
/// go on writing in its own way.
fn refuse_older(database: &Path) -> Result<(), StoreError> {
    let sessions = database.with_file_name(SESSIONS);
    let failed = |path: &Path, source| StoreError::Lock {
        path: path.to_owned(),
        source,
    };
    let directories = match fs::read_dir(&sessions) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        read => read.map_err(|source| failed(&sessions, source))?,
    };
    for directory in directories {
        let directory = directory.map_err(|source| failed(&sessions, source))?;
        let name = directory.file_name();
        let Some(session) = name.to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        let path = directory.path().join(LOCK);
        if locked(&path).map_err(|source| failed(&path, source))? {
            return Err(StoreError::Older {
                session,
                path: database.to_owned(),
            });
        }
    }
    Ok(())
}

/// Brings the database at `path` up to date, an empty one included. Returns the version it has
/// then: another than [`VERSION`] if a newer fi wrote it.
fn upgrade(connection: &mut SqliteConnection, path: &Path) -> Result<i64, UpgradeError> {
    // An upgrade may make a table again that others name, which foreign keys would refuse. The
    // pragma does nothing inside a transaction.
    connection.batch_execute("pragma foreign_keys = off")?;
    // Immediate, so that two processes do not both upgrade it.
    let upgraded = connection.immediate_transaction(|connection| {
        let found = version(connection)?;
        if (1..VERSION).contains(&found) {
            refuse_older(path)?;
        }
        let mut version = found;
        loop {
            match version {
                0 => v1::upgrade(connection)?,
                1 => v2::upgrade(connection)?,
                2 => v3::upgrade(connection)?,
                3 => v4::upgrade(connection, Machine::this().as_ref())?,
                4 => v5::upgrade(connection)?,
                5 => v6::upgrade(connection)?,
                6 => v7::upgrade(connection)?,
                _ => break,
            }
            version += 1;
        }
        if version != found {
            connection.batch_execute(&format!("pragma user_version = {version}"))?;
        }
        Ok::<_, UpgradeError>(version)
    })?;
    connection.batch_execute("pragma foreign_keys = on")?;
    Ok(upgraded)
}

#[cfg(test)]
mod tests;
