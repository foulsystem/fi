// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The models, their prices and what a session costs.

use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use fi_core::{
    Compaction, Cost, Entry, Journal as _, Model, Money, Price, ProviderId, Quota, Stop, Tokens,
    Try,
};
use serde_json::value::RawValue;

use super::{Scratch, create, text};
use crate::{ListedModel, Places, Store};

/// A price of the model `m` from `valid_from` for a prompt above `above`, with `input`
/// millionths of a dollar for a million tokens of it and nothing for the rest.
fn price(valid_from: u64, above: u64, input: u64) -> Price {
    Price {
        model: "m",
        valid_from,
        above_prompt_tokens: above,
        input,
        output: 0,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
        fast_times: None,
    }
}

/// A request to `model` at `started` ms, with these tokens.
fn request(model: &str, started: u64, tokens: Tokens) -> Try {
    Try {
        provider: ProviderId::new("p"),
        subscription: false,
        model: model.to_owned(),
        effort: None,
        fast: false,
        started_at: UNIX_EPOCH + Duration::from_millis(started),
        first_token: None,
        duration: Duration::ZERO,
        ended: Ok(Stop::Done),
        answered_by: None,
        request_id: None,
        tokens: Some(tokens),
        cache_miss: None,
        quota: None,
    }
}

const fn tokens(input: u64) -> Tokens {
    Tokens {
        input,
        output: 0,
        thinking: None,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
    }
}

/// What the requests cost, in a new session of `scratch`, at the stored prices.
fn cost(scratch: &Scratch, tries: &[Try]) -> Cost {
    let mut session = scratch.session();
    session.tries(tries, false).unwrap();
    scratch.store().cost(session.id()).unwrap()
}

const fn priced(spent: u64, priced: u64, unpriced: u64) -> Cost {
    Cost {
        spent: Money(spent),
        priced,
        unpriced,
    }
}

#[test]
fn a_longer_prompt_has_the_price_above_its_size() {
    let scratch = Scratch::new("cost-size");
    let prices = [price(0, 0, 1_000_000), price(0, 100_000, 5_000_000)];
    scratch.store().set_prices("p", &prices).unwrap();
    // The cache is part of the prompt.
    let cached = |cache_read, cache_write_5m, cache_write_1h| Tokens {
        cache_read,
        cache_write_5m,
        cache_write_1h,
        ..tokens(99_999)
    };
    for (made, spent) in [
        (tokens(100_000), 100_000),
        (tokens(100_001), 500_005),
        (cached(1, 0, 0), 99_999),
        (cached(2, 0, 0), 499_995),
        (cached(0, 2, 0), 499_995),
        (cached(0, 0, 2), 499_995),
    ] {
        let made = [request("m", 1, made)];
        assert_eq!(cost(&scratch, &made), priced(spent, 1, 0), "{made:?}");
    }
}

#[test]
fn a_request_has_the_price_of_its_time_which_a_correction_changes() {
    let scratch = Scratch::new("cost-time");
    let store = scratch.store();
    let prices = [price(0, 0, 1_000_000), price(2000, 0, 3_000_000)];
    store.set_prices("p", &prices).unwrap();
    let mut session = scratch.session();
    let made = [
        request("m", 1999, tokens(10)),
        request("m", 2000, tokens(100)),
    ];
    session.tries(&made, false).unwrap();
    assert_eq!(store.cost(session.id()).unwrap(), priced(310, 2, 0));
    // The same prices again change nothing, and a corrected one does.
    store.set_prices("p", &prices).unwrap();
    assert_eq!(store.cost(session.id()).unwrap(), priced(310, 2, 0));
    store.set_prices("p", &[price(0, 0, 2_000_000)]).unwrap();
    assert_eq!(store.cost(session.id()).unwrap(), priced(320, 2, 0));
}

#[test]
fn a_request_in_fast_mode_costs_more_and_nothing_known_without_its_price() {
    let scratch = Scratch::new("fast");
    let fast = |model| Try {
        fast: true,
        ..request(model, 1, tokens(10))
    };
    // Stored first without it, as by an older fi.
    scratch
        .store()
        .set_prices("p", &[price(0, 0, 1_000_000)])
        .unwrap();
    let known = Price {
        fast_times: Some(2),
        ..price(0, 0, 1_000_000)
    };
    scratch.store().set_prices("p", &[known]).unwrap();
    let slow = Price {
        model: "slow",
        ..price(0, 0, 1_000_000)
    };
    scratch.store().set_prices("p", &[slow]).unwrap();
    let tries = [request("m", 1, tokens(10)), fast("m"), fast("slow")];
    assert_eq!(cost(&scratch, &tries), priced(30, 2, 1));
}

#[test]
fn a_model_without_a_price_is_counted_apart() {
    let scratch = Scratch::new("cost-unknown");
    scratch
        .store()
        .set_prices("p", &[price(0, 0, 1_000_000)])
        .unwrap();
    let answered = Try {
        answered_by: Some("m".to_owned()),
        ..request("alias", 1, tokens(10))
    };
    // A request without tokens has nothing to price.
    let failed = Try {
        tokens: None,
        ..request("m", 1, tokens(0))
    };
    let other = Try {
        provider: ProviderId::new("q"),
        ..request("m", 1, tokens(10))
    };
    let made = [answered, failed, request("other", 1, tokens(10)), other];
    assert_eq!(cost(&scratch, &made), priced(10, 1, 2));
}

#[test]
fn both_credentials_of_a_session_count_and_removing_it_removes_them() {
    let scratch = Scratch::new("cost-removed");
    let store = scratch.store();
    store.set_prices("p", &[price(0, 0, 1_000_000)]).unwrap();
    let mut session = create(scratch.store(), &[]).unwrap();
    session.append(&text("a")).unwrap();
    let paid = Try {
        subscription: true,
        ..request("m", 1, tokens(10))
    };
    session
        .tries(&[request("m", 1, tokens(1)), paid], false)
        .unwrap();
    let id = session.id();
    drop(session);
    assert_eq!(store.cost(id).unwrap(), priced(11, 2, 0));
    scratch.store().remove(id).unwrap();
    assert_eq!(store.cost(id).unwrap(), Cost::default());
}

#[test]
fn a_session_costs_what_those_below_it_cost_too() {
    let scratch = Scratch::new("cost-below");
    let store = scratch.store();
    store.set_prices("p", &[price(0, 0, 1_000_000)]).unwrap();
    let mut ids = Vec::new();
    let mut session = scratch.session();
    for spent in [1, 10, 100] {
        session.append(&text("go")).unwrap();
        session
            .tries(&[request("m", 1, tokens(spent))], false)
            .unwrap();
        ids.push(session.id());
        let call = session.head().unwrap().unwrap();
        // Back to before the call: a branch that was left was paid for as well.
        session.branch(None).unwrap();
        session = scratch
            .store()
            .create_child(call, Path::new("/tmp"), "system", &[], &Places::default())
            .unwrap();
    }
    for (id, spent) in ids.into_iter().zip([111, 110, 100]) {
        assert_eq!(store.cost(id).unwrap().spent, Money(spent), "{id}");
    }
}

#[test]
fn the_quota_is_that_of_the_last_request_that_says_it_in_the_last_five_hours() {
    let scratch = Scratch::new("quota");
    let store = scratch.store();
    let used = |five_hours| Quota {
        five_hours,
        seven_days: 910,
    };
    let ago = |hours, quota| Try {
        started_at: SystemTime::now() - Duration::from_hours(hours),
        quota,
        ..request("m", 1, tokens(1))
    };
    let several = vec![ago(4, Some(used(2))), ago(4, Some(used(3))), ago(4, None)];
    for (tries, expected) in [
        (vec![], None),
        (vec![ago(5, Some(used(1)))], None),
        (several, Some(used(3))),
    ] {
        let mut session = scratch.session();
        session.tries(&tries, false).unwrap();
        assert_eq!(store.quota(session.id()).unwrap(), expected);
    }
}

/// A model that came out `released` days after 1970.
fn model(id: &str, released: u64, retires: Option<u64>) -> Model {
    let day = |days: u64| UNIX_EPOCH + Duration::from_secs(days * 86_400);
    Model {
        id: id.to_owned(),
        name: id.to_uppercase(),
        context_window: Some(200_000),
        max_output: Some(64_000),
        released_at: Some(day(released)),
        retires_at: retires.map(day),
        details: RawValue::from_string("{}".to_owned()).unwrap(),
    }
}

#[test]
fn the_models_of_a_provider_are_those_it_listed_last() {
    let scratch = Scratch::new("models");
    let store: Store = scratch.store();
    let before = SystemTime::now() - Duration::from_secs(1);
    store.set_models("p", &[model("gone", 1, None)]).unwrap();
    store.set_models("q", &[model("other", 1, None)]).unwrap();
    store
        .set_models("p", &[model("old", 1, Some(2)), model("m", 3, None)])
        .unwrap();
    // The price of the model is that of now, for a short prompt.
    let later = 4_000_000_000_000;
    let prices = [
        price(0, 0, 1),
        price(1, 0, 2),
        price(1, 100_000, 3),
        price(later, 0, 4),
    ];
    store.set_prices("p", &prices).unwrap();
    let listed: Vec<ListedModel> = store.models("p").unwrap();
    let said: Vec<_> = listed
        .iter()
        .map(|m| {
            let retires = m.retires.as_deref();
            (m.id.as_str(), m.name.as_str(), retires, m.price)
        })
        .collect();
    assert_eq!(
        said,
        [
            ("m", "M", None, Some((2, 0))),
            ("old", "OLD", Some("1970-01-03"), None),
        ]
    );
    let first = listed.first().unwrap();
    assert_eq!(first.context_window, Some(200_000));
    assert!(first.fetched_at >= before && first.fetched_at <= SystemTime::now());
}

#[test]
fn writing_to_the_cache_has_the_price_of_its_lifetime_and_the_size_of_the_prompt() {
    let scratch = Scratch::new("cache-write");
    let store: Store = scratch.store();
    let written = |above, five: u64, hour| Price {
        cache_write_5m: five,
        cache_write_1h: hour,
        fast_times: (above > 0).then_some(2),
        ..price(0, above, 0)
    };
    let prices = [
        written(0, 1_000_000, 2_000_000),
        written(100_000, 3_000_000, 4_000_000),
    ];
    store.set_prices("p", &prices).unwrap();
    let five = Duration::from_secs(300);
    let hour = Duration::from_secs(3600);
    for (fast, tokens, lifetime, cost) in [
        (false, 100_000, five, Some(100_000)),
        (false, 100_001, five, Some(300_003)),
        (false, 100_000, hour, Some(200_000)),
        (false, 100_001, hour, Some(400_004)),
        (true, 100_001, hour, Some(800_008)),
        (true, 100_000, hour, None),
    ] {
        let said = store.cache_write("p", "m", fast, tokens, lifetime).unwrap();
        assert_eq!(said, cost.map(Money), "{fast} {tokens} {lifetime:?}");
    }
    assert_eq!(
        store.cache_write("p", "other", false, 10, five).unwrap(),
        None
    );
    assert_eq!(store.cache_write("q", "m", false, 10, five).unwrap(), None);
}

#[test]
fn the_cache_of_a_model_holds_its_last_request_until_it_expires_or_a_compaction() {
    let scratch = Scratch::new("cached");
    let mut session = scratch.session();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let ago = |minutes| {
        let then = now.checked_sub(Duration::from_mins(minutes)).unwrap();
        u64::try_from(then.as_millis()).unwrap()
    };
    let held = |read, five, hour| Tokens {
        cache_read: read,
        cache_write_5m: five,
        cache_write_1h: hour,
        ..tokens(7)
    };
    let tries = [
        request("a", ago(30), held(1, 0, 0)),
        request("a", ago(20), held(100, 20, 3)),
        request("b", ago(10), held(5, 0, 0)),
        Try {
            fast: true,
            ..request("a", ago(5), held(7, 0, 0))
        },
    ];
    session.tries(&tries, false).unwrap();
    let store = scratch.store();
    let cached = |session, provider, model, minutes| {
        let lifetime = Duration::from_mins(minutes);
        store
            .cached(session, provider, model, false, lifetime)
            .unwrap()
    };
    let id = session.id();
    assert_eq!(cached(id, "p", "a", 60), 123);
    assert_eq!(cached(id, "p", "b", 60), 5);
    let fast = |model| store.cached(id, "p", model, true, Duration::from_mins(60));
    assert_eq!(fast("a").unwrap(), 7);
    assert_eq!(fast("b").unwrap(), 0);
    assert_eq!(cached(id, "p", "a", 15), 0);
    assert_eq!(cached(id, "p", "c", 60), 0);
    assert_eq!(cached(id, "q", "a", 60), 0);
    assert_eq!(cached(id + 1, "p", "a", 60), 0);
    let view = Entry::Compaction(Compaction::View("v".to_owned()));
    session.append(&view).unwrap();
    assert_eq!(cached(id, "p", "a", 60), 0);
}
