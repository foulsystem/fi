// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Version 4: the machine of a session, and the fi that sent a request.

use diesel::{
    QueryResult, RunQueryDsl as _, SqliteConnection,
    connection::SimpleConnection as _,
    sql_query,
    sql_types::{BigInt, Nullable},
};

use super::{machine_of, time};
use crate::machine::Machine;

const TABLES: &str = "
create table machine (
  id         integer primary key,
  uid        text    not null unique,
  name       text    not null,
  os         text    not null,
  arch       text    not null,
  first_seen integer not null,
  last_seen  integer not null
) strict;
alter table session add column machine integer references machine(id);
alter table request add column fi_version text;
alter table request add column fi_commit text;
create index session_machine on session(machine);
";

/// Changes a database of version 3. Its sessions are of `machine`, the one it is on.
pub(super) fn upgrade(
    connection: &mut SqliteConnection,
    machine: Option<&Machine>,
) -> QueryResult<()> {
    connection.batch_execute(TABLES)?;
    let machine = machine_of(connection, machine, time())?;
    sql_query("update session set machine = ?")
        .bind::<Nullable<BigInt>, _>(machine)
        .execute(connection)
        .map(|_| ())
}
