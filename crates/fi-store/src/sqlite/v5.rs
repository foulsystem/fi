// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Version 5: how much of a subscription was used after a request.

use diesel::{QueryResult, SqliteConnection, connection::SimpleConnection as _};

const COLUMNS: &str = "
alter table request add column quota_5h integer;
alter table request add column quota_7d integer;
";

/// Changes a database of version 4.
pub(super) fn upgrade(connection: &mut SqliteConnection) -> QueryResult<()> {
    connection.batch_execute(COLUMNS)
}
