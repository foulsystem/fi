//! Claude, through the Messages API.

mod claude_code;
mod login;
mod request;
mod response;
#[cfg(test)]
mod tests;

use std::time::Instant;

use anthropic::types::beta::messages::{BetaContentBlockDelta, BetaMessageStreamEvent};
use fi_core::{Event, Events, Provider, ProviderId, Request, ToolSpec, Turn};
use metrics::histogram;
use serde::Deserialize;
use tracing::{info, warn};

pub use crate::login::{Login, LoginError, Method};

/// The model asked when none is chosen.
pub const DEFAULT_MODEL: &str = "claude-opus-5-6";

/// The provider with a key. It names the format of `native`: a response of the Messages API.
const ID: &str = "anthropic";
/// The provider with a subscription. `native` is not sent back across the two.
const LOGIN_ID: &str = "anthropic-login";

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
#[derive(Debug)]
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

impl Provider for Anthropic {
    type Error = AnthropicError;

    fn id(&self) -> ProviderId {
        ProviderId::new(self.credential.id())
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn turn(&self, request: Request<'_>, events: &Events) -> Result<Turn, AnthropicError> {
        let params = request::params(self.credential, &self.model, request)?
            .cache_control(request::cache_control(self.cache));
        let mut call = self.client.beta().messages().create_stream(params);
        // The tools whose names the request changes.
        let renamed: &[ToolSpec] = match self.credential {
            Credential::Key => &[],
            Credential::Login => {
                for (name, value) in claude_code::headers(request.preamble.session) {
                    call = call.header(name, value);
                }
                request.preamble.tools
            }
        };
        let mut start: Option<Instant> = Some(Instant::now());
        let mut stream = call.accumulate().await.map_err(|error| {
            let status: Option<u16> = error.status().map(|status| status.as_u16());
            // Never the text of an error: the API may quote the request in it.
            warn!(request_id = error.request_id(), status, "request failed");
            AnthropicError::Request(error)
        })?;
        info!(request_id = stream.request_id(), "response");
        while let Some(event) = stream.try_next().await.map_err(AnthropicError::Stream)? {
            if (event.text_delta().is_some() || is_tool_input(&event))
                && let Some(start) = start.take()
            {
                histogram!("fi_first_token_seconds", "model" => self.model.clone())
                    .record(start.elapsed());
            }
            if let Some(text) = event.text_delta() {
                // Nobody listening is not a reason to stop.
                drop(events.send(Event::Text(text.to_owned())));
            }
        }
        let message = stream
            .final_message()
            .await
            .map_err(AnthropicError::Stream)?;
        response::turn(&message, events, renamed)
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
