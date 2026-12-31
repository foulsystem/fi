// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which failed requests are sent again, and when.

use std::{error::Error, iter, time::Duration};

use anthropic::{CallError, StreamError, error::ErrorCode};

use crate::AnthropicError;

/// The number of times a failed request is sent again.
const MOST_RETRIES: u32 = 8;
/// The longest wait before it is, in seconds, when the API does not ask for one. [`spread`] may add
/// to it.
const LONGEST_DELAY: u64 = 30;
/// The longest wait the API may ask for. [`spread`] may add to it.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// What the user is told and how long to wait before the next try, after `retried` of them. The
/// error to report when there is none.
pub(super) fn next(
    error: AnthropicError,
    retried: u32,
) -> Result<(String, Duration), AnthropicError> {
    let Some((reason, asked)) = retryable(&error) else {
        return Err(error);
    };
    let wait = asked.unwrap_or_else(|| Duration::from_secs(LONGEST_DELAY.min(1_u64 << retried)));
    if wait > LONGEST_WAIT {
        return Err(AnthropicError::Wait {
            wait,
            source: Box::new(error),
        });
    }
    if retried == MOST_RETRIES {
        return Err(error);
    }
    Ok((reason, spread(wait)))
}

/// `wait`, or up to half as long again, at random: sessions that work side by side are refused
/// together, and would be again if they all came back together. Never less, as the API may have
/// asked for it. Without randomness it is `wait`.
fn spread(wait: Duration) -> Duration {
    wait + wait / 2 * getrandom::u32().unwrap_or_default() / u32::MAX
}

/// Why the API refused a request in fast mode, when it may take the same one without: fast mode is
/// not enabled, has no credits left, or is at its limit or capacity, all of them its own. The API
/// names none of these apart from other errors, which the request without it then meets again.
pub(super) fn refused_fast(error: &AnthropicError) -> Option<String> {
    if let AnthropicError::Request(CallError::Api(ref api)) = *error
        && matches!(api.status().as_u16(), 400 | 402 | 403 | 429 | 529)
    {
        Some(spelled(error))
    } else {
        None
    }
}

/// `error` with its causes.
fn spelled(error: &AnthropicError) -> String {
    let causes: Vec<String> =
        iter::successors(Some::<&dyn Error>(error), |error| (*error).source())
            .map(ToString::to_string)
            .collect();
    causes.join(": ")
}

/// What the user is told and how long the API asks to wait, when sending the request again may
/// help. It does not at a spend limit, which the SDK takes for a rate limit: access returns with
/// the next month, or a higher limit.
fn retryable(error: &AnthropicError) -> Option<(String, Option<Duration>)> {
    let (retryable, asked, code): (bool, Option<Duration>, Option<&ErrorCode>) =
        if let AnthropicError::Request(ref cause) = *error {
            let (asked, code) = if let CallError::Api(ref api) = *cause {
                (api.retry_after(), api.error_code())
            } else {
                (None, None)
            };
            (cause.is_retryable(), asked, code)
        } else if let AnthropicError::Stream(ref cause) = *error {
            let (asked, code) = if let StreamError::Event(ref event) = *cause {
                (event.retry_after(), event.error_code())
            } else {
                (None, None)
            };
            (cause.is_retryable(), asked, code)
        } else {
            return None;
        };
    let spent = matches!(
        code,
        Some(ErrorCode::EnforcedSpendLimitReached | ErrorCode::ContractSpendLimitReached)
    );
    if spent || !retryable {
        return None;
    }
    Some((spelled(error), asked))
}
