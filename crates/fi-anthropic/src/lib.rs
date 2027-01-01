// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Claude, through the Messages API. The modules follow the endpoints of its reference.

mod claude_code;
mod login;
mod messages;
mod models;
#[cfg(test)]
mod tests;

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use fi_core::Entry;
use serde::Deserialize;

pub use crate::login::{Callback, Login, LoginError, Method};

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

impl CacheLifetime {
    /// The same, as a time.
    #[must_use]
    pub fn duration(self) -> Duration {
        match self {
            Self::OneHour => Duration::from_hours(1),
            Self::FiveMinutes => Duration::from_mins(5),
        }
    }

    /// How long after a request [`Anthropic::refresh`] is worth its price, just before the cache is
    /// lost. Never for the hour, which outlasts nearly every pause.
    #[must_use]
    pub fn refresh_after(self) -> Option<Duration> {
        match self {
            Self::OneHour => None,
            Self::FiveMinutes => Some(Duration::from_secs(285)),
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
    /// The environment holds no key, token or profile.
    #[error(
        "no API credential: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, or sign in with `ant auth login`"
    )]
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
    /// Whether requests ask for fast mode. A refusal turns it off while a prompt is answered,
    /// also for the copies made since [`Anthropic::set_fast`].
    fast: Arc<AtomicBool>,
}

impl Anthropic {
    /// Uses the key and the settings the SDK reads from the environment.
    ///
    /// # Errors
    ///
    /// When there is no key, or a setting is invalid.
    pub fn from_env(model: impl Into<String>) -> Result<Self, AnthropicError> {
        let client = anthropic::Client::from_env().map_err(AnthropicError::Client)?;
        // The profile of `ant auth login` gives the client no key the SDK shows.
        let profile = anthropic::credentials::profiles::ConfigDir::from_env()
            .is_ok_and(|dir| is_profile(&dir, std::env::var("ANTHROPIC_PROFILE").ok()));
        if profile {
            Ok(Self::new(client, model))
        } else {
            Self::keyed(client, model)
        }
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
            fast: Arc::default(),
        }
    }

    /// Keeps the conversation in the prompt cache for `lifetime` instead of one hour. The tools and
    /// the system prompt, which other sessions share, stay for one hour.
    #[must_use]
    pub fn with_cache(mut self, lifetime: CacheLifetime) -> Self {
        self.cache = lifetime;
        self
    }

    /// How long the conversation is kept in the prompt cache.
    #[must_use]
    pub fn cache(&self) -> CacheLifetime {
        self.cache
    }

    /// The model the next requests ask for.
    pub fn set_model(&mut self, model: impl Into<String>) {
        self.model = model.into();
    }

    /// Whether the next requests ask for fast mode, until the API refuses it. Not at first. The
    /// model must have it: see [`fi_core::Price::fast_times`].
    pub fn set_fast(&mut self, fast: bool) {
        self.fast = Arc::new(AtomicBool::new(fast));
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
            .middleware(claude_code::sealing())
            .build()
            .map_err(AnthropicError::Client)?;
        Ok(Self {
            credential: Credential::Login,
            ..Self::new(client, model)
        })
    }
}

/// Whether `dir` holds the profile `name`, or the active one when `name` is missing or blank.
/// The SDK says no more than that about what `ant auth login` left.
fn is_profile(dir: &anthropic::credentials::profiles::ConfigDir, name: Option<String>) -> bool {
    match name
        .filter(|name| !name.trim().is_empty())
        .map_or_else(|| dir.active_profile(), Ok)
    {
        Ok(name) => dir.load(&name).is_ok(),
        Err(_) => false,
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

/// `wait` in minutes, rounded up, such as `3 h 12 min`.
fn spelled(wait: Duration) -> String {
    let minutes = wait.as_secs().div_ceil(60);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}
