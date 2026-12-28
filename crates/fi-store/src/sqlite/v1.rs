// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sessions and their entries.

use diesel::{QueryResult, connection::SimpleConnection as _, sqlite::SqliteConnection};

pub(super) fn upgrade(connection: &mut SqliteConnection) -> QueryResult<()> {
    connection.batch_execute(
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
