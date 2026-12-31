// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Version 7: the call that started a session.

use diesel::{QueryResult, SqliteConnection, connection::SimpleConnection as _};

const CALLED_BY: &str = "
alter table session add column called_by integer references entry(id) on delete set null;
create index session_called_by on session(called_by);
";

/// Changes a database of version 6.
pub(super) fn upgrade(connection: &mut SqliteConnection) -> QueryResult<()> {
    connection.batch_execute(CALLED_BY)
}
