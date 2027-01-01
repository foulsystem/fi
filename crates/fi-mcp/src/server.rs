// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the user says of a server. Neither an error nor a `Debug` shows a value of it.

use std::{borrow::Borrow, fmt};

use http::{HeaderName, HeaderValue, Uri};

/// Why a server cannot be used as the user described it.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// The name has other characters.
    #[error("{0:?} is not a name for a server: it takes a-z, 0-9 and -")]
    Name(String),
    /// The URL is not one of a server.
    #[error("`url` is not an http or https URL")]
    Url,
    /// HTTP has no such header.
    #[error("{0:?} is not the name of a header")]
    HeaderName(String),
    /// The value of a header has a character that HTTP does not take.
    #[error("the value of the header {0:?} has a character that HTTP does not take")]
    HeaderValue(String),
}

/// The name of a server. Without `_`, `mcp__<server>__<tool>` has one meaning only.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Name(String);

impl Name {
    /// The name `name`.
    ///
    /// # Errors
    ///
    /// When it is empty or has other characters than `a-z`, `0-9` and `-`.
    pub fn new(name: &str) -> Result<Self, ServerError> {
        let fits = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
        if name.is_empty() || !name.bytes().all(fits) {
            return Err(ServerError::Name(name.to_owned()));
        }
        Ok(Self(name.to_owned()))
    }

    /// Its text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Name {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Borrow<str> for Name {
    fn borrow(&self) -> &str {
        &self.0
    }
}

/// A value that may be a secret.
#[derive(Clone, PartialEq, Eq)]
pub enum Value {
    /// The value.
    Literal(String),
    /// The name of the variable of fi that holds it.
    Variable(String),
}

impl fmt::Debug for Value {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Literal(_) => formatter.write_str("Literal"),
            Self::Variable(ref name) => formatter.debug_tuple("Variable").field(name).finish(),
        }
    }
}

/// How the authorization server of a server knows fi, when the user registered it there.
#[derive(Debug, Clone)]
pub struct Client {
    /// Its `client_id`, which is no secret.
    pub id: String,
    /// Its `client_secret`, if it got one.
    pub secret: Option<Value>,
}

/// How to reach a server.
#[derive(Debug, Clone)]
pub struct Server(pub(crate) Kind);

#[derive(Clone)]
pub(crate) enum Kind {
    Local {
        command: String,
        args: Vec<String>,
        env: Vec<(String, Value)>,
    },
    Remote {
        url: Uri,
        headers: Vec<(HeaderName, Value)>,
        client: Option<Client>,
    },
}

impl Server {
    /// A program that speaks over its standard input and output. It gets the variables of commands
    /// and those of `env`.
    #[must_use]
    pub const fn local(command: String, args: Vec<String>, env: Vec<(String, Value)>) -> Self {
        Self(Kind::Local { command, args, env })
    }

    /// A server at `url`, which gets `headers` with every request. A login to it is as `client`, or
    /// fi registers itself.
    ///
    /// # Errors
    ///
    /// When the URL is not one of HTTP, or a header is not valid.
    pub fn remote(
        url: &str,
        headers: Vec<(String, Value)>,
        client: Option<Client>,
    ) -> Result<Self, ServerError> {
        let url: Uri = url
            .parse()
            .ok()
            .filter(|url: &Uri| {
                url.scheme_str()
                    .is_some_and(|scheme| ["http", "https"].contains(&scheme))
                    && url.host().is_some_and(|host| !host.is_empty())
            })
            .ok_or(ServerError::Url)?;
        let headers = headers
            .into_iter()
            .map(|(name, value)| {
                let Ok(header) = HeaderName::from_bytes(name.as_bytes()) else {
                    return Err(ServerError::HeaderName(name));
                };
                if let Value::Literal(ref text) = value
                    && HeaderValue::from_str(text).is_err()
                {
                    return Err(ServerError::HeaderValue(name));
                }
                Ok((header, value))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self(Kind::Remote {
            url,
            headers,
            client,
        }))
    }
}

impl fmt::Debug for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            // An argument can be a secret too.
            Self::Local {
                ref command,
                ref env,
                ..
            } => formatter
                .debug_struct("Local")
                .field("command", command)
                .field("env", env)
                .finish_non_exhaustive(),
            // As can the path and the query of a URL.
            Self::Remote {
                ref url,
                ref headers,
                ref client,
            } => formatter
                .debug_struct("Remote")
                .field("host", &url.host())
                .field("headers", headers)
                .field("client", client)
                .finish_non_exhaustive(),
        }
    }
}
