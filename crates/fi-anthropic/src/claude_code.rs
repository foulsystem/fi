// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a request with a subscription has to look like: that of Claude Code.

use std::fmt;

use anthropic::{middleware, transport::http::HeaderValue, types::beta::AnthropicBeta};
use serde::{Deserialize, Deserializer, de};
use serde_json::value::RawValue;
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use xxhash_rust::xxh64::xxh64;

/// The first block of the system prompt.
pub(crate) const IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

/// The version of Claude Code that the user agent and the billing block name.
const VERSION: &str = "2.1.358";

const FINGERPRINT_SALT: &str = "59cf53e54c78";

pub(crate) fn user_agent() -> String {
    format!("claude-cli/{VERSION} (external, cli)")
}

/// Sent with the messages, and not with the token requests.
pub(crate) fn headers(session: Uuid) -> [(&'static str, String); 7] {
    [
        ("accept", "application/json".to_owned()),
        (
            "anthropic-dangerous-direct-browser-access",
            "true".to_owned(),
        ),
        ("user-agent", user_agent()),
        ("x-app", "cli".to_owned()),
        ("x-claude-code-session-id", session.to_string()),
        // Children too: each is a session, and this only says that it is no auxiliary call.
        ("x-claude-code-request-class", "main".to_owned()),
        ("x-claude-1p-request-class", "main".to_owned()),
    ]
}

/// The block before the identity that bills the request to the subscription. Its fingerprint is
/// taken from the first user message, so it stays the same all session.
pub(crate) fn billing(first_user_text: &str) -> String {
    // Claude Code is JavaScript, which indexes a string by UTF-16 code unit.
    let sampled = String::from_utf16_lossy(&[4, 7, 20].map(|index| {
        first_user_text
            .encode_utf16()
            .nth(index)
            .unwrap_or(u16::from(b'0'))
    }));
    let [first, second, ..]: [u8; 32] =
        Sha256::digest(format!("{FINGERPRINT_SALT}{sampled}{VERSION}")).into();
    format!(
        "x-anthropic-billing-header: cc_version={VERSION}.{first:02x}{:x}; cc_entrypoint=cli; {PLACEHOLDER}",
        second >> 4_u32
    )
}

/// What the checksum of the request replaces in the billing block.
const PLACEHOLDER: &str = "cch=00000;";
/// The seed of the checksum, from the native HTTP layer of Claude Code 2.1.358 (`claude-telemetry-audit`,
/// `telemetry/deltas/2.1.358.md` §3.2).
const SEED: u64 = 0x4d65_9218_e32a_3268;
/// The members of the body the checksum leaves out, so that a changed model or limit keeps it valid.
const LEFT_OUT: [&str; 4] = ["model", "fallbacks", "max_tokens", "fallback_credit_token"];
/// How far after `"system":[` Claude Code looks for the placeholder.
const WINDOW: usize = 300;

/// The top-level members of a JSON object, each with its own bytes.
struct Members<'a>(Vec<(&'a str, &'a RawValue)>);

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Members<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry::<&str, &RawValue>()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

/// `body` with the checksum of its billing block in place of the placeholder, as the native layer
/// of Claude Code does: `XXHash64` of the body without the members of `LEFT_OUT`, as 5 hex digits.
/// A body without the placeholder is returned as it is.
///
/// Not checked against a capture: the audit gives the algorithm, not the exact bytes it hashes. fi
/// hashes the compact JSON it sends, which is what the SDK writes.
fn seal(body: &[u8]) -> Result<Vec<u8>, serde_json::Error> {
    let marker: &[u8] = b"\"system\":[";
    let placeholder: &[u8] = b"cch=00000";
    let located = find(body, marker).and_then(|system| {
        let from = system + marker.len();
        let near = body.get(from..body.len().min(from + WINDOW))?;
        Some(from + find(near, placeholder)?)
    });
    let Some(at) = located else {
        return Ok(body.to_vec());
    };
    let Members(members) = serde_json::from_slice(body)?;
    let mut kept: Vec<u8> = vec![b'{'];
    for &(key, value) in members
        .iter()
        .filter(|member| !LEFT_OUT.contains(&member.0))
    {
        if kept.len() > 1 {
            kept.push(b',');
        }
        kept.extend(serde_json::to_vec(key)?);
        kept.push(b':');
        kept.extend(value.get().as_bytes());
    }
    kept.push(b'}');
    let digits = format!("{:05x}", xxh64(&kept, SEED) & 0xf_ffff);
    let mut sealed = body.to_vec();
    if let Some(room) = sealed.get_mut(at + "cch=".len()..at + placeholder.len()) {
        room.copy_from_slice(digits.as_bytes());
    }
    Ok(sealed)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A new identifier for each attempt, as Claude Code gives: a retry has its own.
fn attempt_id() -> Result<HeaderValue, anthropic::BoxError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    let id = uuid::Builder::from_random_bytes(bytes).into_uuid();
    Ok(HeaderValue::from_str(&id.to_string())?)
}

/// Seals each message sent, which is the last thing done to its bytes, and tells its attempt.
pub(crate) fn sealing() -> impl anthropic::middleware::Middleware {
    middleware::from_fn(|mut request, next| async move {
        if request.uri().path().ends_with("/v1/messages") {
            let sealed = {
                let bytes = request
                    .body_mut()
                    .buffer()
                    .await
                    .map_err(anthropic::CallError::other)?;
                seal(bytes).map_err(anthropic::CallError::other)?
            };
            *request.body_mut() = sealed.into();
            let id = attempt_id().map_err(anthropic::CallError::other)?;
            request.headers_mut().insert("x-client-request-id", id);
        }
        next.run(request).await
    })
}

/// The beta of a request with a subscription.
pub(crate) const LOGIN_BETA: &str = "oauth-2025-04-20";

/// Asked for before the betas of every request.
pub(crate) fn betas() -> Vec<AnthropicBeta> {
    ["claude-code-20250219", LOGIN_BETA]
        .map(AnthropicBeta::from)
        .into()
}

/// The tools of Claude Code.
const TOOLS: [&str; 17] = [
    "Read",
    "Write",
    "Edit",
    "Bash",
    "Grep",
    "Glob",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "KillShell",
    "NotebookEdit",
    "Skill",
    "Task",
    "TaskOutput",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
];

/// The name a tool is sent under: that of Claude Code's tool of the same name, if it has one.
pub(crate) fn tool_name(name: &str) -> &str {
    TOOLS
        .into_iter()
        .find(|tool| tool.eq_ignore_ascii_case(name))
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(model: &str, max_tokens: u32, text: &str) -> Vec<u8> {
        format!(
            r#"{{"model":"{model}","messages":[{{"role":"user","content":"{text}"}}],"system":[{{"type":"text","text":"{}"}}],"max_tokens":{max_tokens}}}"#,
            billing(text)
        )
        .into_bytes()
    }

    fn checksum(body: &[u8]) -> String {
        let text = String::from_utf8(body.to_vec()).unwrap();
        let at = text.find("cch=").unwrap() + 4;
        text.get(at..at + 5).unwrap().to_owned()
    }

    #[test]
    fn the_checksum_replaces_the_placeholder_and_ignores_the_model_and_the_limit() {
        let first = seal(&body("a", 10, "hi")).unwrap();
        let digits = checksum(&first);
        assert_ne!(digits, "00000");
        assert!(digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(checksum(&seal(&body("b", 99, "hi")).unwrap()), digits);
        // Anything else changes it, and sealing twice leaves it be.
        assert_ne!(checksum(&seal(&body("a", 10, "ho")).unwrap()), digits);
        assert_eq!(seal(&first).unwrap(), first);
    }

    #[test]
    fn the_checksum_is_that_of_the_body_without_the_members_left_out() {
        let sent =
            br#"{"model":"m","messages":[],"system":[{"text":"cch=00000;"}],"max_tokens":5}"#;
        let hashed = br#"{"messages":[],"system":[{"text":"cch=00000;"}]}"#;
        let digits = format!("{:05x}", xxh64(hashed, SEED) & 0xf_ffff);
        let sealed = String::from_utf8(seal(sent).unwrap()).unwrap();
        assert_eq!(
            sealed,
            format!(
                r#"{{"model":"m","messages":[],"system":[{{"text":"cch={digits};"}}],"max_tokens":5}}"#
            )
        );
    }

    #[test]
    fn a_body_that_is_no_object_is_an_error_that_says_so() {
        let error = seal(br#""system":[cch=00000]"#).unwrap_err();
        assert!(error.to_string().contains("a JSON object"), "{error}");
    }

    #[test]
    fn a_placeholder_beyond_the_window_is_left_alone() {
        let far = format!(
            r#"{{"system":[{{"text":"{}cch=00000;"}}]}}"#,
            "x".repeat(WINDOW)
        );
        assert_eq!(seal(far.as_bytes()).unwrap(), far.as_bytes());
    }

    #[test]
    fn a_body_without_the_placeholder_is_left_alone() {
        let plain = br#"{"system":[{"text":"x"}],"messages":[]}"#;
        assert_eq!(seal(plain).unwrap(), plain);
    }
}
