// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a message of pi, or its usage, is in fi.

use std::{
    collections::HashSet,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use fi_core::{
    Call, CallId, Content, Effort, ErrorName, Failure, Money, Part, Reported, Stop, Tokens,
    ToolResult, Usage,
};
use serde_json::{Value, value::to_raw_value};

use crate::line::{Assistant, Block, Contents, Counted, whole};

/// The provider and model of a request whose line does not say.
const UNATTRIBUTED: &str = "unattributed";
/// The longest name of a tool, id of a call, or type of a line.
const LONGEST_WORD: usize = 64;

/// A call of a reply: its id in pi, and in fi.
#[derive(Debug)]
pub(crate) struct Made {
    pub(crate) pi: String,
    pub(crate) fi: CallId,
}

/// The texts of `contents` that are not blank, each image as its type.
fn texts(contents: Contents) -> Vec<String> {
    let blocks: Vec<Block> = match contents {
        Contents::Text(text) => vec![Block::Text { text }],
        Contents::Blocks(blocks) => blocks,
    };
    blocks
        .into_iter()
        .filter_map(|block| match block {
            Block::Text { text } => (!text.trim().is_empty()).then_some(text),
            Block::Image { mime } => Some(format!("[{mime}]")),
            Block::ToolCall { .. } | Block::Other => None,
        })
        .collect()
}

/// What the user, or an extension, said: one text, since fi takes the later ones of a message for
/// its own notes. None when blank.
pub(crate) fn said(contents: Contents) -> Option<Vec<Content>> {
    let texts = texts(contents);
    (!texts.is_empty()).then(|| vec![Content::Text(texts.join("\n"))])
}

/// The result of a call.
pub(crate) fn result(call: CallId, contents: Contents, failed: bool) -> ToolResult {
    let mut content: Vec<Content> = texts(contents).into_iter().map(Content::Text).collect();
    // The API refuses an empty failure.
    if failed && content.is_empty() {
        content.push(Content::Text("(no output)".to_owned()));
    }
    ToolResult {
        call,
        content,
        failed,
    }
}

/// The result of a call that has none, as `resume` of fi stores it.
pub(crate) fn interrupted(call: CallId) -> ToolResult {
    ToolResult {
        call,
        content: vec![Content::Text("interrupted, outcome unknown".to_owned())],
        failed: true,
    }
}

/// The neutral form of a reply, and its calls, whose ids are not those of `used`.
///
/// # Errors
///
/// When the arguments of a call cannot be written again.
pub(crate) fn parts(
    content: Vec<Block>,
    used: &mut HashSet<String>,
) -> Result<(Vec<Part>, Vec<Made>), serde_json::Error> {
    let mut parts: Vec<Part> = Vec::new();
    let mut made: Vec<Made> = Vec::new();
    for block in content {
        match block {
            Block::Text { text } if !text.trim().is_empty() => parts.push(Part::Text(text)),
            Block::ToolCall {
                id,
                name,
                arguments,
            } => {
                let arguments = if arguments.is_object() {
                    arguments
                } else {
                    Value::Object(serde_json::Map::new())
                };
                let call = unused(used, &id);
                parts.push(Part::Call(Call {
                    id: call.clone(),
                    name: word(&name, "tool"),
                    input: to_raw_value(&arguments)?,
                }));
                made.push(Made { pi: id, fi: call });
            }
            Block::Text { .. } | Block::Image { .. } | Block::Other => {}
        }
    }
    Ok((parts, made))
}

/// `text` with what the API refuses in names and ids replaced, or `fallback` when it is empty.
pub(crate) fn word(text: &str, fallback: &str) -> String {
    let word: String = text
        .chars()
        .take(LONGEST_WORD)
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => character,
            _ => '_',
        })
        .collect();
    if word.is_empty() {
        fallback.to_owned()
    } else {
        word
    }
}

/// An id for the call that pi names `pi`, which no other call of the session has.
fn unused(used: &mut HashSet<String>, pi: &str) -> CallId {
    let base = word(pi, "call");
    let mut id = base.clone();
    let mut number: usize = 1;
    while !used.insert(id.clone()) {
        number = number.saturating_add(1);
        let suffix = format!("_{number}");
        let kept = LONGEST_WORD.saturating_sub(suffix.len());
        id = base.chars().take(kept).chain(suffix.chars()).collect();
    }
    CallId::new(id)
}

/// pi's message without its usage, its diagnostics, its signatures, and the blocks that its parts
/// hold.
pub(crate) fn native(mut message: Value) -> Value {
    let Some(fields) = message.as_object_mut() else {
        return message;
    };
    // An error can quote the request.
    for field in ["usage", "diagnostics", "errorMessage"] {
        fields.remove(field);
    }
    if let Some(blocks) = fields.get_mut("content").and_then(Value::as_array_mut) {
        blocks.retain(|block| !held(block));
        for block in blocks.iter_mut().filter_map(Value::as_object_mut) {
            for field in ["textSignature", "thinkingSignature", "thoughtSignature"] {
                block.remove(field);
            }
        }
    }
    message
}

/// Whether [`parts`] keeps `block`.
fn held(block: &Value) -> bool {
    match block.get("type").and_then(Value::as_str) {
        Some("toolCall") => true,
        Some("text") => block
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty()),
        _ => false,
    }
}

/// The effort of fi for a thinking level of pi, when it has it.
pub(crate) fn effort(level: &str) -> Option<Effort> {
    match level {
        "low" => Some(Effort::Low),
        "medium" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" => Some(Effort::Xhigh),
        "max" => Some(Effort::Max),
        _ => None,
    }
}

/// The tokens of a response, as its entry keeps them.
pub(crate) fn usage(counted: Option<&Counted>) -> Usage {
    counted.map_or_else(Usage::default, |counted| Usage {
        input: counted.input,
        output: counted.output,
        cache_read: counted.cache_read,
        cache_write: counted.cache_write,
        fast: false,
    })
}

/// The time `milliseconds` after 1970, else `fallback`.
pub(crate) fn time(milliseconds: Option<u64>, fallback: SystemTime) -> SystemTime {
    milliseconds
        .and_then(|milliseconds| UNIX_EPOCH.checked_add(Duration::from_millis(milliseconds)))
        .unwrap_or(fallback)
}

/// The tokens, unless all are 0, which pi writes when it has none.
fn tokens(counted: &Counted) -> Option<Tokens> {
    let an_hour = counted.cache_write_1h.min(counted.cache_write);
    let tokens = Tokens {
        input: counted.input,
        output: counted.output,
        thinking: counted
            .reasoning
            .map(|reasoning| whole(reasoning).min(counted.output)),
        cache_read: counted.cache_read,
        cache_write_5m: counted.cache_write.saturating_sub(an_hour),
        cache_write_1h: an_hour,
    };
    let used = [
        counted.input,
        counted.output,
        counted.cache_read,
        counted.cache_write,
    ];
    used.iter().any(|&count| count > 0).then_some(tokens)
}

/// What pi says a request cost. 0 is what it says without a price.
fn cost(counted: &Counted) -> Option<Money> {
    let millionths = whole(counted.cost.as_ref()?.total * 1e6);
    (millionths > 0).then_some(Money(millionths))
}

/// The request that gave the reply `assistant`, or failed to, written at `at`.
pub(crate) fn turn(assistant: &Assistant, at: SystemTime) -> Reported {
    let ended: Option<Result<Stop, Failure>> = match assistant.stop_reason.as_deref() {
        Some("stop") => Some(Ok(Stop::Done)),
        Some("toolUse") => Some(Ok(Stop::Tools)),
        Some("length") => Some(Ok(Stop::Length)),
        Some("error") => ErrorName::parse("error").map(|name| Err(Failure::Named(name))),
        Some("aborted") => Some(Err(Failure::Cancelled)),
        _ => None,
    };
    let counted = assistant.usage.as_ref();
    Reported {
        purpose: "turn".to_owned(),
        provider: assistant.provider.clone(),
        model: assistant.model.clone(),
        answered_by: answered_by(assistant).map(str::to_owned),
        effort: assistant.thinking_level.as_deref().and_then(effort),
        started_at: time(assistant.timestamp, at),
        duration: assistant
            .duration_ms
            .and_then(|milliseconds| Duration::try_from_secs_f64(milliseconds / 1e3).ok()),
        ended,
        request_id: assistant.response_id.clone(),
        tokens: counted.and_then(tokens),
        cost: counted.and_then(cost),
    }
}

/// The model that answered, when pi says one.
pub(crate) fn answered_by(assistant: &Assistant) -> Option<&str> {
    assistant
        .response_model
        .as_deref()
        .filter(|model| !model.is_empty())
}

/// A request outside a turn, when `counted` says it used or cost something. A line that does not
/// say who was asked gives none.
pub(crate) fn aside(
    purpose: &str,
    asked: Option<(String, String)>,
    at: SystemTime,
    counted: &Counted,
) -> Option<Reported> {
    let tokens = tokens(counted);
    let cost = cost(counted);
    if tokens.is_none() && cost.is_none() {
        return None;
    }
    let (provider, model) =
        asked.unwrap_or_else(|| (UNATTRIBUTED.to_owned(), UNATTRIBUTED.to_owned()));
    Some(Reported {
        purpose: word(purpose, "usage"),
        provider,
        model,
        answered_by: None,
        effort: None,
        started_at: at,
        duration: None,
        ended: None,
        request_id: None,
        tokens,
        cost,
    })
}
