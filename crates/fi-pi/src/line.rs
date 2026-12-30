// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lines of a session file, as far as fi reads them. pi's `session-format.md` and
//! `message-types.md` say what they hold.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// What every line has.
#[derive(Deserialize)]
pub(crate) struct Head {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) id: Option<String>,
    #[serde(rename = "parentId")]
    pub(crate) parent: Option<String>,
    pub(crate) timestamp: Option<String>,
}

/// The first line, after its type and time.
#[derive(Deserialize)]
pub(crate) struct Header {
    pub(crate) version: Option<u64>,
}

/// What the first line of version 3 says.
#[derive(Deserialize)]
pub(crate) struct Opening {
    pub(crate) id: String,
    pub(crate) cwd: String,
    #[serde(rename = "parentSession")]
    pub(crate) parent: Option<String>,
}

/// What a line says, by its type.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Body {
    /// Its message is read by its role.
    Message {
        message: Value,
    },
    ThinkingLevelChange {
        #[serde(rename = "thinkingLevel")]
        level: String,
    },
    /// Tokens used outside a turn.
    Usage {
        kind: Option<String>,
        provider: String,
        model: String,
        usage: Counted,
    },
    Compaction {
        summary: String,
        usage: Option<Counted>,
    },
    BranchSummary {
        summary: String,
        usage: Option<Counted>,
    },
    CustomMessage {
        content: Contents,
    },
    #[serde(other)]
    Other,
}

/// A message, by its role.
#[derive(Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
pub(crate) enum Message {
    User {
        content: Contents,
    },
    /// What an extension added for the model.
    Custom {
        content: Contents,
    },
    /// Read as [`Assistant`], from the same value.
    Assistant,
    ToolResult {
        #[serde(rename = "toolCallId")]
        call: String,
        content: Contents,
        #[serde(rename = "isError", default)]
        failed: bool,
        usage: Option<Counted>,
        timestamp: Option<u64>,
    },
    #[serde(other)]
    Other,
}

/// One response of a model.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Assistant {
    pub(crate) content: Vec<Block>,
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) response_model: Option<String>,
    pub(crate) response_id: Option<String>,
    pub(crate) thinking_level: Option<String>,
    pub(crate) usage: Option<Counted>,
    pub(crate) stop_reason: Option<String>,
    pub(crate) timestamp: Option<u64>,
    pub(crate) duration_ms: Option<f64>,
}

/// What a message holds: a text, or blocks.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Contents {
    Text(String),
    Blocks(Vec<Block>),
}

/// A piece of a message. The bytes of an image are not read.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum Block {
    Text {
        text: String,
    },
    Image {
        #[serde(rename = "mimeType")]
        mime: String,
    },
    ToolCall {
        id: String,
        name: String,
        #[serde(default)]
        arguments: Value,
    },
    /// Thinking, and what a later pi adds.
    #[serde(other)]
    Other,
}

/// The tokens and the cost of one request, as pi counts them.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct Counted {
    #[serde(deserialize_with = "count")]
    pub(crate) input: u64,
    #[serde(deserialize_with = "count")]
    pub(crate) output: u64,
    #[serde(rename = "cacheRead", deserialize_with = "count")]
    pub(crate) cache_read: u64,
    /// Those kept for an hour included.
    #[serde(rename = "cacheWrite", deserialize_with = "count")]
    pub(crate) cache_write: u64,
    #[serde(rename = "cacheWrite1h", deserialize_with = "count")]
    pub(crate) cache_write_1h: u64,
    /// Part of the output.
    pub(crate) reasoning: Option<f64>,
    pub(crate) cost: Option<Charged>,
}

#[derive(Deserialize)]
pub(crate) struct Charged {
    /// In dollars.
    pub(crate) total: f64,
}

/// A count of tokens. pi adds some up as floats; a count never fails a line.
fn count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    Ok(Option::<f64>::deserialize(deserializer)?.map_or(0, whole))
}

/// `number` as the nearest whole count, 0 when it is none.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a cast of a float saturates, and takes NaN as 0"
)]
pub(crate) fn whole(number: f64) -> u64 {
    number.round() as u64
}
