// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a request with a subscription has to look like: that of Claude Code, as pi sends it.

use anthropic::types::beta::AnthropicBeta;
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

/// The first block of the system prompt.
pub(crate) const IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

/// The version of Claude Code that the user agent and the billing block name.
const VERSION: &str = "2.1.322";

const FINGERPRINT_SALT: &str = "59cf53e54c78";

pub(crate) fn user_agent() -> String {
    format!("claude-cli/{VERSION} (external, cli)")
}

/// Sent with the messages, and not with the token requests.
pub(crate) fn headers(session: Uuid) -> [(&'static str, String); 5] {
    [
        ("accept", "application/json".to_owned()),
        (
            "anthropic-dangerous-direct-browser-access",
            "true".to_owned(),
        ),
        ("user-agent", user_agent()),
        ("x-app", "cli".to_owned()),
        ("x-claude-code-session-id", session.to_string()),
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
        "x-anthropic-billing-header: cc_version={VERSION}.{first:02x}{:x}; cc_entrypoint=cli;",
        second >> 4_u32
    )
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
