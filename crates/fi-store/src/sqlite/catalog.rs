// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The rows of the models and of their prices.

use std::time::Duration;

use diesel::{
    ExpressionMethods as _, OptionalExtension as _, QueryDsl as _, QueryResult, QueryableByName,
    RunQueryDsl as _, sql_query,
    sql_types::{BigInt, Bool, Nullable, Text},
};
use fi_core::{Cost, Model, Money, Price, Quota};
use serde_json::value::RawValue;

use super::{
    Database,
    children::BELOW,
    millis,
    records::lasted,
    schema::{model, request},
    time, unsigned,
};
use crate::{ListedModel, StoreError, catalog::since_1970};

/// Stores a price, unless it is the stored one.
const PRICE: &str = "
insert into model_price (provider, model, valid_from, above_prompt_tokens,
  input, output, cache_read, cache_write_5m, cache_write_1h, fast_times)
values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
on conflict (provider, model, valid_from, above_prompt_tokens) do update
set input = ?5, output = ?6, cache_read = ?7, cache_write_5m = ?8, cache_write_1h = ?9,
  fast_times = ?10
where (input, output, cache_read, cache_write_5m, cache_write_1h, fast_times)
  is not (?5, ?6, ?7, ?8, ?9, ?10)
";

/// The models of the provider `?1`, each with its price for a short prompt at the time `?2`.
const MODELS: &str = "
select m.id, m.name, m.context_window, m.details, date(m.retires_at / 1000, 'unixepoch') as retires,
  m.fetched_at, p.input, p.output
from model m left join model_price p on p.provider = m.provider and p.model = m.id
  and p.above_prompt_tokens = 0 and p.valid_from = (
    select max(q.valid_from) from model_price q where q.provider = m.provider
      and q.model = m.id and q.above_prompt_tokens = 0 and q.valid_from <= ?2)
where m.provider = ?1 order by m.released_at desc, m.id
";

/// What writing `?3` tokens to the cache of the model `?2` of the provider `?1` costs at the time
/// `?4`: for five minutes when `?5`, else for one hour, and in fast mode when `?6`. The price is
/// that of a prompt of `?3` tokens, chosen as `request_cost` chooses it.
const CACHE_WRITE: &str = "
select (?3 * iif(?5, cache_write_5m, cache_write_1h) * iif(?6, fast_times, 1) + 500000) / 1000000
  as cost
from model_price where provider = ?1 and model = ?2 and valid_from <= ?4
  and (above_prompt_tokens = 0 or above_prompt_tokens < ?3)
order by valid_from desc, above_prompt_tokens desc limit 1
";

/// What the cache of the model `?3` of the provider `?2` holds of the session `?1`, in fast mode
/// when `?5`: what its last request since the time `?4` read and wrote, unless a compaction came
/// after it.
const CACHED: &str = "
select cache_read + cache_write_5m + cache_write_1h as tokens from request
where session = ?1 and provider = ?2 and model = ?3 and fast = ?5
  and cache_read is not null
  and started_at > max(?4, coalesce(
    (select max(created_at) from entry where session = ?1 and kind = 'compaction'), 0))
order by id desc limit 1
";

/// The row of [`CACHE_WRITE`].
#[derive(QueryableByName)]
struct Written {
    #[diesel(sql_type = Nullable<BigInt>)]
    cost: Option<i64>,
}

/// The row of [`CACHED`].
#[derive(QueryableByName)]
struct Cached {
    #[diesel(sql_type = BigInt)]
    tokens: i64,
}

/// What the requests of the session `?1` cost. Those without tokens are not in the view.
/// Follows [`BELOW`]: what the children cost is part of the session's.
const COST: &str = "
select coalesce(sum(cost), 0) as spent, count(cost) as priced, count(*) - count(cost) as unpriced
from request_cost where session in (select id from below)
";

/// The row of [`COST`].
#[derive(QueryableByName)]
struct Counted {
    #[diesel(sql_type = BigInt)]
    spent: i64,
    #[diesel(sql_type = BigInt)]
    priced: i64,
    #[diesel(sql_type = BigInt)]
    unpriced: i64,
}

/// A model as [`MODELS`] gives it.
#[derive(QueryableByName)]
struct Row {
    #[diesel(sql_type = Text)]
    id: String,
    #[diesel(sql_type = Text)]
    name: String,
    #[diesel(sql_type = Nullable<BigInt>)]
    context_window: Option<i64>,
    #[diesel(sql_type = Text)]
    details: String,
    #[diesel(sql_type = Nullable<Text>)]
    retires: Option<String>,
    #[diesel(sql_type = BigInt)]
    fetched_at: i64,
    #[diesel(sql_type = Nullable<BigInt>)]
    input: Option<i64>,
    #[diesel(sql_type = Nullable<BigInt>)]
    output: Option<i64>,
}

impl Database {
    pub(crate) fn set_prices(&self, provider: &str, prices: &[Price]) -> Result<(), StoreError> {
        let kept = |amount: u64| i64::try_from(amount).unwrap_or(i64::MAX);
        self.0
            .get()
            .immediate_transaction(|connection| {
                for price in prices {
                    sql_query(PRICE)
                        .bind::<Text, _>(provider)
                        .bind::<Text, _>(price.model)
                        .bind::<BigInt, _>(kept(price.valid_from))
                        .bind::<BigInt, _>(kept(price.above_prompt_tokens))
                        .bind::<BigInt, _>(kept(price.input))
                        .bind::<BigInt, _>(kept(price.output))
                        .bind::<BigInt, _>(kept(price.cache_read))
                        .bind::<BigInt, _>(kept(price.cache_write_5m))
                        .bind::<BigInt, _>(kept(price.cache_write_1h))
                        .bind::<Nullable<BigInt>, _>(price.fast_times.map(kept))
                        .execute(connection)?;
                }
                QueryResult::Ok(())
            })
            .map_err(|source| StoreError::Models(source.into()))
    }

    pub(crate) fn set_models(&self, provider: &str, models: &[Model]) -> Result<(), StoreError> {
        let fetched_at = time();
        let kept = |tokens: u64| i64::try_from(tokens).unwrap_or(i64::MAX);
        self.0
            .get()
            .immediate_transaction(|connection| {
                diesel::delete(model::table.filter(model::provider.eq(provider)))
                    .execute(connection)?;
                for listed in models {
                    diesel::insert_into(model::table)
                        .values((
                            model::provider.eq(provider),
                            model::id.eq(&listed.id),
                            model::name.eq(&listed.name),
                            model::context_window.eq(listed.context_window.map(kept)),
                            model::max_output.eq(listed.max_output.map(kept)),
                            model::released_at.eq(listed.released_at.map(millis)),
                            model::retires_at.eq(listed.retires_at.map(millis)),
                            model::details.eq(listed.details.get()),
                            model::fetched_at.eq(fetched_at),
                        ))
                        .execute(connection)?;
                }
                QueryResult::Ok(())
            })
            .map_err(|source| StoreError::Models(source.into()))
    }

    pub(crate) fn cost(&self, session: i64) -> Result<Cost, StoreError> {
        let row: Counted = sql_query(format!("{BELOW}{COST}"))
            .bind::<BigInt, _>(session)
            .get_result(&mut *self.0.get())
            .map_err(|source| StoreError::Cost(session, source.into()))?;
        Ok(Cost {
            spent: Money(unsigned(row.spent)),
            priced: unsigned(row.priced),
            unpriced: unsigned(row.unpriced),
        })
    }

    pub(crate) fn quota(&self, session: i64) -> Result<Option<Quota>, StoreError> {
        let since = time().saturating_sub(lasted(Duration::from_hours(5)));
        let row: Option<(Option<i64>, Option<i64>)> = request::table
            .filter(request::session.eq(session))
            .filter(request::quota_5h.is_not_null())
            .filter(request::started_at.gt(since))
            .order(request::id.desc())
            .select((request::quota_5h, request::quota_7d))
            .first(&mut *self.0.get())
            .optional()
            .map_err(|source| StoreError::Quota(session, source.into()))?;
        Ok(row.and_then(|(five_hours, seven_days)| {
            Some(Quota {
                five_hours: unsigned(five_hours?),
                seven_days: unsigned(seven_days?),
            })
        }))
    }

    pub(crate) fn cache_write(
        &self,
        provider: &str,
        model: &str,
        fast: bool,
        tokens: u64,
        lifetime: Duration,
    ) -> Result<Option<Money>, StoreError> {
        let row: Option<Written> = sql_query(CACHE_WRITE)
            .bind::<Text, _>(provider)
            .bind::<Text, _>(model)
            .bind::<BigInt, _>(i64::try_from(tokens).unwrap_or(i64::MAX))
            .bind::<BigInt, _>(time())
            .bind::<Bool, _>(lifetime <= Duration::from_mins(5))
            .bind::<Bool, _>(fast)
            .get_result(&mut *self.0.get())
            .optional()
            .map_err(|source| StoreError::Models(source.into()))?;
        Ok(row
            .and_then(|row| row.cost)
            .map(|cost| Money(unsigned(cost))))
    }

    pub(crate) fn cached(
        &self,
        session: i64,
        provider: &str,
        model: &str,
        fast: bool,
        lifetime: Duration,
    ) -> Result<u64, StoreError> {
        let lifetime = i64::try_from(lifetime.as_millis()).unwrap_or(i64::MAX);
        let row: Option<Cached> = sql_query(CACHED)
            .bind::<BigInt, _>(session)
            .bind::<Text, _>(provider)
            .bind::<Text, _>(model)
            .bind::<BigInt, _>(time().saturating_sub(lifetime))
            .bind::<Bool, _>(fast)
            .get_result(&mut *self.0.get())
            .optional()
            .map_err(|source| StoreError::Models(source.into()))?;
        Ok(row.map_or(0, |row| unsigned(row.tokens)))
    }

    pub(crate) fn models(&self, provider: &str) -> Result<Vec<ListedModel>, StoreError> {
        let rows: Vec<Row> = sql_query(MODELS)
            .bind::<Text, _>(provider)
            .bind::<BigInt, _>(time())
            .load(&mut *self.0.get())
            .map_err(|source| StoreError::Models(source.into()))?;
        rows.into_iter()
            .map(|row| {
                Ok(ListedModel {
                    id: row.id,
                    name: row.name,
                    context_window: row.context_window.map(unsigned),
                    retires: row.retires,
                    price: row.input.map(unsigned).zip(row.output.map(unsigned)),
                    fetched_at: since_1970(unsigned(row.fetched_at)),
                    details: RawValue::from_string(row.details)
                        .map_err(|source| StoreError::Models(source.into()))?,
                })
            })
            .collect()
    }
}
