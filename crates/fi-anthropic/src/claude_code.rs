//! What a request with a subscription has to look like: that of Claude Code, as pi sends it.

use anthropic::types::beta::AnthropicBeta;

/// The first block of the system prompt.
pub(crate) const IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

/// Sent with the messages, and not with the token requests.
pub(crate) const HEADERS: [(&str, &str); 4] = [
    ("accept", "application/json"),
    ("anthropic-dangerous-direct-browser-access", "true"),
    ("user-agent", "claude-cli/2.1.322"),
    ("x-app", "cli"),
];

/// Asked for before the betas of every request.
pub(crate) fn betas() -> Vec<AnthropicBeta> {
    ["claude-code-20250219", "oauth-2025-04-20"]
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
