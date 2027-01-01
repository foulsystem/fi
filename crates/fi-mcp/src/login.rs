// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The logins to remote servers, each kept in a file of its own. OAuth itself is `rmcp`'s.

use std::{
    error::Error,
    fmt,
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use async_trait::async_trait;
use http::Uri;
use reqwest::Url;
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationMetadataSource, AuthorizationRequest,
    AuthorizationSession, CredentialRefreshGuard, CredentialStore, OAuthClientConfig,
    StoredCredentials,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tempfile::NamedTempFile;
use tokio::task;

use crate::{
    Name,
    servers::{request, short},
};

/// What an authorization server knows fi by.
#[derive(Debug, Clone, Copy)]
pub struct App {
    /// The URL of the document that describes fi, which is its `client_id` where the server takes
    /// such a URL.
    pub document: &'static str,
    /// Where the browser is sent back to, which the document names.
    pub redirect: &'static str,
}

/// A client that an authorization server knows.
pub(crate) struct Registered {
    pub(crate) id: String,
    pub(crate) secret: Option<String>,
}

/// Why a login did not happen.
#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    /// The user described no such server.
    #[error("there is no server {0:?}")]
    NoServer(String),
    /// The server is a program.
    #[error("{0} is a local server: it has no login")]
    Local(Name),
    /// The login would never be sent.
    #[error("{0} has its `Authorization` in `headers`: remove it to log in")]
    Headers(Name),
    /// The server publishes nothing about a login, and asks for none.
    #[error("{0} asks for no login")]
    NotAsked(Name),
    /// The authorization server registers no client by itself.
    #[error(
        "the authorization server of {name} only takes clients it knows: register fi there, with \
         the redirect URL {redirect}, and give {name} the `client_id` you get"
    )]
    Unregistered {
        /// The server.
        name: Name,
        /// The redirect of [`App`].
        redirect: &'static str,
    },
    /// Anything that went wrong on the way.
    #[error("cannot log in to {name}: {why}")]
    Failed {
        /// The server.
        name: Name,
        /// What it, or its authorization server, said.
        why: String,
    },
    /// The file of the login cannot be used.
    #[error(transparent)]
    File(#[from] FileError),
}

/// Why the file of a login cannot be used. What it holds is never shown.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// It cannot be read.
    #[error("cannot read {path}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// It is not one.
    #[error("{path} is not a login: remove it with `fi mcp logout`")]
    Parse {
        /// The file.
        path: PathBuf,
    },
    /// It cannot be written or removed.
    #[error("cannot write {path}")]
    Write {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// Another process cannot be waited for.
    #[error("cannot lock {path}")]
    Lock {
        /// The lock.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
}

impl From<FileError> for AuthError {
    fn from(error: FileError) -> Self {
        let cause = error.source().map(|cause| format!(": {cause}"));
        Self::CredentialStoreError(format!("{error}{}", cause.unwrap_or_default()))
    }
}

/// A login that waits for the user.
pub struct Login {
    name: Name,
    session: AuthorizationSession,
    store: Store,
}

impl fmt::Debug for Login {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Login")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Login {
    /// Finds the authorization server of the server at `url`, which answered `challenge` to a
    /// request without a login, and registers fi there, unless it knows fi as `client`. Asks for
    /// `scopes` and those of the last login, or for what the server wants when there are none.
    pub(crate) async fn start(
        name: &Name,
        mut store: Store,
        challenge: Option<String>,
        client: Option<Registered>,
        scopes: &[String],
        app: App,
    ) -> Result<Self, LoginError> {
        let failed = |error: AuthError| LoginError::Failed {
            name: name.clone(),
            why: said(&error, name),
        };
        let mut manager = AuthorizationManager::new(store.url.as_str())
            .await
            .map_err(failed)?;
        let found = manager
            .resolve_metadata_from_challenge(challenge.as_deref())
            .await
            .map_err(failed)?;
        if challenge.is_none()
            && found.source == AuthorizationMetadataSource::LegacyEndpointFallback
        {
            return Err(LoginError::NotAsked(name.clone()));
        }
        let fields = &found.metadata.additional_fields;
        let takes_document =
            fields.get("client_id_metadata_document_supported") == Some(&Json::Bool(true));
        let registers = found.metadata.registration_endpoint.is_some();
        manager.set_metadata(found.metadata);

        let mut asked = Vec::new();
        if !scopes.is_empty() {
            let last = store
                .read()?
                .map(|stored| stored.credentials.granted_scopes);
            asked = last.unwrap_or_default();
        }
        if asked.is_empty() {
            asked = manager.select_initial_scopes(&[]).await;
        }
        for scope in scopes {
            if !asked.contains(scope) {
                asked.push(scope.clone());
            }
        }

        let request = AuthorizationRequest::new(app.redirect)
            .with_initial_scope_selection()
            .with_scopes(asked.iter().cloned());
        let client = match client {
            Some(client) => Some(client),
            None if takes_document => None,
            None if registers => {
                let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
                let config = manager
                    .register_client("fi", app.redirect, &asked)
                    .await
                    .map_err(failed)?;
                // Nobody else knows it, and a refresh in another process needs it.
                store.secret.clone_from(&config.client_secret);
                Some(Registered {
                    id: config.client_id,
                    secret: config.client_secret,
                })
            }
            None => {
                return Err(LoginError::Unregistered {
                    name: name.clone(),
                    redirect: app.redirect,
                });
            }
        };
        let request = match client {
            Some(Registered { id, secret }) => {
                let request = request.with_preregistered_client(id);
                match secret {
                    Some(secret) => request.with_client_secret(secret),
                    None => request,
                }
            }
            None => request.with_client_metadata_url(app.document),
        };
        manager.set_credential_store(store.clone());
        let session = AuthorizationSession::new(manager, request)
            .await
            .map_err(|(_, error)| failed(error))?;
        Ok(Self {
            name: name.clone(),
            session,
            store,
        })
    }

    /// The page where the user allows the login.
    #[must_use]
    pub fn url(&self) -> &str {
        self.session.get_authorization_url()
    }

    /// What the browser comes back with, for who waits for it to tell it from another one.
    #[must_use]
    pub fn state(&self) -> String {
        let url = Url::parse(self.url()).ok();
        url.and_then(|url| {
            let mut pairs = url.query_pairs();
            pairs
                .find(|pair| pair.0 == "state")
                .map(|pair| pair.1.into_owned())
        })
        .unwrap_or_default()
    }

    /// Ends the login with `redirect`, the URL that the browser was sent back to, and keeps it.
    ///
    /// # Errors
    ///
    /// When the URL is not that of this login, its code is not taken, or the login cannot be written.
    pub async fn finish(self, redirect: &str) -> Result<(), LoginError> {
        // A refresh of the login before this one would replace it.
        let lock = self.store.lock().await?;
        let done = self.session.handle_callback_url(redirect.trim()).await;
        drop(lock);
        match done {
            Ok(_) => Ok(()),
            Err(error) => Err(LoginError::Failed {
                why: said(&error, &self.name),
                name: self.name,
            }),
        }
    }
}

/// Forgets the login to `name` kept in `logins`. Returns whether there was one. The server is not told.
///
/// # Errors
///
/// When it cannot be removed.
pub fn logout(logins: &Path, name: &Name) -> Result<bool, LoginError> {
    let path = path(logins, name);
    if !path.exists() {
        return Ok(false);
    }
    // A refresh would write it again.
    let _lock = lock(&path)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(FileError::Write { path, source }.into()),
    }
}

/// Where the login to one server is kept.
#[derive(Clone)]
pub(crate) struct Store {
    path: PathBuf,
    /// The server, which alone gets the login.
    url: String,
    /// The secret that came with the registration of fi.
    secret: Option<String>,
}

/// The file. No `Debug`, so that no token is shown.
#[derive(Serialize, Deserialize)]
struct Stored {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    credentials: StoredCredentials,
}

impl Store {
    pub(crate) fn new(logins: &Path, name: &Name, url: &Uri) -> Self {
        Self {
            path: path(logins, name),
            url: url.to_string(),
            secret: None,
        }
    }

    /// What the authorization server knows the kept login by.
    pub(crate) fn client_id(&self) -> Option<String> {
        let stored = self.read().ok().flatten()?;
        Some(stored.credentials.client_id)
    }

    /// Gives every request the kept login. None when there is none for this URL.
    ///
    /// # Errors
    ///
    /// [`AuthError::AuthorizationRequired`] when the login is not for the authorization server that the
    /// server has now, or for another client than `client`.
    pub(crate) async fn manager(
        mut self,
        client: Option<Registered>,
    ) -> Result<Option<AuthorizationManager>, AuthError> {
        let Some(stored) = self.read()? else {
            return Ok(None);
        };
        let id = stored.credentials.client_id;
        if client.as_ref().is_some_and(|client| client.id != id) {
            return Err(AuthError::AuthorizationRequired);
        }
        self.secret.clone_from(&stored.client_secret);
        let secret = client
            .and_then(|client| client.secret)
            .or(stored.client_secret);
        let mut manager = AuthorizationManager::new(self.url.as_str()).await?;
        let url = self.url.clone();
        manager.set_credential_store(self);
        if !manager.initialize_from_store().await? {
            return Err(AuthError::AuthorizationRequired);
        }
        if let Some(secret) = secret {
            // It configured the client without one. A refresh sends no redirect, so any URL will do.
            manager.configure_client(OAuthClientConfig::new(id, url).with_client_secret(secret))?;
        }
        Ok(Some(manager))
    }

    fn read(&self) -> Result<Option<Stored>, FileError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(FileError::Read {
                    path: self.path.clone(),
                    source,
                });
            }
        };
        // Without the error of the parser, which may quote a token.
        let stored: Stored = serde_json::from_str(&text).map_err(|_error| FileError::Parse {
            path: self.path.clone(),
        })?;
        Ok(Some(stored).filter(|stored| stored.url == self.url))
    }

    /// Replaces the file, so that a reader sees the old one or the new one.
    fn write(&self, credentials: StoredCredentials) -> Result<(), FileError> {
        let stored = Stored {
            url: self.url.clone(),
            client_secret: self.secret.clone(),
            credentials,
        };
        let write = || {
            // The lock is there, so its directory is too.
            let directory = self.path.parent().unwrap_or(Path::new("."));
            // Only its owner can read it.
            let mut file = NamedTempFile::new_in(directory)?;
            serde_json::to_writer_pretty(&mut file, &stored)?;
            // On the disk before the rename: a refresh token may work once only.
            file.as_file().sync_all()?;
            file.persist(&self.path)?;
            Ok(())
        };
        write().map_err(|source| FileError::Write {
            path: self.path.clone(),
            source,
        })
    }

    /// Waits for the lock off the thread of the runtime.
    async fn lock(&self) -> Result<File, FileError> {
        let path = self.path.clone();
        let locked = task::spawn_blocking(move || lock(&path)).await;
        locked.unwrap_or_else(|error| {
            Err(FileError::Lock {
                path: self.path.clone(),
                source: io::Error::other(error),
            })
        })
    }
}

fn path(logins: &Path, name: &Name) -> PathBuf {
    logins.join(format!("{name}.json"))
}

/// Waits until no other process changes the login at `path`. Creates the directory.
fn lock(path: &Path) -> Result<File, FileError> {
    let path = path.with_extension("lock");
    let open = || {
        let directory = path.parent().unwrap_or(Path::new("."));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)?;
        file.lock()?;
        Ok(file)
    };
    open().map_err(|source| FileError::Lock {
        path: path.clone(),
        source,
    })
}

#[async_trait]
impl CredentialStore for Store {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        Ok(self.read()?.map(|stored| stored.credentials))
    }

    /// Called with the lock held: by a refresh, and by [`Login::finish`].
    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        // Without tokens, it is what `rmcp` leaves of a login to another authorization server. As
        // in `clear`, the file stays as it is.
        if credentials.token_response.is_some() {
            self.write(credentials)?;
        }
        Ok(())
    }

    /// Nothing: `rmcp` clears a login to another authorization server, without the lock. fi does not
    /// use it, and the next login replaces it.
    async fn clear(&self) -> Result<(), AuthError> {
        Ok(())
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        Ok(Some(CredentialRefreshGuard::new(self.lock().await?)))
    }
}

/// What `error` says of the login to `name`, without the path and the query of a URL, which can hold
/// a secret.
#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "every other error says what it is"
)]
pub(crate) fn said(error: &AuthError, name: &Name) -> String {
    let said = match *error {
        AuthError::AuthorizationRequired | AuthError::TokenRefreshRejected(_) => needed(name),
        AuthError::DiscoveryRequestFailed { ref source, .. } => {
            let why = origins(&request(&**source).join(": "));
            format!("cannot ask how to log in: {why}")
        }
        AuthError::HttpError(ref error) => request(error).join(": "),
        ref error => origins(&error.to_string()),
    };
    short(&said)
}

/// What a server without a login says.
pub(crate) fn needed(name: &Name) -> String {
    format!("it needs a login: fi mcp login {name}")
}

/// `text` with only the origin of each URL in it.
fn origins(text: &str) -> String {
    let mut rest = text;
    let mut shown = String::new();
    while let Some((before, after)) = rest.split_once("://") {
        shown.push_str(before);
        shown.push_str("://");
        let end = after.find(char::is_whitespace).unwrap_or(after.len());
        let (url, left) = after.split_at(end);
        let host = url.find(['/', '?', '#']).unwrap_or(url.len());
        let (host, path) = url.split_at(host);
        // What comes before `@` is a name and a password.
        shown.push_str(host.rsplit('@').next().unwrap_or_default());
        if !path.is_empty() {
            shown.push_str("/…");
        }
        rest = left;
    }
    shown.push_str(rest);
    shown
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_origin_of_a_url_is_shown() {
        for (text, shown) in [
            ("no URL", "no URL"),
            ("at https://a.b", "at https://a.b"),
            (
                "'http://u:p@a:1/x?k=s', https://b?k and",
                "'http://a:1/… https://b/… and",
            ),
        ] {
            assert_eq!(super::origins(text), shown);
        }
    }
}
