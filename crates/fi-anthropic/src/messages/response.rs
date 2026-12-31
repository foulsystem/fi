// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What fi keeps of a response.

use anthropic::{
    CallError, ErrorType, StreamError,
    error::ErrorCode,
    types::beta::messages::{
        BetaCacheCreation, BetaContentBlock, BetaFallbackBlock, BetaIterationsUsageItem,
        BetaMessage, BetaRefusalCategory, BetaSpeed, BetaStopDetails, BetaStopReason,
    },
};
use fi_core::{
    CacheMiss, Call, CallId, ErrorName, Event, Events, Failure, Part, Quota, Stop, Tokens,
    ToolSpec, Try, Turn, Usage,
};
use serde_json::value::to_raw_value;
use std::borrow::Cow;

use crate::{AnthropicError, CacheLifetime, models};

/// The turn of a complete response. Reports a lost cache, unless most of what the API misses was
/// found all the same: it compares with the previous request, and a model asked again after another
/// one still has its own cache. A call of one of `renamed` gets back the
/// name of the tool, whatever its case in the response. The calls of a model that declined are
/// left out: the API takes no result for them.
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
        let (explanation, busy) = match message.stop_details {
            Some(BetaStopDetails::Refusal(ref details)) => (
                details.explanation.clone(),
                details.recommended_model.clone(),
            ),
            _ => (None, None),
        };
        drop(events.send(Event::Refused {
            category: category(message).map(|kind| kind.as_str().to_owned()),
            explanation,
            busy,
        }));
    }
    let mut parts: Vec<Part> = Vec::new();
    let answer = handover(&message.content);
    for (index, block) in message.content.iter().enumerate() {
        if let BetaContentBlock::Text(ref text) = *block {
            parts.push(Part::Text(text.text.clone()));
        } else if let BetaContentBlock::ToolUse(ref call) = *block
            && index >= answer
        {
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
            fast: fast(message),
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

/// Where the last model that answered begins: at the last `fallback` block, or at the start.
pub(crate) fn handover(content: &[BetaContentBlock]) -> usize {
    content
        .iter()
        .rposition(|block| matches!(*block, BetaContentBlock::Fallback(_)))
        .unwrap_or_default()
}

/// Whether the model that answered did so in fast mode. After a fallback the message may still say
/// that of the model that opened it, so one without fast mode is known to have had none.
fn fast(message: &BetaMessage) -> bool {
    message.usage.speed == Some(BetaSpeed::Fast)
        && fallbacks(message)
            .next_back()
            .is_none_or(|fallback| models::has_fast(fallback.to.model.as_str()))
}

/// Each place where a model declined and another one took over.
fn fallbacks(message: &BetaMessage) -> impl DoubleEndedIterator<Item = &BetaFallbackBlock> {
    message.content.iter().filter_map(|block| {
        if let BetaContentBlock::Fallback(ref fallback) = *block {
            Some(fallback)
        } else {
            None
        }
    })
}

/// The models that declined before the one that answered, with what is billed for each. fi uses no
/// tools of the API, so each has one entry in the usage.
pub(crate) fn declined(
    message: &BetaMessage,
    lifetime: CacheLifetime,
) -> Vec<(String, Option<Tokens>)> {
    let mut attempts = attempts(message)
        .filter(|attempt| matches!(**attempt, BetaIterationsUsageItem::Message(_)));
    fallbacks(message)
        .map(|fallback| {
            let tokens = attempts.next().map(|attempt| {
                let split = attempt.cache_creation();
                let written = attempt.cache_creation_input_tokens();
                let (short, long) = cache_written(written, split.as_deref(), lifetime);
                Tokens {
                    input: count(attempt.input_tokens()),
                    output: count(attempt.output_tokens()),
                    thinking: None,
                    cache_read: count(attempt.cache_read_input_tokens()),
                    cache_write_5m: short,
                    cache_write_1h: long,
                }
            });
            let category = fallback.trigger.category.as_ref();
            (
                fallback.from.model.as_str().to_owned(),
                tokens.filter(|tokens| billed(category, *tokens)),
            )
        })
        .collect()
}

/// What each model asked within the request used.
fn attempts(message: &BetaMessage) -> impl DoubleEndedIterator<Item = &BetaIterationsUsageItem> {
    message.usage.iterations.iter().flatten()
}

/// Why the last model declined, when it did and says so.
fn category(message: &BetaMessage) -> Option<&BetaRefusalCategory> {
    match message.stop_details {
        Some(BetaStopDetails::Refusal(ref details)) => details.category.as_ref(),
        _ => None,
    }
}

/// Whether a refusal is billed: always after some output, else by its category. No field says it:
/// <https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback/pricing>.
fn billed(category: Option<&BetaRefusalCategory>, tokens: Tokens) -> bool {
    tokens.output > 0
        || matches!(
            category,
            Some(
                BetaRefusalCategory::Bio
                    | BetaRefusalCategory::FrontierLlm
                    | BetaRefusalCategory::ReasoningExtraction
            )
        )
}

/// The tokens written to the cache for five minutes and for an hour, of `written` in all.
/// `lifetime` is the one asked for, and that of all of them when the API does not `split` them.
fn cache_written(
    written: Option<i64>,
    split: Option<&BetaCacheCreation>,
    lifetime: CacheLifetime,
) -> (u64, u64) {
    match (split, lifetime) {
        (Some(split), _) => (
            count(Some(split.ephemeral_5m_input_tokens)),
            count(Some(split.ephemeral_1h_input_tokens)),
        ),
        (None, CacheLifetime::FiveMinutes) => (count(written), 0),
        (None, CacheLifetime::OneHour) => (0, count(written)),
    }
}

/// Puts in `record` what `message` says about its request, and about the model that answered it.
/// `lifetime` is that of the cache asked for.
pub(crate) fn announced(record: &mut Try, message: &BetaMessage, lifetime: CacheLifetime) {
    let usage = &message.usage;
    // After a fallback in the middle of a stream, the message still has the name and the split of
    // the model that opened it.
    let last = attempts(message)
        .rfind(|attempt| matches!(**attempt, BetaIterationsUsageItem::FallbackMessage(_)));
    let split = match last {
        Some(attempt) => attempt.cache_creation(),
        None => usage.cache_creation.as_ref().map(Cow::Borrowed),
    };
    let (short, long) = cache_written(
        usage.cache_creation_input_tokens,
        split.as_deref(),
        lifetime,
    );
    let model = fallbacks(message)
        .next_back()
        .map_or(&message.model, |fallback| &fallback.to.model);
    record.answered_by = Some(model.as_str().to_owned());
    record.fast = fast(message);
    let tokens = Tokens {
        input: count(Some(usage.input_tokens)),
        output: count(Some(usage.output_tokens)),
        thinking: usage
            .output_tokens_details
            .as_ref()
            .map(|details| count(Some(details.thinking_tokens))),
        cache_read: count(usage.cache_read_input_tokens),
        cache_write_5m: short,
        cache_write_1h: long,
    };
    let refused = message.stop_reason.as_ref().map(BetaStopReason::as_str) == Some("refusal");
    record.tokens = (!refused || billed(category(message), tokens)).then_some(tokens);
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
