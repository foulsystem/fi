// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Version 6: which requests ran in fast mode, and what that costs.

use diesel::{QueryResult, SqliteConnection, connection::SimpleConnection as _};

/// The view is the one of version 3, times `fast_times` for a request in fast mode. That has no
/// cost while its model has no such price.
const FAST: &str = "
alter table request add column fast integer not null default 0;
alter table model_price add column fast_times integer;

drop view request_cost;
create view request_cost as
select r.id as request, r.session as session, coalesce(r.reported_cost, (
  select ((coalesce(r.input, 0) * p.input + coalesce(r.output, 0) * p.output
    + coalesce(r.cache_read, 0) * p.cache_read
    + coalesce(r.cache_write_5m, 0) * p.cache_write_5m
    + coalesce(r.cache_write_1h, 0) * p.cache_write_1h) * iif(r.fast, p.fast_times, 1)
    + 500000) / 1000000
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

/// Changes a database of version 5.
pub(super) fn upgrade(connection: &mut SqliteConnection) -> QueryResult<()> {
    connection.batch_execute(FAST)
}
