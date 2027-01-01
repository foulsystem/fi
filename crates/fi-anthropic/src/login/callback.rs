// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The callback of a sign-in: a server that the browser of this machine is sent back to.

use std::{
    convert::Infallible,
    future,
    net::Ipv4Addr,
    sync::{Arc, OnceLock},
};

use http_body_util::Full;
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{CONTENT_TYPE, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
};
use url::form_urlencoded;

use crate::login::LoginError;

/// The only path that is answered.
pub(super) const PATH: &str = "/callback";

/// How a callback ends the sign-in: with a query that has a code, or with why it was refused.
type Outcome = Result<String, String>;

/// Where the browser of this machine is sent back to, unless the port is taken.
pub(super) const PORT: u16 = 53692;

/// The callback of a login to something else than Claude.
#[derive(Debug)]
pub struct Callback(TcpListener);

impl Callback {
    /// The URL to send the browser back to.
    pub const REDIRECT: &str = "http://localhost:53692/callback";

    /// Listens on the port of [`Callback::REDIRECT`] only: an authorization server may know fi by
    /// that URL.
    ///
    /// # Errors
    ///
    /// When the port is taken.
    pub async fn listen() -> Result<Self, LoginError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)).await;
        listener.map(Self).map_err(LoginError::Port)
    }

    /// Waits until the browser comes back with `state`, and returns the URL it was sent to.
    ///
    /// # Errors
    ///
    /// When the login was refused.
    pub async fn wait(self, state: &str) -> Result<String, LoginError> {
        let query = wait(self.0, state).await?;
        Ok(format!("{}?{query}", Self::REDIRECT))
    }
}

/// Listens on `port` of this machine, or on a free one when that is taken.
pub(super) async fn listen(port: u16) -> Result<TcpListener, LoginError> {
    if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
        return Ok(listener);
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(LoginError::Listen)
}

/// Answers on `listener` until a callback with `state` brings a code, and returns its query, or an
/// error.
pub(super) async fn wait(listener: TcpListener, state: &str) -> Result<String, LoginError> {
    let state: Arc<str> = state.into();
    // At once: a browser may open a connection that it sends nothing on.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted.map_err(LoginError::Serve)?;
                connections.spawn(serve(stream, Arc::clone(&state)));
            }
            Some(served) = connections.join_next() => {
                if let Ok(Some(outcome)) = served {
                    return outcome.map_err(LoginError::Denied);
                }
            }
        }
    }
}

/// Answers one connection. Returns how the sign-in ends, when its request ends it.
async fn serve(stream: TcpStream, state: Arc<str>) -> Option<Outcome> {
    let ended = OnceLock::new();
    let service = service_fn(|request: Request<Incoming>| {
        let (status, text, outcome) = judge(&request, &state);
        if let Some(outcome) = outcome {
            // One request for each connection, so nothing is set yet.
            drop(ended.set(outcome));
        }
        future::ready(Ok::<_, Infallible>(page(status, text)))
    });
    let served = http1::Builder::new()
        .keep_alive(false)
        .serve_connection(TokioIo::new(stream), service)
        .await;
    // A connection that breaks off does not undo what it brought.
    drop(served);
    ended.into_inner()
}

/// The status and the text of the answer, and what the request ends.
fn judge(request: &Request<Incoming>, state: &str) -> (StatusCode, &'static str, Option<Outcome>) {
    if request.method() != Method::GET || request.uri().path() != PATH {
        return (StatusCode::NOT_FOUND, "Not found.", None);
    }
    let query = request.uri().query().unwrap_or_default();
    if param(query, "state").as_deref() != Some(state) {
        return (
            StatusCode::BAD_REQUEST,
            "Sign-in failed: wrong state.",
            None,
        );
    }
    if let Some(error) = param(query, "error") {
        let why = param(query, "error_description").unwrap_or(error);
        // Shown in a terminal.
        let why = why.replace(char::is_control, " ");
        let text = "Sign-in failed. You can close this window.";
        return (StatusCode::BAD_REQUEST, text, Some(Err(why)));
    }
    match param(query, "code") {
        Some(_) => {
            let text = "fi has the code. You can close this window.";
            (StatusCode::OK, text, Some(Ok(query.to_owned())))
        }
        None => (StatusCode::BAD_REQUEST, "Sign-in failed: no code.", None),
    }
}

/// The value of `name` in a query, unless it is empty.
pub(super) fn param(query: &str, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes())
        .find(|pair| pair.0 == name)
        .map(|pair| pair.1.into_owned())
        .filter(|value| !value.is_empty())
}

/// One line of plain text.
fn page(status: StatusCode, text: &'static str) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from_static(text.as_bytes())));
    *response.status_mut() = status;
    let plain = HeaderValue::from_static("text/plain; charset=utf-8");
    response.headers_mut().insert(CONTENT_TYPE, plain);
    response
}

#[cfg(test)]
mod tests {
    use tokio::{io::AsyncWriteExt as _, net::TcpStream};

    use super::{Callback, Ipv4Addr, PATH, PORT, TcpListener};

    #[tokio::test]
    async fn a_callback_returns_the_whole_url() {
        assert_eq!(Callback::REDIRECT, format!("http://localhost:{PORT}{PATH}"));
        // Any free port: fi may be signing in on this machine.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut browser = TcpStream::connect(address).await.unwrap();
        let query = "code=c&state=s&iss=https%3A%2F%2Fa";
        let request = format!("GET {PATH}?{query} HTTP/1.1\r\nhost: localhost\r\n\r\n");
        browser.write_all(request.as_bytes()).await.unwrap();
        let url = Callback(listener).wait("s").await.unwrap();
        assert_eq!(url, format!("{}?{query}", Callback::REDIRECT));
    }
}
