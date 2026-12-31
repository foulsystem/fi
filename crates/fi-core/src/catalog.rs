// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The models a provider offers, and what it charges for them.

use std::{error::Error, fmt, future::Future, time::SystemTime};

use serde_json::value::RawValue;

/// A provider's list of models and prices.
pub trait Catalog {
    /// Why the models could not be listed.
    type Error: Error + Send + Sync + 'static;

    /// The name that requests, models and prices are stored under, the same with every
    /// credential.
    const NAME: &'static str;

    /// What it charges, which its API does not say.
    const PRICES: &'static [Price];

    /// The models its API offers now.
    fn models(&self) -> impl Future<Output = Result<Vec<Model>, Self::Error>> + Send;

    /// Whether fi can use the model that `details` says, as [`Model::details`] has it.
    fn usable(details: &RawValue) -> bool;
}

/// A model, as its provider lists it.
#[derive(Debug)]
pub struct Model {
    /// The name it is asked by.
    pub id: String,
    /// The name people read.
    pub name: String,
    /// The largest prompt it takes, in tokens.
    pub context_window: Option<u64>,
    /// The largest response it gives, in tokens.
    pub max_output: Option<u64>,
    /// When it came out.
    pub released_at: Option<SystemTime>,
    /// When it stops answering.
    pub retires_at: Option<SystemTime>,
    /// All the provider says of it, as it says it.
    pub details: Box<RawValue>,
}

/// What a model costs from a time on. Each price is in millionths of a dollar for a million
/// tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Price {
    /// The id of the model.
    pub model: &'static str,
    /// From when, in milliseconds since 1970: 0 for a price that never changed.
    pub valid_from: u64,
    /// 0, or the size of the prompt above which this applies.
    pub above_prompt_tokens: u64,
    /// Of the prompt.
    pub input: u64,
    /// Of the response.
    pub output: u64,
    /// Of the prompt read from the cache.
    pub cache_read: u64,
    /// Of the prompt written to the cache for 5 minutes.
    pub cache_write_5m: u64,
    /// Of the prompt written to the cache for 1 hour.
    pub cache_write_1h: u64,
    /// How many times all these a request in fast mode costs. None for a model without it.
    pub fast_times: Option<u64>,
}

/// An amount in millionths of a dollar, shown to the nearest cent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Money(pub u64);

impl fmt::Display for Money {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cents = self.0.saturating_add(5000) / 10_000;
        write!(out, "${}.{:02}", cents / 100, cents % 100)
    }
}

/// What some requests cost, as far as their prices are known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cost {
    /// Of the requests that have a price.
    pub spent: Money,
    /// How many requests have a price.
    pub priced: u64,
    /// How many have none.
    pub unpriced: u64,
}

impl Cost {
    /// What was spent since `before`, a cost of the same requests but for those made since.
    #[must_use]
    pub fn since(self, before: Self) -> Self {
        Self {
            spent: Money(self.spent.0.saturating_sub(before.spent.0)),
            priced: self.priced.saturating_sub(before.priced),
            unpriced: self.unpriced.saturating_sub(before.unpriced),
        }
    }

    /// What to show: `$0.42`, `$0.42+` when some requests have no price, `$?` when none has
    /// one, and nothing without a request.
    #[must_use]
    pub fn shown(self) -> Option<String> {
        match (self.priced, self.unpriced) {
            (0, 0) => None,
            (0, _) => Some("$?".to_owned()),
            (_, 0) => Some(self.spent.to_string()),
            (_, _) => Some(format!("{}+", self.spent)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cost, Money};

    #[test]
    fn money_is_shown_to_the_nearest_cent() {
        for (millionths, shown) in [
            (0, "$0.00"),
            (4_999, "$0.00"),
            (5_000, "$0.01"),
            (420_000, "$0.42"),
            (12_345_678, "$12.35"),
        ] {
            assert_eq!(Money(millionths).to_string(), shown);
        }
    }

    #[test]
    fn a_cost_says_what_it_does_not_know() {
        let cost = |priced, unpriced| Cost {
            spent: Money(420_000),
            priced,
            unpriced,
        };
        assert_eq!(cost(0, 0).shown(), None);
        assert_eq!(cost(0, 1).shown().as_deref(), Some("$?"));
        assert_eq!(cost(1, 0).shown().as_deref(), Some("$0.42"));
        assert_eq!(cost(1, 1).shown().as_deref(), Some("$0.42+"));
        let before = Cost {
            spent: Money(400_000),
            priced: 1,
            unpriced: 2,
        };
        let since = cost(3, 5).since(before);
        assert_eq!(
            (since.spent, since.priced, since.unpriced),
            (Money(20_000), 2, 3)
        );
    }
}
