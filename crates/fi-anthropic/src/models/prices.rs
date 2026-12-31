// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The prices of Claude, which its API does not give.
//!
//! Copied by hand from <https://platform.claude.com/docs/en/about-claude/pricing> on 2026-12-30.
//! Each row has the columns of that page: input, cache write for 5 minutes, cache write for
//! 1 hour, cache read and output, in millionths of a dollar for a million tokens. Batches, web
//! searches and the 10 % more of US-only inference are left out, so a cost that used them is wrong.

use fi_core::Price;

/// A price that never changed, for a prompt of any size.
const fn price(model: &'static str, amounts: [u64; 5]) -> Price {
    above(model, 0, amounts)
}

/// A price that never changed, for a prompt of more than `above_prompt_tokens`.
const fn above(model: &'static str, above_prompt_tokens: u64, amounts: [u64; 5]) -> Price {
    let [input, five_minutes, hour, cache_read, output] = amounts;
    Price {
        model,
        valid_from: 0,
        above_prompt_tokens,
        input,
        output,
        cache_read,
        cache_write_5m: five_minutes,
        cache_write_1h: hour,
        fast_times: None,
    }
}

/// `price`, of a model that has fast mode on the Claude API without a beta or a contract:
/// <https://platform.claude.com/docs/en/build-with-claude/fast-mode>.
const fn fast(price: Price) -> Price {
    Price {
        fast_times: Some(2),
        ..price
    }
}

pub(crate) const PRICES: &[Price] = &[
    fast(price(
        "claude-fable-5-2",
        [8_000_000, 10_000_000, 16_000_000, 200_000, 40_000_000],
    )),
    fast(price(
        "claude-mythos-5-2",
        [8_000_000, 10_000_000, 16_000_000, 200_000, 40_000_000],
    )),
    price(
        "claude-fable-5-1",
        [10_000_000, 12_500_000, 20_000_000, 250_000, 50_000_000],
    ),
    price(
        "claude-mythos-5-1",
        [10_000_000, 12_500_000, 20_000_000, 250_000, 50_000_000],
    ),
    price(
        "claude-fable-5",
        [10_000_000, 12_500_000, 20_000_000, 1_000_000, 50_000_000],
    ),
    price(
        "claude-mythos-5",
        [10_000_000, 12_500_000, 20_000_000, 1_000_000, 50_000_000],
    ),
    price(
        "claude-opus-5-6",
        [4_000_000, 5_000_000, 8_000_000, 200_000, 20_000_000],
    ),
    fast(price(
        "claude-opus-5-5",
        [4_000_000, 5_000_000, 8_000_000, 200_000, 20_000_000],
    )),
    price(
        "claude-opus-5",
        [5_000_000, 6_250_000, 10_000_000, 500_000, 25_000_000],
    ),
    price(
        "claude-opus-4-8",
        [5_000_000, 6_250_000, 10_000_000, 500_000, 25_000_000],
    ),
    price(
        "claude-opus-4-7",
        [5_000_000, 6_250_000, 10_000_000, 500_000, 25_000_000],
    ),
    price(
        "claude-opus-4-6",
        [5_000_000, 6_250_000, 10_000_000, 500_000, 25_000_000],
    ),
    price(
        "claude-opus-4-5",
        [5_000_000, 6_250_000, 10_000_000, 500_000, 25_000_000],
    ),
    price(
        "claude-opus-4-5-20251101",
        [5_000_000, 6_250_000, 10_000_000, 500_000, 25_000_000],
    ),
    price(
        "claude-opus-4-1-20250805",
        [15_000_000, 18_750_000, 30_000_000, 1_500_000, 75_000_000],
    ),
    price(
        "claude-opus-4-20250514",
        [15_000_000, 18_750_000, 30_000_000, 1_500_000, 75_000_000],
    ),
    price(
        "claude-sonnet-5-6",
        [2_000_000, 2_500_000, 4_000_000, 100_000, 10_000_000],
    ),
    price(
        "claude-sonnet-5-5",
        [2_000_000, 2_500_000, 4_000_000, 100_000, 10_000_000],
    ),
    price(
        "claude-sonnet-5",
        [2_000_000, 2_500_000, 4_000_000, 200_000, 10_000_000],
    ),
    price(
        "claude-sonnet-4-6",
        [3_000_000, 3_750_000, 6_000_000, 300_000, 15_000_000],
    ),
    price(
        "claude-sonnet-4-5",
        [3_000_000, 3_750_000, 6_000_000, 300_000, 15_000_000],
    ),
    price(
        "claude-sonnet-4-5-20250929",
        [3_000_000, 3_750_000, 6_000_000, 300_000, 15_000_000],
    ),
    price(
        "claude-sonnet-4-20250514",
        [3_000_000, 3_750_000, 6_000_000, 300_000, 15_000_000],
    ),
    price(
        "claude-haiku-5-5",
        [100_000, 125_000, 200_000, 10_000, 500_000],
    ),
    price(
        "claude-haiku-4-5",
        [1_000_000, 1_250_000, 2_000_000, 100_000, 5_000_000],
    ),
    price(
        "claude-haiku-4-5-20251001",
        [1_000_000, 1_250_000, 2_000_000, 100_000, 5_000_000],
    ),
    above(
        "claude-haiku-5-5",
        100_000,
        [500_000, 625_000, 1_000_000, 50_000, 2_500_000],
    ),
];
