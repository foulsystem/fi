// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Claude, through the Messages API.

mod catalog;
mod claude_code;
mod login;
mod prices;
mod request;
mod response;
#[cfg(test)]
mod tests;

use std::{
    error::Error,
    iter,
    time::{Duration, Instant},
};

use anthropic::{
    CallError, StreamError,
    types::beta::messages::{
        BetaContentBlockDelta, BetaMessage, BetaMessageStreamEvent, BetaStopReason,
        MessageCreateParams,
    },
};
use fi_core::{Entry, Event, Events, Failure, Provider, ProviderId, Request, ToolSpec, Try, Turn};
use metrics::histogram;
use serde::Deserialize;
use tokio::time::sleep;
use tracing::{info, warn};
use uuid::Uuid;

pub use crate::login::{Login, LoginError, Method};

/// The model asked when none is chosen.
pub const DEFAULT_MODEL: &str = "claude-opus-5-6";

/// The provider with a key. It names the format of `native`: a response of the Messages API.
const ID: &str = "anthropic";
/// The provider with a subscription. `native` is not sent back across the two.
const LOGIN_ID: &str = "anthropic-login";

/// The number of times a failed request is sent again.
const MOST_RETRIES: u32 = 8;
/// The longest wait before it is, when the API does not ask for one.
const LONGEST_DELAY: u64 = 30;
/// The longest wait the API may ask for.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// How long the API keeps the prompt cache of a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub enum CacheLifetime {
    /// One hour.
    #[default]
    #[serde(rename = "1h")]
    OneHour,
    /// Five minutes.
    #[serde(rename = "5m")]
    FiveMinutes,
}

impl CacheLifetime {
    /// The same, as a time.
    #[must_use]
    pub fn duration(self) -> Duration {
        match self {
            Self::OneHour => Duration::from_hours(1),
            Self::FiveMinutes => Duration::from_mins(5),
        }
    }
}

/// What the requests are sent with, which decides what they look like.
#[derive(Clone, Copy, Debug)]
enum Credential {
    Key,
    Login,
}

impl Credential {
    const fn id(self) -> &'static str {
        match self {
            Self::Key => ID,
            Self::Login => LOGIN_ID,
        }
    }
}

/// Why Claude gave no response.
#[derive(Debug, thiserror::Error)]
pub enum AnthropicError {
    /// The SDK refused the settings of the environment.
    #[error("cannot create the API client")]
    Client(#[source] anthropic::ConfigError),
    /// The environment holds no key.
    #[error("no API key: set ANTHROPIC_API_KEY")]
    MissingKey,
    /// A content type the API does not take.
    #[error("the Claude API takes images and PDF files, not {0}")]
    Media(String),
    /// The input schema of a tool is not one.
    #[error("the input schema of the tool {name} is invalid")]
    Schema {
        /// The tool.
        name: String,
        /// Why.
        #[source]
        source: serde_json::Error,
    },
    /// A stored response could not be read back.
    #[error("cannot read a stored response")]
    Native(#[source] serde_json::Error),
    /// The input of a stored call could not be read back.
    #[error("cannot read the input of the call {call}")]
    Input {
        /// The call.
        call: String,
        /// Why.
        #[source]
        source: serde_json::Error,
    },
    /// The session holds a compaction block of the API.
    #[error("this fi cannot send a compaction block of the API")]
    Compaction,
    /// The request failed.
    #[error("the request failed")]
    Request(#[source] anthropic::CallError),
    /// The response broke off.
    #[error("the response broke off")]
    Stream(#[source] anthropic::StreamError),
    /// The API asks for a wait that is too long to sit through.
    #[error("the API asks to wait {} before another try", spelled(*wait))]
    Wait {
        /// How long.
        wait: Duration,
        /// What the API answered.
        #[source]
        source: Box<AnthropicError>,
    },
    /// A response could not be written as JSON.
    #[error("cannot encode the response as JSON")]
    Encode(#[source] serde_json::Error),
    /// The response ended for a reason fi does not know.
    #[error("the response ended with the unknown stop reason {0}")]
    StopReason(String),
    /// The response ended without a reason.
    #[error("the response ended without a stop reason")]
    NoStopReason,
}

/// A model of the Claude API.
#[derive(Clone, Debug)]
pub struct Anthropic {
    client: anthropic::Client,
    model: String,
    credential: Credential,
    cache: CacheLifetime,
}

impl Anthropic {
    /// Uses the key and the settings the SDK reads from the environment.
    ///
    /// # Errors
    ///
    /// When there is no key, or a setting is invalid.
    pub fn from_env(model: impl Into<String>) -> Result<Self, AnthropicError> {
        let client = anthropic::Client::from_env().map_err(AnthropicError::Client)?;
        Self::keyed(client, model)
    }

    /// A model reached with `client`, which must have a key or a token.
    fn keyed(client: anthropic::Client, model: impl Into<String>) -> Result<Self, AnthropicError> {
        // The SDK would report it only with the first request, after the session is stored.
        if client.api_key().is_none() && client.auth_token().is_none() {
            return Err(AnthropicError::MissingKey);
        }
        Ok(Self::new(client, model))
    }

    /// Uses a client built by the caller.
    pub fn new(client: anthropic::Client, model: impl Into<String>) -> Self {
        Self {
            client,
            model: model.into(),
            credential: Credential::Key,
            cache: CacheLifetime::default(),
        }
    }

    /// Keeps the prompt cache of the requests for `lifetime` instead of one hour.
    #[must_use]
    pub fn with_cache(mut self, lifetime: CacheLifetime) -> Self {
        self.cache = lifetime;
        self
    }

    /// The model the next requests ask for.
    pub fn set_model(&mut self, model: impl Into<String>) {
        self.model = model.into();
    }

    /// Whether its requests are paid by a subscription.
    #[must_use]
    pub fn subscription(&self) -> bool {
        matches!(self.credential, Credential::Login)
    }

    /// Uses a subscription login. Nothing is read from the environment.
    ///
    /// # Errors
    ///
    /// When the client cannot be created.
    pub fn from_login(login: Login, model: impl Into<String>) -> Result<Self, AnthropicError> {
        Self::with_login(anthropic::Client::builder(), login, model)
    }

    fn with_login(
        builder: anthropic::ClientBuilder,
        login: Login,
        model: impl Into<String>,
    ) -> Result<Self, AnthropicError> {
        let client = builder
            .credentials(login)
            .build()
            .map_err(AnthropicError::Client)?;
        Ok(Self {
            credential: Credential::Login,
            ..Self::new(client, model)
        })
    }
}

/// The model of the last response of Claude among `entries`, which are oldest first: with a key or
/// a login. A response of another provider, as those of an imported session, does not count.
pub fn last_model<'a>(entries: impl DoubleEndedIterator<Item = &'a Entry>) -> Option<&'a str> {
    entries.rev().find_map(|entry| {
        if let Entry::Assistant { ref origin, .. } = *entry
            && [ID, LOGIN_ID].contains(&origin.provider.as_str())
        {
            Some(origin.model.as_str())
        } else {
            None
        }
    })
}

impl Provider for Anthropic {
    type Error = AnthropicError;

    fn id(&self) -> ProviderId {
        ProviderId::new(self.credential.id())
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn turn(&self, request: Request<'_>, events: &Events) -> Result<Turn, AnthropicError> {
        let session = request.preamble.session;
        // The tools whose names the request changes.
        let renamed: &[ToolSpec] = match self.credential {
            Credential::Key => &[],
            Credential::Login => request.preamble.tools,
        };
        let tries = request.tries;
        // The one in force, which the request says where it changed.
        let effort = request.entries.iter().rev().find_map(|entry| {
            if let Entry::Effort(level) = *entry {
                Some(level)
            } else {
                None
            }
        });
        let params = request::params(self.credential, &self.model, self.cache, request)?;
        let mut retried: u32 = 0;
        let message = loop {
            let sent = {
                // Both credentials are one provider, told apart by `subscription`.
                let subscription = self.subscription();
                let mut running =
                    tries.start(ProviderId::new(ID), subscription, &self.model, effort);
                let sent = self
                    .message(params.clone(), session, events, &mut running.record)
                    .await;
                running.record.ended = match sent {
                    Ok(ref message) => {
                        response::stop(message.stop_reason.as_ref().map(BetaStopReason::as_str))
                            .or(Err(Failure::Broken))
                    }
                    Err(ref error) => Err(response::failure(error)),
                };
                sent
            };
            let error = match sent {
                Ok(message) => break message,
                Err(error) => error,
            };
            let Some((reason, asked)) = retryable(&error) else {
                return Err(error);
            };
            let wait =
                asked.unwrap_or_else(|| Duration::from_secs(LONGEST_DELAY.min(1_u64 << retried)));
            if wait > LONGEST_WAIT {
                return Err(AnthropicError::Wait {
                    wait,
                    source: Box::new(error),
                });
            }
            if retried == MOST_RETRIES {
                return Err(error);
            }
            // Nobody listening is not a reason to stop.
            drop(events.send(Event::Retry { reason, wait }));
            sleep(wait).await;
            retried += 1;
        };
        response::turn(&message, events, renamed)
    }
}

impl Anthropic {
    /// One try: sends the request and reads the whole response. Puts in `record` what it learns
    /// on the way.
    async fn message(
        &self,
        params: MessageCreateParams,
        session: Uuid,
        events: &Events,
        record: &mut Try,
    ) -> Result<BetaMessage, AnthropicError> {
        // fi retries the whole turn itself: the SDK does not retry a response that broke off.
        let mut call = self
            .client
            .beta()
            .messages()
            .create_stream(params)
            .max_retries(0);
        if let Credential::Login = self.credential {
            for (name, value) in claude_code::headers(session) {
                call = call.header(name, value);
            }
        }
        let mut start: Option<Instant> = Some(Instant::now());
        let mut stream = call.accumulate().await.map_err(|error| {
            let status: Option<u16> = error.status().map(|status| status.as_u16());
            // Never the text of an error: the API may quote the request in it.
            warn!(request_id = error.request_id(), status, "request failed");
            record.request_id = error.request_id().map(str::to_owned);
            AnthropicError::Request(error)
        })?;
        info!(request_id = stream.request_id(), "response");
        let request_id: Option<String> = stream.request_id().map(str::to_owned);
        record.request_id.clone_from(&request_id);
        let status: Option<u16> = Some(stream.status().as_u16());
        let broken = |error: StreamError| {
            warn!(request_id = request_id.as_deref(), status, "request failed");
            AnthropicError::Stream(error)
        };
        while let Some(event) = stream.try_next().await.map_err(&broken)? {
            if (event.text_delta().is_some() || is_tool_input(&event))
                && let Some(start) = start.take()
            {
                let first_token = start.elapsed();
                histogram!("fi_first_token_seconds", "model" => self.model.clone())
                    .record(first_token);
                record.first_token = Some(first_token);
            }
            // The events that bring the tokens, so that a response that breaks off has them.
            if matches!(
                event,
                BetaMessageStreamEvent::MessageStart(_) | BetaMessageStreamEvent::MessageDelta(_)
            ) && let Some(message) = stream.message_so_far()
            {
                response::announced(record, message, self.cache);
            }
            if let Some(text) = event.text_delta() {
                // Nobody listening is not a reason to stop.
                drop(events.send(Event::Text(text.to_owned())));
            }
            if let Some(piece) = thinking(&event) {
                drop(events.send(Event::Thinking(piece.to_owned())));
            }
        }
        let message = stream.final_message().await.map_err(broken)?;
        response::announced(record, &message, self.cache);
        Ok(message)
    }
}

/// What the user is told and how long the API asks to wait, when sending the request again may
/// help.
fn retryable(error: &AnthropicError) -> Option<(String, Option<Duration>)> {
    let (retryable, asked): (bool, Option<Duration>) =
        if let AnthropicError::Request(ref cause) = *error {
            let asked = if let CallError::Api(ref api) = *cause {
                api.retry_after()
            } else {
                None
            };
            (cause.is_retryable(), asked)
        } else if let AnthropicError::Stream(ref cause) = *error {
            let asked = if let StreamError::Event(ref event) = *cause {
                event.retry_after()
            } else {
                None
            };
            (cause.is_retryable(), asked)
        } else {
            return None;
        };
    if !retryable {
        return None;
    }
    let reason: Vec<String> =
        iter::successors(Some::<&dyn Error>(error), |error| (*error).source())
            .map(ToString::to_string)
            .collect();
    Some((reason.join(": "), asked))
}

/// `wait` in minutes, rounded up, such as `3 h 12 min`.
fn spelled(wait: Duration) -> String {
    let minutes = wait.as_secs().div_ceil(60);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

/// The piece of readable thinking the event brings, if it brings one.
fn thinking(event: &BetaMessageStreamEvent) -> Option<&str> {
    if let BetaMessageStreamEvent::ContentBlockDelta(ref event) = *event
        && let BetaContentBlockDelta::Thinking(ref delta) = event.delta
        && !delta.thinking.is_empty()
    {
        Some(&delta.thinking)
    } else {
        None
    }
}

/// Whether the event brings a piece of the input of a tool.
fn is_tool_input(event: &BetaMessageStreamEvent) -> bool {
    if let BetaMessageStreamEvent::ContentBlockDelta(ref event) = *event {
        matches!(event.delta, BetaContentBlockDelta::InputJson(_))
    } else {
        false
    }
}
