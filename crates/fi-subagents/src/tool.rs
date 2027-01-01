// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tool `delegate`: what the model is told of it, and what it may ask.

use std::path::PathBuf;

use fi_core::{Call, Effort, ToolSpec};
use serde::Deserialize;
use serde_json::{json, value::to_raw_value};

use crate::contract::Refused;

const DESCRIPTION: &str = "\
Starts a session of its own for `task`, in the background, and returns its number at once. It knows \
nothing of this conversation: give the goal, the paths, the limits, and what to report. Its report \
comes by itself, as a message of fi and not of the user. When nothing else is left to do, end your \
turn: the report wakes you. Sessions that write at the same time each need a git worktree, given as \
`cwd`. With `session`, `task` goes to that session instead, whether it still works or has ended.";

/// What follows the task of a new child.
pub(crate) const REPORT: &str = "\
Your last message is your report: all that the session that gave you this task will read. If you \
have a question that you cannot answer yourself, end your turn with it, and the answer will come.";

/// A call of `delegate` that makes sense.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Delegate {
    Start(Start),
    Send { session: i64, task: String },
}

/// What a new child is asked, and what the call says of it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Start {
    pub(crate) task: String,
    /// Relative to the directory of the parent.
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<Effort>,
}

/// The input as the model writes it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    task: String,
    session: Option<i64>,
    cwd: Option<PathBuf>,
    model: Option<String>,
    effort: Option<Effort>,
}

pub(crate) fn spec() -> Result<ToolSpec, serde_json::Error> {
    let input = json!({
        "type": "object",
        "properties": {
            "task": { "type": "string", "description": "What to do, in full." },
            "session": {
                "type": "integer",
                "description": "A session that you started, to send `task` to. Without it, a new one starts.",
            },
            "cwd": {
                "type": "string",
                "description": "The directory of a new session. Default: that of this one.",
            },
            "model": {
                "type": "string",
                "description": "The model of a new session. Default: that of this one.",
            },
            "effort": {
                "type": "string",
                "enum": Effort::ALL.map(Effort::name),
                "description": "The effort of a new session. Default: that of this one.",
            },
        },
        "required": ["task"],
        "additionalProperties": false,
    });
    Ok(ToolSpec {
        name: "delegate".to_owned(),
        description: DESCRIPTION.to_owned(),
        input: to_raw_value(&input)?,
        deferred: false,
    })
}

pub(crate) fn parse(call: &Call) -> Result<Delegate, Refused> {
    let input: Input = serde_json::from_str(call.input.get())
        .map_err(|error| Refused(format!("invalid input: {error}")))?;
    let Input {
        task,
        session,
        cwd,
        model,
        effort,
    } = input;
    if task.trim().is_empty() {
        return Err(Refused("`task` is empty".to_owned()));
    }
    let Some(session) = session else {
        return Ok(Delegate::Start(Start {
            task,
            cwd,
            model,
            effort,
        }));
    };
    if cwd.is_some() || model.is_some() || effort.is_some() {
        return Err(Refused(format!(
            "session {session} keeps its directory, model and effort: give `cwd`, `model` and `effort` only without `session`"
        )));
    }
    Ok(Delegate::Send { session, task })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use fi_core::{Call, CallId, Effort};
    use serde_json::value::RawValue;

    use super::{Delegate, Start, parse};

    fn parsed(input: &str) -> Result<Delegate, String> {
        parse(&Call {
            id: CallId::new("c"),
            name: "delegate".to_owned(),
            input: RawValue::from_string(input.to_owned()).unwrap(),
        })
        .map_err(|refused| refused.0)
    }

    #[test]
    fn a_call_starts_a_session_or_sends_to_one() {
        let start = parsed(r#"{"task": "a", "cwd": "b", "model": "m", "effort": "low"}"#);
        let asked = Start {
            task: "a".to_owned(),
            cwd: Some(PathBuf::from("b")),
            model: Some("m".to_owned()),
            effort: Some(Effort::Low),
        };
        assert_eq!(start, Ok(Delegate::Start(asked)));
        let send = parsed(r#"{"task": "a", "session": 3}"#);
        let task = "a".to_owned();
        assert_eq!(send, Ok(Delegate::Send { session: 3, task }));
    }

    #[test]
    fn a_call_that_makes_no_sense_is_refused() {
        for (input, why) in [
            (r#"{"task": " "}"#, "`task` is empty"),
            (r#"{"session": 3}"#, "missing field `task`"),
            (r#"{"task": "a", "role": "x"}"#, "unknown field `role`"),
            (r#"{"task": "a", "effort": "x"}"#, "unknown variant `x`"),
            (
                r#"{"task": "a", "session": 3, "cwd": "b"}"#,
                "session 3 keeps its directory",
            ),
            (
                r#"{"task": "a", "session": 3, "model": "m"}"#,
                "session 3 keeps its directory",
            ),
            (
                r#"{"task": "a", "session": 3, "effort": "low"}"#,
                "session 3 keeps its directory",
            ),
        ] {
            let refused = parsed(input).unwrap_err();
            assert!(refused.contains(why), "{input}: {refused}");
        }
    }
}
