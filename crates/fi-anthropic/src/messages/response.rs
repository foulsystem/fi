// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What fi keeps of a response.

use anthropic::{
    CallError, ErrorType, StreamError,
    error::ErrorCode,
    types::beta::messages::{BetaContentBlock, BetaMessage, BetaStopDetails, BetaStopReason},
};
use fi_core::{
    CacheMiss, Call, CallId, ErrorName, Event, Events, Failure, Part, Quota, Stop, Tokens,
    ToolSpec, Try, Turn, Usage,
};
use serde_json::value::to_raw_value;

use crate::{AnthropicError, CacheLifetime};

/// The turn of a complete response. Reports a lost cache, unless most of what the API misses was
/// found all the same: it compares with the previous request, and a model asked again after another
/// one still has its own cache. A call of one of `renamed` gets back the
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
        && let tokens = count(reason.cache_missed_input_tokens())
        && let written = count(message.usage.cache_creation_input_tokens)
        && written.saturating_add(count(Some(message.usage.input_tokens))) >= tokens / 2
    {
        // Nobody listening is not a reason to stop.
        drop(events.send(Event::CacheMiss {
            reason: reason.kind().to_owned(),
            tokens,
        }));
    }
    let stop = stop(message.stop_reason.as_ref().map(BetaStopReason::as_str))?;
    if stop == Stop::Refusal {
        let (category, explanation) = match message.stop_details {
            Some(BetaStopDetails::Refusal(ref details)) => (
                details
                    .category
                    .as_ref()
                    .map(|kind| kind.as_str().to_owned()),
                details.explanation.clone(),
            ),
            _ => (None, None),
        };
        drop(events.send(Event::Refused {
            category,
            explanation,
        }));
    }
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

/// Puts in `record` what `message` says about its request. `lifetime` is the one asked for, which
/// is that of the cache written when the response does not tell the two apart.
pub(crate) fn announced(record: &mut Try, message: &BetaMessage, lifetime: CacheLifetime) {
    let usage = &message.usage;
    let written = count(usage.cache_creation_input_tokens);
    let (short, long) = match (usage.cache_creation.as_ref(), lifetime) {
        (Some(split), _) => (
            count(Some(split.ephemeral_5m_input_tokens)),
            count(Some(split.ephemeral_1h_input_tokens)),
        ),
        (None, CacheLifetime::FiveMinutes) => (written, 0),
        (None, CacheLifetime::OneHour) => (0, written),
    };
    record.answered_by = Some(message.model.as_str().to_owned());
    record.tokens = Some(Tokens {
        input: count(Some(usage.input_tokens)),
        output: count(Some(usage.output_tokens)),
        thinking: usage
            .output_tokens_details
            .as_ref()
            .map(|details| count(Some(details.thinking_tokens))),
        cache_read: count(usage.cache_read_input_tokens),
        cache_write_5m: short,
        cache_write_1h: long,
    });
    record.cache_miss = message
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.cache_miss_reason.as_ref())
        .map(|reason| CacheMiss {
            reason: reason.kind().to_owned(),
            tokens: reason
                .cache_missed_input_tokens()
                .map(|tokens| count(Some(tokens))),
        });
}

/// How much of the subscription is used, which the API says in the headers of each response to a
/// login. No document of the API describes them: seen on 2026-12-31.
pub(crate) fn quota<'a>(header: impl Fn(&'static str) -> Option<&'a str>) -> Option<Quota> {
    Some(Quota {
        five_hours: thousandths(header("anthropic-ratelimit-unified-5h-utilization")?)?,
        seven_days: thousandths(header("anthropic-ratelimit-unified-7d-utilization")?)?,
    })
}

/// A share such as `0.91`, in thousandths. More digits are cut off.
fn thousandths(share: &str) -> Option<u64> {
    let (whole, part) = share.split_once('.').unwrap_or((share, ""));
    let whole: u64 = whole.parse().ok()?;
    let part: u64 = format!("{part:0<3}").get(..3)?.parse().ok()?;
    whole.checked_mul(1000)?.checked_add(part)
}

/// Why `error` left a request without a response. Nothing of its text is kept.
pub(crate) fn failure(error: &AnthropicError) -> Failure {
    if let AnthropicError::Request(ref cause) = *error {
        match *cause {
            CallError::Api(ref api) => named(api.error_code(), api.error_type())
                .unwrap_or_else(|| Failure::Status(api.status().as_u16())),
            CallError::Timeout(_) => Failure::Timeout,
            CallError::Request(_)
            | CallError::Connection(_)
            | CallError::Decode(_)
            | CallError::Other(_)
            | _ => cause.status().map_or(Failure::Connection, |status| {
                Failure::Status(status.as_u16())
            }),
        }
    } else if let AnthropicError::Stream(StreamError::Event(ref event)) = *error {
        named(event.error_code(), event.error_type()).unwrap_or(Failure::Broken)
    } else if let AnthropicError::Stream(StreamError::Timeout(_)) = *error {
        Failure::Timeout
    } else {
        Failure::Broken
    }
}

/// The code the API gives, which tells apart errors of one type, else the type. Either only when it
/// is a word.
fn named(code: Option<&ErrorCode>, kind: Option<&ErrorType>) -> Option<Failure> {
    let name = |word: &str| ErrorName::parse(word).map(Failure::Named);
    code.and_then(|code| name(code.as_str()))
        .or_else(|| name(kind?.as_str()))
}

/// A missing or negative count is none.
fn count(tokens: Option<i64>) -> u64 {
    tokens
        .and_then(|tokens| u64::try_from(tokens).ok())
        .unwrap_or_default()
}
