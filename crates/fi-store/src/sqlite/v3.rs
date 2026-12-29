// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Projects, commits, requests, tool calls, prices and the search. Times are in milliseconds.

use diesel::{
    QueryResult, QueryableByName, RunQueryDsl as _, SqliteConnection,
    connection::SimpleConnection as _,
    dsl::sql,
    sql_query,
    sql_types::{BigInt, Text},
};

use crate::{decode, derived};

/// Every table but `search`, which the data needs none of, and every change of the old ones.
/// `session` is made again, since `add column` cannot give it what it needs. A session of
/// version 2 is in the project of its directory.
const TABLES: &str = "
create table project (
  id         integer primary key,
  name       text    not null,
  created_at integer not null
) strict;

create table project_location (
  kind       text    not null check (kind in ('path', 'remote')),
  value      text    not null,
  project    integer not null references project(id) on delete cascade,
  first_seen integer not null,
  last_seen  integer not null,
  primary key (kind, value)
) strict, without rowid;

create table project_tag (
  project integer not null references project(id) on delete cascade,
  kind    text    not null check (kind in ('language', 'domain', 'technology')),
  value   text    not null,
  primary key (project, kind, value)
) strict, without rowid;

create table git_commit (
  id      integer primary key,
  project integer not null references project(id) on delete cascade,
  hash    text    not null,
  subject text    not null,
  unique (project, hash)
) strict;

update session set created_at = created_at * 1000;
update entry set created_at = created_at * 1000;

alter table entry add column message_tokens integer;
alter table entry add column estimated_message_tokens integer;
alter table entry add column estimator integer;
alter table entry add column git_commit integer references git_commit(id) on delete set null;
alter table entry add column git_branch text;
alter table entry add column git_dirty integer;

create index entry_session on entry(session);
create index entry_parent on entry(parent);
create index entry_git_commit on entry(git_commit);

create temp table place as
select s.cwd as cwd,
  row_number() over (order by min(s.id)) as project,
  min(s.created_at) as first_seen,
  max(coalesce((select max(e.created_at) from entry e where e.session = s.id), s.created_at)) as last_seen
from session s group by s.cwd;

insert into project (id, name, created_at)
select project,
  coalesce(nullif(substr(cwd, length(rtrim(cwd, replace(cwd, '/', ''))) + 1), ''), cwd),
  first_seen
from temp.place;

insert into project_location (kind, value, project, first_seen, last_seen)
select 'path', cwd, project, first_seen, last_seen from temp.place;

create table new_session (
  id             integer primary key,
  uuid           text    not null unique,
  project        integer not null references project(id),
  parent         integer references session(id) on delete set null,
  origin         text    not null default 'fi',
  imported_id    text,
  fi_version     text,
  cwd            text    not null,
  title          text,
  created_at     integer not null,
  last_active_at integer not null,
  system         text    not null,
  tools          text    not null,
  head           integer references entry(id),
  unique (origin, imported_id)
) strict;

insert into new_session (id, uuid, project, cwd, created_at, last_active_at, system, tools, head)
select s.id, s.uuid, p.project, s.cwd, s.created_at,
  coalesce((select max(e.created_at) from entry e where e.session = s.id), s.created_at),
  s.system, s.tools, s.head
from session s join temp.place p on p.cwd = s.cwd;

drop table temp.place;
drop table session;
alter table new_session rename to session;

create table request (
  id                integer primary key,
  session           integer not null references session(id),
  entry             integer references entry(id),
  purpose           text    not null,
  provider          text    not null,
  subscription      integer not null,
  model             text    not null,
  answered_by       text,
  effort            text,
  started_at        integer not null,
  first_token_ms    integer,
  duration_ms       integer,
  stop              text,
  error             text,
  request_id        text,
  input             integer,
  output            integer,
  thinking          integer,
  cache_read        integer,
  cache_write_5m    integer,
  cache_write_1h    integer,
  cache_miss        text,
  cache_miss_tokens integer,
  reported_cost     integer
) strict;

create table tool_call (
  id            integer primary key,
  session       integer not null references session(id),
  entry         integer not null references entry(id),
  call          text    not null,
  tool          text    not null,
  started_at    integer not null,
  duration_ms   integer,
  failed        integer not null,
  output_bytes  integer not null,
  lines_added   integer,
  lines_removed integer
) strict;

create table model (
  provider       text    not null,
  id             text    not null,
  name           text    not null,
  context_window integer,
  max_output     integer,
  released_at    integer,
  retires_at     integer,
  details        text    not null,
  fetched_at     integer not null,
  primary key (provider, id)
) strict, without rowid;

create table model_price (
  provider            text    not null,
  model               text    not null,
  valid_from          integer not null,
  above_prompt_tokens integer not null,
  input               integer not null,
  output              integer not null,
  cache_read          integer not null,
  cache_write_5m      integer not null,
  cache_write_1h      integer not null,
  primary key (provider, model, valid_from, above_prompt_tokens)
) strict, without rowid;

create virtual table search using fts5(
  text, content = '', contentless_delete = 1, tokenize = 'unicode61 remove_diacritics 2'
);

create index session_project on session(project);
create index session_cwd on session(cwd, last_active_at);
create index session_head on session(head);
create index session_parent on session(parent);
create index request_session on request(session);
create index request_entry on request(entry);
create index tool_call_session on tool_call(session);
create index tool_call_entry on tool_call(entry);

create view request_cost as
select r.id as request, r.session as session, coalesce(r.reported_cost, (
  select (coalesce(r.input, 0) * p.input + coalesce(r.output, 0) * p.output
    + coalesce(r.cache_read, 0) * p.cache_read
    + coalesce(r.cache_write_5m, 0) * p.cache_write_5m
    + coalesce(r.cache_write_1h, 0) * p.cache_write_1h + 500000) / 1000000
  from model_price p
  where p.provider = r.provider and p.model = coalesce(r.answered_by, r.model)
    and p.valid_from <= r.started_at
    and (p.above_prompt_tokens = 0 or p.above_prompt_tokens < coalesce(r.input, 0)
      + coalesce(r.cache_read, 0) + coalesce(r.cache_write_5m, 0) + coalesce(r.cache_write_1h, 0))
  order by p.valid_from desc, p.above_prompt_tokens desc limit 1
)) as cost
from request r
where r.input is not null or r.reported_cost is not null;
";

/// One request for each stored response. The tokens are those of `native.usage`, as every
/// response so far is Anthropic's, else those of the neutral `usage`, its cache writes as one
/// hour. A request started when the entry before its response was stored. A stop reason becomes
/// the word of the schema that `fi-anthropic` gives it, or null when it knows none.
const REQUESTS: &str = "
insert into request (session, entry, purpose, provider, subscription, model, answered_by,
  started_at, stop, input, output, thinking, cache_read, cache_write_5m, cache_write_1h)
select e.session, e.id, 'turn',
  iif(e.body ->> '$.origin.provider' = 'anthropic-login', 'anthropic', e.body ->> '$.origin.provider'),
  e.body ->> '$.origin.provider' = 'anthropic-login',
  e.body ->> '$.origin.model',
  e.body ->> '$.native.model',
  coalesce(p.created_at, e.created_at),
  case e.body ->> '$.native.stop_reason'
    when 'end_turn' then 'done'
    when 'stop_sequence' then 'done'
    when 'tool_use' then 'tools'
    when 'pause_turn' then 'pause'
    when 'max_tokens' then 'length'
    when 'model_context_window_exceeded' then 'length'
    when 'server_timeout' then 'length'
    when 'refusal' then 'refusal'
  end,
  coalesce(e.body ->> '$.native.usage.input_tokens', e.body ->> '$.usage.input'),
  coalesce(e.body ->> '$.native.usage.output_tokens', e.body ->> '$.usage.output'),
  e.body ->> '$.native.usage.output_tokens_details.thinking_tokens',
  coalesce(e.body ->> '$.native.usage.cache_read_input_tokens', e.body ->> '$.usage.cache_read'),
  iif(e.body ->> '$.native.usage.cache_creation' is null, 0,
    e.body ->> '$.native.usage.cache_creation.ephemeral_5m_input_tokens'),
  iif(e.body ->> '$.native.usage.cache_creation' is null, e.body ->> '$.usage.cache_write',
    e.body ->> '$.native.usage.cache_creation.ephemeral_1h_input_tokens')
from entry e left join entry p on p.id = e.parent
where e.kind = 'assistant'
order by e.id
";

/// An entry of version 2.
#[derive(QueryableByName)]
struct Old {
    #[diesel(sql_type = BigInt)]
    session: i64,
    #[diesel(sql_type = Text)]
    kind: String,
    #[diesel(sql_type = Text)]
    body: String,
}

/// Changes a database of version 2. Foreign keys must be off: `session` is dropped.
pub(super) fn upgrade(connection: &mut SqliteConnection) -> QueryResult<()> {
    connection.batch_execute(TABLES)?;
    connection.batch_execute(REQUESTS)?;
    let entries: Vec<i64> = sql::<BigInt>("select id from entry order by id").load(connection)?;
    // One at a time: together they may be large.
    for id in entries {
        let old: Old = sql_query("select session, kind, body from entry where id = ?")
            .bind::<BigInt, _>(id)
            .get_result(connection)?;
        let entry = decode((old.kind, old.body))
            .map_err(|error| diesel::result::Error::DeserializationError(Box::new(error)))?;
        derived::store(connection, old.session, id, &entry)?;
    }
    Ok(())
}
