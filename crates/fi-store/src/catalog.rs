// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The models of the providers and their prices.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fi_core::{Cost, Model, Price};

use crate::{Store, StoreError};

/// A stored model, with what it costs today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedModel {
    /// The name it is asked by.
    pub id: String,
    /// The name people read.
    pub name: String,
    /// The largest prompt it takes, in tokens.
    pub context_window: Option<u64>,
    /// The day it stops answering, as `YYYY-MM-DD`.
    pub retires: Option<String>,
    /// Millionths of a dollar for a million tokens of prompt and of response, for a short
    /// prompt.
    pub price: Option<(u64, u64)>,
    /// When the provider listed it.
    pub fetched_at: SystemTime,
}

/// The time `millis` milliseconds after 1970.
pub(crate) fn since_1970(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

impl Store {
    /// Writes the prices of `provider` that are new or different. Those it no longer lists
    /// stay.
    ///
    /// # Errors
    ///
    /// When they cannot be stored.
    pub fn set_prices(&self, provider: &str, prices: &[Price]) -> Result<(), StoreError> {
        self.database.set_prices(provider, prices)
    }

    /// Replaces the stored models of `provider` with those it lists now.
    ///
    /// # Errors
    ///
    /// When they cannot be stored.
    pub fn set_models(&self, provider: &str, models: &[Model]) -> Result<(), StoreError> {
        self.database.set_models(provider, models)
    }

    /// What the requests of `session` cost, at the prices of the time of each.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub fn cost(&self, session: i64) -> Result<Cost, StoreError> {
        self.database.cost(session)
    }

    /// The stored models of `provider`, the latest first.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub fn models(&self, provider: &str) -> Result<Vec<ListedModel>, StoreError> {
        self.database.models(provider)
    }
}
