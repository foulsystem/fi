// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The rows of the models and of their prices.

use diesel::{
    ExpressionMethods as _, QueryDsl as _, QueryResult, QueryableByName, RunQueryDsl as _,
    sql_query,
    sql_types::{BigInt, Nullable, Text},
};
use fi_core::{Cost, Model, Money, Price};

use super::{Database, millis, schema::model, time, unsigned};
use crate::{ListedModel, StoreError, catalog::since_1970};

/// Stores a price, unless it is the stored one.
const PRICE: &str = "
insert into model_price (provider, model, valid_from, above_prompt_tokens,
  input, output, cache_read, cache_write_5m, cache_write_1h)
values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
on conflict (provider, model, valid_from, above_prompt_tokens) do update
set input = ?5, output = ?6, cache_read = ?7, cache_write_5m = ?8, cache_write_1h = ?9
where (input, output, cache_read, cache_write_5m, cache_write_1h) <> (?5, ?6, ?7, ?8, ?9)
";

/// The models of the provider `?1`, each with its price for a short prompt at the time `?2`.
const MODELS: &str = "
select m.id, m.name, m.context_window, date(m.retires_at / 1000, 'unixepoch') as retires,
  m.fetched_at, p.input, p.output
from model m left join model_price p on p.provider = m.provider and p.model = m.id
  and p.above_prompt_tokens = 0 and p.valid_from = (
    select max(q.valid_from) from model_price q where q.provider = m.provider
      and q.model = m.id and q.above_prompt_tokens = 0 and q.valid_from <= ?2)
where m.provider = ?1 order by m.released_at desc, m.id
";

/// What the requests of the session `?1` cost. Those without tokens are not in the view.
const COST: &str = "
select coalesce(sum(cost), 0) as spent, count(cost) as priced, count(*) - count(cost) as unpriced
from request_cost where session = ?1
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
        let row: Counted = sql_query(COST)
            .bind::<BigInt, _>(session)
            .get_result(&mut *self.0.get())
            .map_err(|source| StoreError::Cost(session, source.into()))?;
        Ok(Cost {
            spent: Money(unsigned(row.spent)),
            priced: unsigned(row.priced),
            unpriced: unsigned(row.unpriced),
        })
    }

    pub(crate) fn models(&self, provider: &str) -> Result<Vec<ListedModel>, StoreError> {
        let rows: Vec<Row> = sql_query(MODELS)
            .bind::<Text, _>(provider)
            .bind::<BigInt, _>(time())
            .load(&mut *self.0.get())
            .map_err(|source| StoreError::Models(source.into()))?;
        Ok(rows
            .into_iter()
            .map(|row| ListedModel {
                id: row.id,
                name: row.name,
                context_window: row.context_window.map(unsigned),
                retires: row.retires,
                price: row.input.map(unsigned).zip(row.output.map(unsigned)),
                fetched_at: since_1970(unsigned(row.fetched_at)),
            })
            .collect())
    }
}
