//! Claude, through the Messages API.

mod request;
mod response;
#[cfg(test)]
mod tests;

use fi_core::{Event, Events, Provider, ProviderId, Request, Turn};

/// The model asked when none is chosen.
pub const DEFAULT_MODEL: &str = "claude-opus-5-6";

/// Names the format of `native`: a response of the Messages API.
const ID: &str = "anthropic";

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
        }
    }
}

impl Provider for Anthropic {
    type Error = AnthropicError;

    fn id(&self) -> ProviderId {
        ProviderId::new(ID)
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn turn(&self, request: Request<'_>, events: &Events) -> Result<Turn, AnthropicError> {
        let params = request::params(&self.model, request)?;
        let mut stream = self
            .client
            .beta()
            .messages()
            .create_stream(params)
            .accumulate()
            .await
            .map_err(AnthropicError::Request)?;
        while let Some(event) = stream.try_next().await.map_err(AnthropicError::Stream)? {
            if let Some(text) = event.text_delta() {
                // Nobody listening is not a reason to stop.
                drop(events.send(Event::Text(text.to_owned())));
            }
        }
        let message = stream
            .final_message()
            .await
            .map_err(AnthropicError::Stream)?;
        response::turn(&message, events)
    }
}
