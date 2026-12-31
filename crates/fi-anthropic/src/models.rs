// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `GET /v1/models`: the models, and their prices.
//! Reference: <https://platform.claude.com/docs/en/api/beta/models/list>.

mod prices;

use std::time::Duration;

use anthropic::{
    Timestamp,
    types::models::{ModelInfo, ModelListParams},
};
use fi_core::{Catalog, Effort, Model, Price};
use serde::Deserialize;
use serde_json::value::{RawValue, to_raw_value};

use crate::{
    Anthropic, AnthropicError, Credential, ID, claude_code, messages::request::MAX_TOKENS,
};
use prices::PRICES;

/// How long one try to list the models waits: without a network, the stored list is printed.
const TIMEOUT: Duration = Duration::from_secs(10);

impl Catalog for Anthropic {
    type Error = AnthropicError;

    const NAME: &'static str = ID;

    const PRICES: &'static [Price] = PRICES;

    async fn models(&self) -> Result<Vec<Model>, AnthropicError> {
        let mut call = self
            .client
            .models()
            .list(ModelListParams::new().limit(1000))
            .timeout(TIMEOUT);
        if let Credential::Login = self.credential {
            call = call
                .header("user-agent", claude_code::user_agent())
                .header("anthropic-beta", claude_code::LOGIN_BETA);
        }
        let listed: Vec<ModelInfo> = call
            .auto_pager()
            .try_collect()
            .await
            .map_err(AnthropicError::Request)?;
        listed.iter().map(model).collect()
    }

    fn usable(details: &RawValue) -> bool {
        serde_json::from_str(details.get()).is_ok_and(
            |Details {
                 max_tokens,
                 capabilities,
             }| {
                max_tokens >= MAX_TOKENS
                    && capabilities.effort.supported
                    && capabilities.thinking.types.adaptive.supported
            },
        )
    }
}

/// Whether `model` refuses a change of effort inside a conversation. The effort of its requests is
/// then the top-level one alone, and a change of that may lose the whole cache.
pub(crate) fn one_effort(model: &str) -> bool {
    ONE_EFFORT.contains(&model)
}

/// Whether `model` has fast mode.
pub(crate) fn has_fast(model: &str) -> bool {
    PRICES
        .iter()
        .any(|price| price.model == model && price.fast_times.is_some())
}

/// `level`, or the one below it when `model` does not know it.
pub(crate) fn taken(model: &str, level: Effort) -> Effort {
    if level == Effort::Xhigh && NO_XHIGH.contains(&model) {
        Effort::High
    } else {
        level
    }
}

/// The models that do not know [`Effort::Xhigh`].
const NO_XHIGH: [&str; 2] = ["claude-opus-4-6", "claude-sonnet-4-6"];

/// Those of [`one_effort`], which the API does not say of them. All later ones take a change.
const ONE_EFFORT: [&str; 8] = [
    "claude-fable-5",
    "claude-mythos-5",
    "claude-mythos-preview",
    "claude-opus-4-6",
    "claude-opus-4-7",
    "claude-opus-4-8",
    "claude-sonnet-4-6",
    "claude-sonnet-5",
];

/// What [`Anthropic::usable`] reads of the details of a model: what every request asks for.
#[derive(Deserialize)]
struct Details {
    max_tokens: i64,
    capabilities: Capabilities,
}

#[derive(Deserialize)]
struct Capabilities {
    effort: Supported,
    thinking: Thinking,
}

#[derive(Deserialize)]
struct Thinking {
    types: ThinkingTypes,
}

#[derive(Deserialize)]
struct ThinkingTypes {
    adaptive: Supported,
}

#[derive(Deserialize)]
struct Supported {
    supported: bool,
}

/// A model of the API, in neutral words.
fn model(info: &ModelInfo) -> Result<Model, AnthropicError> {
    let tokens = |tokens: Option<i64>| tokens.and_then(|tokens| u64::try_from(tokens).ok());
    Ok(Model {
        id: info.id.clone(),
        name: info.display_name.clone(),
        context_window: tokens(info.max_input_tokens),
        max_output: tokens(info.max_tokens),
        released_at: info.created_at.to_system_time(),
        retires_at: info.retires_at.and_then(Timestamp::to_system_time),
        details: to_raw_value(info).map_err(AnthropicError::Encode)?,
    })
}
