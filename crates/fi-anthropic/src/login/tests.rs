// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod sign_in;

use std::{
    env,
    error::Error,
    fs, iter,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process,
    time::{SystemTime, UNIX_EPOCH},
};

use anthropic::{
    credentials::{AccessToken, Credentials as _, TokenRequest},
    transport::mock::MockHttpClient,
};
use serde_json::{Value, json};

use super::{Login, LoginError, file::Locked, file::Tokens};

/// Another provider's entry, spaced as no serializer would.
const OTHER: &str = r#"{"type":"api_key",  "key":"other-key"}"#;
/// An expiry far in the future.
pub(crate) const LATER: u64 = 4_000_000_000_000;

/// An `auth.json` with a login.
pub(crate) fn stored(access: &str, expires: u64) -> String {
    json!({"anthropic": {
        "type": "oauth", "refresh": format!("{access}-refresh"), "access": access,
        "expires": expires,
    }})
    .to_string()
}

/// An answer of the token endpoint.
pub(crate) fn granted(access: &str) -> Value {
    json!({"access_token": access, "refresh_token": format!("{access}-refresh"), "expires_in": 3600_i32})
}

/// An error and its sources, as text and as `Debug`.
pub(crate) fn everything(error: &dyn Error) -> String {
    iter::successors(Some(error), |error| (*error).source())
        .flat_map(|error| [error.to_string(), format!("{error:?}")])
        .collect::<Vec<String>>()
        .join("\n")
}

async fn access(
    login: &Login,
    mock: &MockHttpClient,
    refused: Option<&str>,
) -> Result<String, LoginError> {
    let request = TokenRequest::new(&mock.client());
    let token = login.access(request.client(), refused).await?;
    Ok(token.value().to_owned())
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    u64::try_from(since.as_millis()).unwrap()
}

/// A directory that does not exist yet, removed when dropped.
pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    pub(crate) fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("fi-anthropic-{}-{name}", process::id()));
        drop(fs::remove_dir_all(&path));
        Self(path)
    }

    /// Writes `auth.json` as it is.
    pub(crate) fn write(&self, auth: &str) {
        fs::create_dir_all(&self.0).unwrap();
        fs::write(self.0.join("auth.json"), auth).unwrap();
    }

    pub(crate) fn read(&self) -> String {
        fs::read_to_string(self.0.join("auth.json")).unwrap()
    }

    pub(crate) fn entry(&self) -> Value {
        serde_json::from_str::<Value>(&self.read()).unwrap()["anthropic"].take()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn tokens() -> Tokens {
    Tokens {
        refresh: "refresh-1".to_owned(),
        access: "access-1".to_owned(),
        expires: 7,
    }
}

#[test]
fn a_login_is_written_privately_and_forgotten() {
    let scratch = Scratch::new("written");
    let login = Login::at(&scratch.0);
    assert!(!login.is_stored().unwrap());
    assert!(!login.forget().unwrap());
    assert!(!scratch.0.exists());

    Locked::new(&scratch.0).unwrap().put(&tokens()).unwrap();
    assert!(login.is_stored().unwrap());
    assert_eq!(mode(&scratch.0), 0o700);
    assert_eq!(mode(&scratch.0.join("auth.json")), 0o600);
    assert_eq!(mode(&scratch.0.join("auth.lock")), 0o600);
    assert!(!scratch.0.join("auth.json.tmp").exists());
    assert_eq!(
        scratch.entry(),
        json!({"type": "oauth", "refresh": "refresh-1", "access": "access-1", "expires": 7_i32})
    );

    assert!(login.forget().unwrap());
    assert!(!login.is_stored().unwrap());
    assert!(!login.forget().unwrap());
}

#[test]
fn the_entry_of_another_provider_is_kept_as_it_is() {
    let scratch = Scratch::new("other");
    scratch.write(&format!(r#"{{"openai":{OTHER}}}"#));
    // What an interrupted write left, readable by all.
    fs::write(scratch.0.join("auth.json.tmp"), "{").unwrap();
    let login = Login::at(&scratch.0);

    Locked::new(&scratch.0).unwrap().put(&tokens()).unwrap();
    assert!(scratch.read().contains(OTHER));
    assert_eq!(mode(&scratch.0.join("auth.json")), 0o600);

    assert!(login.forget().unwrap());
    assert!(scratch.read().contains(OTHER));
    assert!(!scratch.read().contains("access-1"));
}

#[test]
fn a_file_that_cannot_be_parsed_is_left_alone() {
    let scratch = Scratch::new("unparsable");
    let broken = r#"{"anthropic": {"access": "MARKER"}"#;
    scratch.write(broken);
    let login = Login::at(&scratch.0);
    let errors: [LoginError; 3] = [
        login.is_stored().unwrap_err(),
        login.forget().unwrap_err(),
        Locked::new(&scratch.0).unwrap().put(&tokens()).unwrap_err(),
    ];
    for error in errors {
        assert!(matches!(error, LoginError::Parse { .. }), "{error:?}");
        assert!(error.to_string().contains("auth.json"), "{error}");
        assert!(!format!("{error}{error:?}").contains("MARKER"));
    }
    assert_eq!(scratch.read(), broken);
}

#[tokio::test]
async fn a_token_that_has_not_expired_is_sent_without_a_request() {
    let scratch = Scratch::new("unexpired");
    scratch.write(&stored("access-1", LATER));
    let mock = MockHttpClient::new();
    let token = access(&Login::at(&scratch.0), &mock, None).await.unwrap();
    assert_eq!(token, "access-1");
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn a_refused_token_is_refreshed_unless_another_is_stored() {
    let scratch = Scratch::new("refused");
    scratch.write(&stored("access-1", LATER));
    let login = Login::at(&scratch.0);
    let mock = MockHttpClient::new();
    mock.push_json(200, granted("access-2"));
    let request = TokenRequest::new(&mock.client()).after_refusal(AccessToken::new("access-1"));
    let before = now();
    assert_eq!(login.token(request).await.unwrap().value(), "access-2");

    let sent = mock.last_request();
    assert_eq!(sent.uri, "https://platform.claude.com/v1/oauth/token");
    assert_eq!(sent.header("authorization"), None);
    assert_eq!(sent.header("x-api-key"), None);
    assert_eq!(
        sent.json(),
        json!({
            "grant_type": "refresh_token",
            "client_id": "9d1c250a-e61b-44d9-88ed-5944d1962f5e",
            "refresh_token": "access-1-refresh",
        })
    );
    let entry = scratch.entry();
    assert_eq!(entry["access"], "access-2");
    assert_eq!(entry["refresh"], "access-2-refresh");
    // One hour, less the five minutes.
    let expires = entry["expires"].as_u64().unwrap();
    assert!((before + 3_300_000..=now() + 3_300_000).contains(&expires));

    // A request that still holds the old token gets the new one.
    let token = access(&login, &mock, Some("access-1")).await.unwrap();
    assert_eq!(token, "access-2");
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn a_failed_refresh_changes_nothing() {
    let scratch = Scratch::new("failed");
    let auth = stored("MARKER", 1);
    scratch.write(&auth);
    let login = Login::at(&scratch.0);
    let refusal = json!({"error": "invalid_grant", "error_description": "MARKER"});
    let answers: [(u16, Value, bool); 5] = [
        (400, refusal.clone(), true),
        (401, refusal.clone(), true),
        (500, refusal, false),
        (
            200,
            json!({"access_token": "MARKER", "expires_in": 3600_i32}),
            false,
        ),
        (
            200,
            json!({"access_token": "MARKER", "refresh_token": "MARKER"}),
            false,
        ),
    ];
    for (status, body, log_in_again) in answers {
        let mock = MockHttpClient::new();
        mock.push_json(status, body);
        let error = access(&login, &mock, None).await.unwrap_err();
        assert_eq!(
            matches!(error, LoginError::Refused(_)),
            log_in_again,
            "{status}"
        );
        assert_eq!(error.to_string().contains("fi login"), log_in_again);
        assert!(error.source().is_some());
        assert!(!everything(&error).contains("MARKER"), "{error:?}");
        assert_eq!(mock.requests().len(), 1);
        assert_eq!(scratch.read(), auth);
    }
}
