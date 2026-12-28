//! Sessions and their entries.

use rusqlite::Connection;

pub(super) fn upgrade(connection: &Connection) -> Result<(), rusqlite::Error> {
    connection.execute_batch(
        "
create table session (
  id         integer primary key,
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
",
    )
}
