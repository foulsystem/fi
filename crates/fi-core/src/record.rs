// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What is recorded of the requests to a provider, and of the tool calls that ran, and what an
//! import of another agent's session gives to store.

use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use crate::{
    catalog::Money,
    contract::Stop,
    entry::{CallId, Effort, Entry, ProviderId},
};

/// One request to a provider, whether it gave a response or not. A model that declined before
/// another one went on has a try of its own, with the times of their one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Try {
    /// Who was asked.
    pub provider: ProviderId,
    /// Whether it was sent with a subscription rather than a key.
    pub subscription: bool,
    /// The model asked for.
    pub model: String,
    /// The effort asked for, when one was.
    pub effort: Option<Effort>,
    /// Whether it ran in the provider's fast mode, or was to if there is no response.
    pub fast: bool,
    /// When it was sent.
    pub started_at: SystemTime,
    /// How long until the first text or tool input.
    pub first_token: Option<Duration>,
    /// How long it took.
    pub duration: Duration,
    /// Why the response ended, or why there is none.
    pub ended: Result<Stop, Failure>,
    /// The model that answered.
    pub answered_by: Option<String>,
    /// What the provider calls the request.
    pub request_id: Option<String>,
    /// What it used, as far as the provider announced it. None too when it is not billed.
    pub tokens: Option<Tokens>,
    /// Why the provider's cache was not read in full.
    pub cache_miss: Option<CacheMiss>,
    /// How much of the subscription was used after it, when the provider says.
    pub quota: Option<Quota>,
}

/// One row of a session of another agent, in the order in which it is stored. Its entries are
/// numbered from 0 in that order, and a row names only entries given before it.
#[derive(Debug, Clone)]
pub enum Foreign {
    /// An entry.
    Entry {
        /// The entry it follows, none for a root.
        parent: Option<usize>,
        /// When the other agent wrote it.
        at: SystemTime,
        /// The entry.
        entry: Entry,
    },
    /// A request.
    Request {
        /// The response it gave, none when fi stores none.
        entry: Option<usize>,
        /// The request.
        request: Reported,
    },
}

/// A request that another agent made, as far as it tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reported {
    /// What it was for, such as `turn` or `compaction`.
    pub purpose: String,
    /// Who was asked.
    pub provider: String,
    /// The model asked for.
    pub model: String,
    /// The model that answered, when another than the one asked for.
    pub answered_by: Option<String>,
    /// The effort asked for, when one was.
    pub effort: Option<Effort>,
    /// When it was sent.
    pub started_at: SystemTime,
    /// How long it took.
    pub duration: Option<Duration>,
    /// Why the response ended, or why there is none.
    pub ended: Option<Result<Stop, Failure>>,
    /// What the provider calls the request.
    pub request_id: Option<String>,
    /// What it used.
    pub tokens: Option<Tokens>,
    /// What the other agent says it cost.
    pub cost: Option<Money>,
}

/// Why a request gave no response. It never holds the text of an error, which may quote the
/// request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The type of error the API names.
    Named(ErrorName),
    /// The HTTP status of an error without a type.
    Status(u16),
    /// The API was not reached.
    Connection,
    /// The response broke off, or could not be read.
    Broken,
    /// It took too long.
    Timeout,
    /// The user cancelled it.
    Cancelled,
}

/// The code or type of an error of an API, such as `overloaded_error`: a word, never a sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorName(String);

/// The longest type of error taken for one.
const LONGEST_NAME: usize = 64;

impl ErrorName {
    /// `name`, if it is a word of lowercase letters, digits and `_`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let word = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_';
        ((1..=LONGEST_NAME).contains(&name.len()) && name.bytes().all(word))
            .then(|| Self(name.to_owned()))
    }

    /// The word.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The tokens of one request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Read without the cache.
    pub input: u64,
    /// Written by the model.
    pub output: u64,
    /// Those of the output that were reasoning, when the provider says.
    pub thinking: Option<u64>,
    /// Read from the cache.
    pub cache_read: u64,
    /// Written to the cache for five minutes.
    pub cache_write_5m: u64,
    /// Written to the cache for an hour.
    pub cache_write_1h: u64,
}

/// Why a provider did not read its cache in full.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheMiss {
    /// In the provider's words.
    pub reason: String,
    /// About how many tokens were sent again, when the provider says.
    pub tokens: Option<u64>,
}

/// How much of the limits of a subscription is used, by all that shares it, in thousandths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quota {
    /// Of the limit for five hours.
    pub five_hours: u64,
    /// Of the limit for seven days.
    pub seven_days: u64,
}

/// Where a provider puts each request it sent.
#[derive(Debug, Default)]
pub struct Tries(Mutex<Vec<Try>>);

impl Tries {
    /// Starts a try, which is kept when what this returns is dropped. Until it is told how it
    /// ended, it ends as cancelled.
    pub fn start(
        &self,
        provider: ProviderId,
        subscription: bool,
        model: &str,
        effort: Option<Effort>,
    ) -> Running<'_> {
        Running {
            tries: self,
            started: Instant::now(),
            record: Try {
                provider,
                subscription,
                model: model.to_owned(),
                effort,
                fast: false,
                started_at: SystemTime::now(),
                first_token: None,
                duration: Duration::ZERO,
                ended: Err(Failure::Cancelled),
                answered_by: None,
                request_id: None,
                tokens: None,
                cache_miss: None,
                quota: None,
            },
        }
    }

    /// The tries that ended, in the order they did.
    #[must_use]
    pub fn into_vec(self) -> Vec<Try> {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A try under way.
#[derive(Debug)]
pub struct Running<'a> {
    tries: &'a Tries,
    started: Instant,
    /// What is known of it. `duration` is set when it ends.
    pub record: Try,
}

impl Running<'_> {
    /// Keeps a try for `model`, which declined within this request, in fast mode if `fast`, and
    /// used `tokens`. It comes before the try of the model that answered.
    pub fn declined(&self, model: String, fast: bool, tokens: Option<Tokens>) {
        self.keep(Try {
            ended: Ok(Stop::Refusal),
            answered_by: Some(model),
            fast,
            tokens,
            first_token: None,
            cache_miss: None,
            ..self.record.clone()
        });
    }

    fn keep(&self, mut record: Try) {
        record.duration = self.started.elapsed();
        let mut tries = self.tries.0.lock().unwrap_or_else(PoisonError::into_inner);
        tries.push(record);
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.keep(self.record.clone());
    }
}

/// One call that ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRun {
    /// The call.
    pub call: CallId,
    /// The name the call gave.
    pub tool: String,
    /// When it started.
    pub started_at: SystemTime,
    /// How long it ran.
    pub duration: Duration,
    /// Whether the tool failed.
    pub failed: bool,
    /// The bytes of what the model reads from it.
    pub output_bytes: u64,
    /// What it changed in a file, when it knows.
    pub lines: Option<Lines>,
}

/// The lines a change added and removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Lines {
    /// Those only the new file has.
    pub added: u64,
    /// Those only the old file had.
    pub removed: u64,
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{CacheMiss, ErrorName, Tokens, Tries};
    use crate::{ProviderId, Stop};

    #[test]
    fn a_model_that_declined_has_its_own_tokens_and_none_of_what_came_after() {
        let tokens = |input| {
            Some(Tokens {
                input,
                ..Tokens::default()
            })
        };
        let tries = Tries::default();
        let mut running = tries.start(ProviderId::new("p"), false, "asked", None);
        assert!(!running.record.fast);
        let record = &mut running.record;
        record.request_id = Some("req".to_owned());
        record.first_token = Some(Duration::from_secs(1));
        record.answered_by = Some("other".to_owned());
        record.tokens = tokens(2);
        record.cache_miss = Some(CacheMiss {
            reason: "model".to_owned(),
            tokens: None,
        });
        running.declined("asked".to_owned(), true, tokens(1));
        drop(running);

        let [ref declined, ref answered] = tries.into_vec()[..] else {
            panic!("not two tries");
        };
        assert_eq!(declined.ended, Ok(Stop::Refusal));
        assert_eq!(declined.answered_by.as_deref(), Some("asked"));
        assert_eq!(declined.request_id.as_deref(), Some("req"));
        assert_eq!((declined.fast, answered.fast), (true, false));
        assert_eq!((declined.tokens, answered.tokens), (tokens(1), tokens(2)));
        assert_eq!((declined.first_token, &declined.cache_miss), (None, &None));
    }

    #[test]
    fn the_name_of_an_error_is_a_word() {
        let longest = "a".repeat(64);
        for word in ["a", "overloaded_error", "e2", &longest] {
            let name = ErrorName::parse(word).unwrap();
            assert_eq!(name.as_str(), word);
        }
        let too_long = "a".repeat(65);
        for text in ["", "Overloaded", "a b", "a-b", &too_long] {
            assert_eq!(ErrorName::parse(text), None, "{text}");
        }
    }
}
