// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A Claude subscription login, kept in `auth.json`.

mod callback;
mod file;
mod sign_in;
#[cfg(test)]
pub(crate) mod tests;

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anthropic::{
    CallError,
    credentials::{AccessToken, Credentials, TokenRequest},
    transport::BoxError,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{Instrument as _, field, info_span};

use crate::login::file::{Locked, Tokens};
pub use crate::login::{callback::Callback, sign_in::Method};

const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
/// The public client of Claude Code.
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// How long the token endpoint may take.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long before its expiry a token is replaced, in milliseconds.
const EARLY: u64 = 5 * 60 * 1000;

/// Why the login could not be used.
#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    /// The directory of the login could not be created.
    #[error("cannot create the directory {path}")]
    Directory {
        /// The directory.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The lock that guards the login could not be taken.
    #[error("cannot lock {path}")]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The file of the logins could not be read.
    #[error("cannot read {path}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The file of the logins could not be written.
    #[error("cannot write {path}")]
    Write {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The file of the logins is not one. The error of the parser is left out: it may repeat a
    /// token.
    #[error("cannot parse {path} at line {line}, column {column}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// Where.
        line: usize,
        /// Where.
        column: usize,
    },
    /// The entry of fi is not a login.
    #[error("the anthropic entry of {path} is not a login of a subscription")]
    Entry {
        /// The file.
        path: PathBuf,
    },
    /// The login could not be written as JSON.
    #[error("cannot encode the login as JSON")]
    Encode(#[source] serde_json::Error),
    /// There is no login.
    #[error("not logged in: run fi login")]
    NotLoggedIn,
    /// The token endpoint does not take what it was given.
    #[error("Claude refused the login: run fi login to sign in again")]
    Refused(#[source] CallError),
    /// The token request failed.
    #[error("the token request failed")]
    Token(#[source] CallError),
    /// The wait for the lock did not end.
    #[error("cannot wait for the lock of the login")]
    Wait(#[source] tokio::task::JoinError),
    /// The client of the token endpoint could not be created.
    #[error("cannot create the client of the token endpoint")]
    Client(#[source] anthropic::ConfigError),
    /// The system gave no random bytes.
    #[error("cannot get random bytes")]
    Random(#[source] getrandom::Error),
    /// No port of this machine could be listened on.
    #[error("cannot listen for the callback of the sign-in")]
    Listen(#[source] io::Error),
    /// The one port that a callback may use is taken.
    #[error("cannot listen on port {port} of this machine, which the login needs", port = sign_in::CALLBACK_PORT)]
    Port(#[source] io::Error),
    /// The server of the callback stopped.
    #[error("cannot accept the callback of the sign-in")]
    Serve(#[source] io::Error),
    /// The page of the sign-in came back with an error.
    #[error("the sign-in was refused: {0}")]
    Denied(String),
    /// What was pasted belongs to another sign-in.
    #[error("what was pasted has the state of another sign-in")]
    State,
    /// What was pasted holds no code.
    #[error("no code in what was pasted")]
    NoCode,
    /// The code had to be pasted and nothing was.
    #[error("nothing was pasted")]
    NothingPasted,
}

/// A Claude subscription login, kept in `auth.json`.
#[derive(Clone, Debug)]
pub struct Login {
    directory: PathBuf,
}

impl Login {
    /// The login kept in `directory`, whether there is one or not.
    #[must_use]
    pub fn at(directory: &Path) -> Self {
        Self {
            directory: directory.to_owned(),
        }
    }

    /// Whether there is a login.
    ///
    /// # Errors
    ///
    /// When `auth.json` cannot be read, or holds something else than a login.
    pub fn is_stored(&self) -> Result<bool, LoginError> {
        Ok(file::tokens(&self.directory)?.is_some())
    }

    /// Removes the login. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// When `auth.json` cannot be read or written.
    pub fn forget(&self) -> Result<bool, LoginError> {
        // Looked at first, so that nothing is created when there is nothing to remove.
        if !file::has_entry(&self.directory)? {
            return Ok(false);
        }
        Locked::new(&self.directory)?.remove()
    }

    /// Takes the lock, off the thread of the runtime.
    async fn lock(&self) -> Result<Locked, LoginError> {
        let directory = self.directory.clone();
        tokio::task::spawn_blocking(move || Locked::new(&directory))
            .await
            .map_err(LoginError::Wait)?
    }

    /// The access token to send: the stored one, or a new one when that has expired or was
    /// `refused`.
    async fn access(
        &self,
        client: &anthropic::Client,
        refused: Option<&str>,
    ) -> Result<AccessToken, LoginError> {
        let usable =
            |tokens: &Tokens| tokens.expires > now() && refused != Some(tokens.access.as_str());
        let stored = file::tokens(&self.directory)?.ok_or(LoginError::NotLoggedIn)?;
        if usable(&stored) {
            return Ok(bearer(stored));
        }
        let locked = self.lock().await?;
        // Another process may have refreshed it while this one waited.
        let stored = locked.tokens()?.ok_or(LoginError::NotLoggedIn)?;
        if usable(&stored) {
            return Ok(bearer(stored));
        }
        let body = json!({
            "grant_type": "refresh_token",
            "client_id": CLIENT_ID,
            "refresh_token": stored.refresh,
        });
        let span = info_span!("login_refresh", failed = field::Empty);
        let refresh = async {
            let fresh = request_tokens(client, &body).await?;
            // The old refresh token is used up: no `await` from here to the write.
            locked.put(&fresh)?;
            Ok::<Tokens, LoginError>(fresh)
        };
        let refreshed = refresh.instrument(span.clone()).await;
        span.record("failed", refreshed.is_err());
        Ok(bearer(refreshed?))
    }
}

impl Credentials for Login {
    async fn token(&self, request: TokenRequest) -> Result<AccessToken, BoxError> {
        let refused = request.refused().map(AccessToken::value);
        Ok(self.access(request.client(), refused).await?)
    }
}

/// Asks the token endpoint for tokens. Once: what it takes in works once.
async fn request_tokens(client: &anthropic::Client, body: &Value) -> Result<Tokens, LoginError> {
    #[derive(Deserialize)]
    struct Answer {
        access_token: String,
        refresh_token: String,
        expires_in: u64,
    }
    let answer: Answer = client
        .post(TOKEN_URL)
        .json_body(body)
        .max_retries(0)
        .timeout(TOKEN_TIMEOUT)
        .await
        .map_err(|error| {
            if let CallError::Api(ref api) = error
                && matches!(api.status().as_u16(), 400 | 401)
            {
                LoginError::Refused(error)
            } else {
                LoginError::Token(error)
            }
        })?;
    let lifetime = answer.expires_in.saturating_mul(1000);
    Ok(Tokens {
        refresh: answer.refresh_token,
        access: answer.access_token,
        expires: now().saturating_add(lifetime).saturating_sub(EARLY),
    })
}

/// Milliseconds since 1970.
fn now() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// The token as the SDK takes it, which asks again shortly before the expiry.
fn bearer(tokens: Tokens) -> AccessToken {
    AccessToken::new(tokens.access).expires_at(UNIX_EPOCH + Duration::from_millis(tokens.expires))
}
