// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Signing in: the authorization code flow with PKCE, as pi does it.

use std::pin::pin;

use anthropic::credentials::TokenRequest;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use url::{Url, form_urlencoded::Serializer};

use crate::login::{CLIENT_ID, Login, LoginError, callback, request_tokens};

const AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
/// Where the browser of this machine is sent back to, unless the port is taken.
pub(super) const CALLBACK_PORT: u16 = 53692;
/// The page of Claude that shows the code to copy.
const CODE_REDIRECT: &str = "https://platform.claude.com/oauth/code/callback";
const SCOPES: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code \
    user:mcp_servers user:file_upload";

/// How the code of a sign-in comes back.
#[derive(Clone, Copy, Debug)]
pub enum Method {
    /// From a browser on this machine, or in a redirect URL that the user pastes.
    Browser,
    /// Copied from a page of Claude, for a machine without a browser.
    Code,
}

impl Login {
    /// Signs in and stores the login. `ask` shows the URL and returns what the user pasted, or
    /// `None` when nothing can be pasted.
    ///
    /// # Errors
    ///
    /// When the sign-in does not bring a code, the code is not taken, or the login cannot be
    /// written.
    pub async fn sign_in<F, A>(&self, method: Method, ask: F) -> Result<(), LoginError>
    where
        F: FnOnce(String) -> A,
        A: Future<Output = Option<String>>,
    {
        let builder = anthropic::Client::builder();
        self.sign_in_with(builder, CALLBACK_PORT, method, ask).await
    }

    /// The same with the client and the port of the caller.
    pub(crate) async fn sign_in_with<F, A>(
        &self,
        builder: anthropic::ClientBuilder,
        port: u16,
        method: Method,
        ask: F,
    ) -> Result<(), LoginError>
    where
        F: FnOnce(String) -> A,
        A: Future<Output = Option<String>>,
    {
        let client = builder.build().map_err(LoginError::Client)?;
        let (verifier, challenge) = pkce()?;
        // As pi does, the verifier is the `state` too.
        let (code, redirect_uri) = match method {
            Method::Browser => {
                let listener = callback::listen(port).await?;
                let port = listener.local_addr().map_err(LoginError::Listen)?.port();
                let redirect_uri = format!("http://localhost:{port}{}", callback::PATH);
                let pasted = ask(authorize_url(&redirect_uri, &challenge, &verifier));
                let code = browser_code(listener, &verifier, pasted).await?;
                (code, redirect_uri)
            }
            Method::Code => {
                let url = authorize_url(CODE_REDIRECT, &challenge, &verifier);
                let pasted = ask(url).await.ok_or(LoginError::NothingPasted)?;
                (pasted_code(&pasted, &verifier)?, CODE_REDIRECT.to_owned())
            }
        };
        let body = json!({
            "grant_type": "authorization_code",
            "client_id": CLIENT_ID,
            "code": code,
            "state": verifier,
            "redirect_uri": redirect_uri,
            "code_verifier": verifier,
        });
        // The client of a token request shows no body in its errors.
        let tokens = request_tokens(TokenRequest::new(&client).client(), &body).await?;
        self.lock().await?.put(&tokens)
    }
}

/// A PKCE verifier and its challenge.
fn pkce() -> Result<(String, String), LoginError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(LoginError::Random)?;
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    Ok((verifier, challenge))
}

/// The page where the user allows the sign-in.
fn authorize_url(redirect_uri: &str, challenge: &str, state: &str) -> String {
    let query = Serializer::new(String::new())
        .extend_pairs([
            ("code", "true"),
            ("client_id", CLIENT_ID),
            ("response_type", "code"),
            ("redirect_uri", redirect_uri),
            ("scope", SCOPES),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("state", state),
        ])
        .finish();
    format!("{AUTHORIZE_URL}?{query}")
}

/// The code of the callback or of a pasted redirect URL, whichever comes first.
async fn browser_code(
    listener: TcpListener,
    state: &str,
    pasted: impl Future<Output = Option<String>>,
) -> Result<String, LoginError> {
    let mut callback = pin!(async {
        let query = callback::wait(listener, state).await?;
        callback::param(&query, "code").ok_or(LoginError::NoCode)
    });
    tokio::select! {
        code = &mut callback => code,
        pasted = pasted => match pasted {
            Some(input) => pasted_code(&input, state),
            None => callback.await,
        },
    }
}

/// The code in what was pasted: a redirect URL, `code#state`, a query or the code itself.
fn pasted_code(input: &str, state: &str) -> Result<String, LoginError> {
    let input = input.trim();
    let of_query = |query: &str| {
        (
            callback::param(query, "code"),
            callback::param(query, "state"),
        )
    };
    let (code, pasted_state) = if let Ok(url) = Url::parse(input) {
        of_query(url.query().unwrap_or_default())
    } else if input.contains('#') {
        let mut pieces = input.split('#').map(str::to_owned);
        (pieces.next(), pieces.next())
    } else if input.contains("code=") {
        of_query(input.strip_prefix('?').unwrap_or(input))
    } else {
        (Some(input.to_owned()), None)
    };
    if pasted_state.is_some_and(|pasted| !pasted.is_empty() && pasted != state) {
        return Err(LoginError::State);
    }
    code.filter(|code| !code.is_empty())
        .ok_or(LoginError::NoCode)
}
