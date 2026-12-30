// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The list of the models, and their prices.

use std::{
    collections::HashSet,
    time::{Duration, UNIX_EPOCH},
};

use anthropic::{StatusCode, transport::mock::RecordedRequest};
use fi_core::Catalog as _;
use serde_json::value::to_raw_value;

use super::*;
use crate::login::tests::{LATER, Scratch, stored};

/// One page of the list of models: one with all that fi keeps, and one with its names only.
fn page() -> String {
    json!({
        "data": [
            {
                "type": "model",
                "id": "claude-a",
                "display_name": "Claude A",
                "created_at": "1970-01-02T00:00:00Z",
                "retires_at": "1970-01-03T00:00:00Z",
                "max_input_tokens": 200_000,
                "max_tokens": 64_000,
                "new_field": true,
            },
            {
                "type": "model",
                "id": "claude-b",
                "display_name": "Claude B",
                "created_at": "1970-01-01T00:00:00Z",
                "max_input_tokens": null,
                "max_tokens": null,
            },
        ],
        "has_more": false,
        "first_id": "claude-a",
        "last_id": "claude-b",
    })
    .to_string()
}

#[tokio::test]
async fn models_are_those_of_the_api() {
    let mock = MockHttpClient::new();
    mock.push_json(StatusCode::OK, page());
    let provider = Anthropic::new(mock.client(), DEFAULT_MODEL);
    let models = provider.models().await.unwrap();
    let day = |days: u64| UNIX_EPOCH + Duration::from_secs(days * 86_400);
    let [ref full, ref bare] = *models else {
        panic!("{models:?}");
    };
    assert_eq!(
        (full.id.as_str(), full.name.as_str()),
        ("claude-a", "Claude A")
    );
    assert_eq!(
        (full.context_window, full.max_output),
        (Some(200_000), Some(64_000))
    );
    assert_eq!(
        (full.released_at, full.retires_at),
        (Some(day(1)), Some(day(2)))
    );
    // What fi does not know is kept too.
    assert!(full.details.get().contains(r#""new_field":true"#));
    assert_eq!(
        (bare.context_window, bare.max_output, bare.retires_at),
        (None, None, None)
    );
    let request: RecordedRequest = mock.last_request();
    assert_eq!(request.uri.path(), "/v1/models");
    assert_eq!(
        request.query_pairs(),
        [("limit".to_owned(), "1000".to_owned())]
    );
    assert_eq!(request.header("anthropic-beta"), None);
}

#[tokio::test]
async fn a_login_lists_them_as_claude_code() {
    let mock = MockHttpClient::new();
    mock.push_json(StatusCode::OK, page());
    let scratch = Scratch::new("models");
    scratch.write(&stored("access-1", LATER));
    let builder = anthropic::Client::builder().http_client(mock.clone());
    let provider = Anthropic::with_login(builder, Login::at(&scratch.0), DEFAULT_MODEL).unwrap();
    assert!(provider.subscription());
    provider.models().await.unwrap();
    let request: RecordedRequest = mock.last_request();
    assert_eq!(request.header("anthropic-beta"), Some("oauth-2025-04-20"));
    assert_eq!(request.header("authorization"), Some("Bearer access-1"));
    let agent = request.header("user-agent").unwrap();
    assert!(agent.starts_with("claude-cli/"), "{agent}");
}

#[test]
fn each_price_is_of_one_model_and_size() {
    let mut seen: HashSet<(&str, u64, u64)> = HashSet::new();
    for price in Anthropic::PRICES {
        let key = (price.model, price.valid_from, price.above_prompt_tokens);
        assert!(seen.insert(key), "{price:?}");
        // What is written for longer costs more, and what is read again less.
        assert!(price.cache_read < price.input, "{price:?}");
        assert!(price.input < price.cache_write_5m, "{price:?}");
        assert!(price.cache_write_5m < price.cache_write_1h, "{price:?}");
        assert!(price.input < price.output, "{price:?}");
    }
    let haiku: Vec<u64> = Anthropic::PRICES
        .iter()
        .filter(|price| price.model == "claude-haiku-5-5")
        .map(|price| price.above_prompt_tokens)
        .collect();
    assert_eq!(haiku, [0, 100_000]);
    assert!(
        Anthropic::PRICES
            .iter()
            .any(|price| price.model == DEFAULT_MODEL)
    );
}

/// The details of a model that fi can use.
fn details() -> serde_json::Value {
    json!({
        "id": "claude-sonnet-5-6",
        "max_tokens": 128_000_i32,
        "capabilities": {
            "effort": { "supported": true },
            "thinking": { "types": { "adaptive": { "supported": true } } },
        },
    })
}

#[test]
fn a_model_is_usable_with_all_that_every_request_asks_for() {
    let usable = |details: serde_json::Value| Anthropic::usable(&to_raw_value(&details).unwrap());
    assert!(usable(details()));
    for (field, without) in [
        ("/id", json!("claude-sonnet-5")),
        ("/max_tokens", json!(127_999_i32)),
        ("/capabilities/effort/supported", json!(false)),
        (
            "/capabilities/thinking/types/adaptive/supported",
            json!(false),
        ),
        ("/max_tokens", json!(null)),
        ("/capabilities/effort", json!(null)),
        ("/capabilities/thinking", json!({})),
        ("/capabilities", json!(null)),
    ] {
        let mut details = details();
        *details.pointer_mut(field).unwrap() = without;
        assert!(!usable(details), "{field}");
    }
    assert!(!usable(json!({})));
}
