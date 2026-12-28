// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What fi keeps of a response.

use anthropic::types::beta::messages::{BetaContentBlock, BetaMessage, BetaStopReason};
use fi_core::{Call, CallId, Event, Events, Part, Stop, ToolSpec, Turn, Usage};
use serde_json::value::to_raw_value;

use crate::AnthropicError;

/// The turn of a complete response. Reports a lost cache. A call of one of `renamed` gets back the
/// name of the tool, whatever its case in the response.
pub(crate) fn turn(
    message: &BetaMessage,
    events: &Events,
    renamed: &[ToolSpec],
) -> Result<Turn, AnthropicError> {
    if let Some(reason) = message
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.cache_miss_reason.as_ref())
        && reason.kind().ends_with("_changed")
    {
        // Nobody listening is not a reason to stop.
        drop(events.send(Event::CacheMiss {
            reason: reason.kind().to_owned(),
            tokens: count(reason.cache_missed_input_tokens()),
        }));
    }
    let stop = stop(message.stop_reason.as_ref().map(BetaStopReason::as_str))?;
    let mut parts: Vec<Part> = Vec::new();
    for block in &message.content {
        if let BetaContentBlock::Text(ref text) = *block {
            parts.push(Part::Text(text.text.clone()));
        } else if let BetaContentBlock::ToolUse(ref call) = *block {
            let name = renamed
                .iter()
                .find(|tool| tool.name.eq_ignore_ascii_case(&call.name))
                .map_or(&call.name, |tool| &tool.name);
            parts.push(Part::Call(Call {
                id: CallId::new(&call.id),
                name: name.clone(),
                input: to_raw_value(&call.input).map_err(AnthropicError::Encode)?,
            }));
        }
    }
    Ok(Turn {
        parts,
        native: to_raw_value(message).map_err(AnthropicError::Encode)?,
        stop,
        usage: Usage {
            input: count(Some(message.usage.input_tokens)),
            output: count(Some(message.usage.output_tokens)),
            cache_read: count(message.usage.cache_read_input_tokens),
            cache_write: count(message.usage.cache_creation_input_tokens),
        },
    })
}

pub(crate) fn stop(reason: Option<&str>) -> Result<Stop, AnthropicError> {
    match reason {
        Some("end_turn" | "stop_sequence") => Ok(Stop::Done),
        Some("tool_use") => Ok(Stop::Tools),
        Some("pause_turn") => Ok(Stop::Pause),
        Some("max_tokens" | "model_context_window_exceeded" | "server_timeout") => Ok(Stop::Length),
        Some("refusal") => Ok(Stop::Refusal),
        Some(other) => Err(AnthropicError::StopReason(other.to_owned())),
        None => Err(AnthropicError::NoStopReason),
    }
}

/// A missing or negative count is none.
fn count(tokens: Option<i64>) -> u64 {
    tokens
        .and_then(|tokens| u64::try_from(tokens).ok())
        .unwrap_or_default()
}
