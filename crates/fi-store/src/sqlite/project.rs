// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which project a session is of, its tags, and the commits that its entries name.

use std::path::Path;

use diesel::{
    Connection as _, ExpressionMethods as _, OptionalExtension as _, QueryDsl as _, QueryResult,
    QueryableByName, RunQueryDsl as _, SqliteConnection,
    connection::SimpleConnection as _,
    dsl::{exists, select, sql},
    sql_query,
    sql_types::{BigInt, Bool, Text},
};

use super::{
    Database, Journal,
    schema::{project, project_location, project_tag},
};
use crate::{Commit, Project, StoreError, TagKind};

/// Each project with what is counted of its sessions. It was used when it was made, when a
/// session was started in one of its places, or when one of its sessions was last active.
const PROJECTS: &str = "
select p.id, p.name,
  (select count(*) from session s where s.project = p.id) as sessions,
  strftime('%Y-%m-%d %H:%M', max(p.created_at,
    coalesce((select max(s.last_active_at) from session s where s.project = p.id), 0),
    coalesce((select max(l.last_seen) from project_location l where l.project = p.id), 0)
  ) / 1000, 'unixepoch', 'localtime') as last_used
from project p order by p.id
";

/// A project as [`PROJECTS`] gives it.
#[derive(QueryableByName)]
struct Listed {
    #[diesel(sql_type = BigInt)]
    id: i64,
    #[diesel(sql_type = Text)]
    name: String,
    #[diesel(sql_type = BigInt)]
    sessions: i64,
    #[diesel(sql_type = Text)]
    last_used: String,
}

/// A place or a tag: the number of its project, its kind and its value.
type Of = (i64, String, String);

/// The project of a session whose working directory, or main repository directory, is `path`,
/// with the `origin` remote `remote`. It is the project of the remote, else that of the path,
/// else a new one. Both places become places of it, and of no other.
pub(super) fn project_of(
    connection: &mut SqliteConnection,
    path: &str,
    remote: Option<&str>,
    now: i64,
) -> QueryResult<i64> {
    let places = [
        remote.map(|remote| ("remote", remote)),
        Some(("path", path)),
    ];
    let mut known: Option<i64> = None;
    for place in places.into_iter().flatten() {
        if known.is_none() {
            known = project_location::table
                .find(place)
                .select(project_location::project)
                .first(connection)
                .optional()?;
        }
    }
    let project: i64 = match known {
        Some(project) => project,
        None => diesel::insert_into(project::table)
            .values((
                project::name.eq(name(path, remote)),
                project::created_at.eq(now),
            ))
            .returning(project::id)
            .get_result(connection)?,
    };
    for (kind, value) in places.into_iter().flatten() {
        diesel::insert_into(project_location::table)
            .values((
                project_location::kind.eq(kind),
                project_location::value.eq(value),
                project_location::project.eq(project),
                project_location::first_seen.eq(now),
                project_location::last_seen.eq(now),
            ))
            .on_conflict((project_location::kind, project_location::value))
            .do_update()
            .set((
                project_location::project.eq(project),
                // An import may bring a time before those that are stored.
                project_location::first_seen
                    .eq(sql::<BigInt>("min(first_seen, excluded.first_seen)")),
                project_location::last_seen.eq(sql::<BigInt>("max(last_seen, excluded.last_seen)")),
            ))
            .execute(connection)?;
    }
    Ok(project)
}

/// What a new project is called: the last two parts of its remote, else the name of its
/// directory.
fn name(path: &str, remote: Option<&str>) -> String {
    let Some(remote) = remote else {
        let directory = Path::new(path).file_name().and_then(|name| name.to_str());
        return directory.unwrap_or(path).to_owned();
    };
    let mut parts: Vec<&str> = remote.rsplitn(3, '/').take(2).collect();
    parts.reverse();
    parts.join("/")
}

/// The number of `commit` in the project of `session`, stored when the project has not seen it.
pub(super) fn commit_of(
    connection: &mut SqliteConnection,
    session: i64,
    commit: &Commit,
) -> QueryResult<i64> {
    let known: Option<i64> = sql::<BigInt>(
        "select c.id from git_commit c join session s on s.project = c.project where s.id = ",
    )
    .bind::<BigInt, _>(session)
    .sql(" and c.hash = ")
    .bind::<Text, _>(&commit.hash)
    .get_result(connection)
    .optional()?;
    if let Some(id) = known {
        return Ok(id);
    }
    sql::<BigInt>("insert into git_commit (project, hash, subject) select project, ")
        .bind::<Text, _>(&commit.hash)
        .sql(", ")
        .bind::<Text, _>(&commit.subject)
        .sql(" from session where id = ")
        .bind::<BigInt, _>(session)
        .sql(" returning id")
        .get_result(connection)
}

impl Journal {
    pub(crate) fn has_language(&self) -> Result<bool, StoreError> {
        sql::<Bool>(
            "select exists (select 1 from project_tag t join session s on s.project = t.project
             where t.kind = 'language' and s.id = ",
        )
        .bind::<BigInt, _>(self.session)
        .sql(")")
        .get_result(&mut *self.connection.get())
        .map_err(|source| StoreError::Project(source.into()))
    }

    pub(crate) fn add_languages(&self, languages: &[&str]) -> Result<(), StoreError> {
        self.connection
            .get()
            .immediate_transaction(|connection| {
                for language in languages {
                    sql_query(
                        "insert or ignore into project_tag (project, kind, value)
                         select project, 'language', ? from session where id = ?",
                    )
                    .bind::<Text, _>(language)
                    .bind::<BigInt, _>(self.session)
                    .execute(connection)?;
                }
                Ok(())
            })
            .map_err(|source: diesel::result::Error| StoreError::Project(source.into()))
    }
}

impl Database {
    pub(crate) fn projects(&self) -> Result<Vec<Project>, StoreError> {
        let failed = |source: diesel::result::Error| StoreError::Project(source.into());
        // One transaction, so that the three agree.
        let (listed, places, tags): (Vec<Listed>, Vec<Of>, Vec<Of>) = self
            .0
            .get()
            .transaction(|connection| {
                let listed = sql_query(PROJECTS).load(connection)?;
                let places = project_location::table
                    .order((project_location::kind, project_location::value))
                    .select((
                        project_location::project,
                        project_location::kind,
                        project_location::value,
                    ))
                    .load(connection)?;
                let tags = project_tag::table
                    .order((project_tag::kind, project_tag::value))
                    .select((project_tag::project, project_tag::kind, project_tag::value))
                    .load(connection)?;
                Ok((listed, places, tags))
            })
            .map_err(failed)?;
        listed
            .into_iter()
            .map(|listed| {
                let id = listed.id;
                let places_of = |wanted: &str| -> Vec<String> {
                    places
                        .iter()
                        .filter(|&&(project, ref kind, _)| project == id && kind == wanted)
                        .map(|place| place.2.clone())
                        .collect()
                };
                let tags = tags
                    .iter()
                    .filter(|&&(project, _, _)| project == id)
                    .map(|tag| Ok((tag.1.parse()?, tag.2.clone())))
                    .collect::<Result<_, _>>()
                    .map_err(|source: crate::UnknownTagKind| StoreError::Project(source.into()))?;
                Ok(Project {
                    id,
                    name: listed.name,
                    paths: places_of("path"),
                    remotes: places_of("remote"),
                    tags,
                    sessions: listed.sessions,
                    last_used: listed.last_used,
                })
            })
            .collect()
    }

    pub(crate) fn merge_projects(&self, from: i64, into: i64) -> Result<(), StoreError> {
        // A commit that both have stays the one of `into`: its entries move to that one, and the
        // other goes with its project.
        let merge = format!(
            "update session set project = {into} where project = {from};
             update project_location set project = {into} where project = {from};
             insert or ignore into project_tag (project, kind, value)
               select {into}, kind, value from project_tag where project = {from};
             update entry set git_commit = kept.id from git_commit gone
               join git_commit kept on kept.hash = gone.hash and kept.project = {into}
               where gone.project = {from} and entry.git_commit = gone.id;
             update or ignore git_commit set project = {into} where project = {from};
             delete from project where id = {from};"
        );
        self.change_projects(&[from, into], |connection| connection.batch_execute(&merge))
    }

    pub(crate) fn tag(&self, id: i64, kind: TagKind, value: &str) -> Result<(), StoreError> {
        self.change_projects(&[id], |connection| {
            diesel::insert_or_ignore_into(project_tag::table)
                .values((
                    project_tag::project.eq(id),
                    project_tag::kind.eq(kind.to_string()),
                    project_tag::value.eq(value),
                ))
                .execute(connection)
                .map(drop)
        })
    }

    pub(crate) fn untag(&self, id: i64, kind: TagKind, value: &str) -> Result<(), StoreError> {
        self.change_projects(&[id], |connection| {
            diesel::delete(project_tag::table.find((id, kind.to_string(), value)))
                .execute(connection)
                .map(drop)
        })
    }

    /// Runs `change` in one transaction, once each of `projects` is known to exist.
    fn change_projects(
        &self,
        projects: &[i64],
        change: impl FnOnce(&mut SqliteConnection) -> QueryResult<()>,
    ) -> Result<(), StoreError> {
        let unknown: Option<i64> = self
            .0
            .get()
            .immediate_transaction(|connection| {
                for &id in projects {
                    let known: bool =
                        select(exists(project::table.find(id))).get_result(connection)?;
                    if !known {
                        return Ok(Some(id));
                    }
                }
                change(connection)?;
                Ok(None)
            })
            .map_err(|source: diesel::result::Error| StoreError::Project(source.into()))?;
        unknown.map_or(Ok(()), |id| Err(StoreError::NoProject(id)))
    }
}
