// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The entries of a session, and their JSON form.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// One step of a session. Never changed once stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Entry {
    /// What the user sent.
    User(Vec<Content>),
    /// One response of a model.
    Assistant {
        /// Who wrote it.
        origin: Origin,
        /// The response in neutral form, without reasoning.
        parts: Vec<Part>,
        /// The response as the provider sent it, byte for byte.
        native: Box<RawValue>,
        /// What it cost.
        usage: Usage,
    },
    /// The results of every call of the previous response, in order.
    Results(Vec<ToolResult>),
    /// The effort from the next user message on.
    Effort(Effort),
    /// Replaces every entry before it.
    Compaction(Compaction),
    /// What became of a session that a call of this one started.
    Report(Report),
}

/// The end of a child, a session that a call of its parent started, as the parent is told of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The number of the child.
    pub session: i64,
    /// The last entry of the child that this covers. The next report covers what comes after it.
    pub entry: i64,
    /// The first line of what it was asked.
    pub task: String,
    /// How it ended.
    pub ended: Ended,
    /// What it said last since the report before, if anything.
    pub text: String,
}

/// How a child ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// It had nothing left to do.
    Done,
    /// The user or its parent stopped it.
    Stopped,
    /// It could not go on, for this reason.
    Failed(String),
    /// Its process ended first, or left no word of why it stopped.
    Interrupted,
}

/// What a message or a tool result holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    /// Plain text.
    Text(String),
    /// An image or a PDF.
    Media {
        /// Its media type, such as `image/png`.
        mime: String,
        /// Its bytes, in base64.
        data: String,
    },
}

/// A piece of a response that any provider can read.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// Visible text.
    Text(String),
    /// A tool call.
    Call(Call),
}

/// A request from the model to run a tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Call {
    /// Pairs the call with its result.
    pub id: CallId,
    /// The name of the tool.
    pub name: String,
    /// The arguments, as the model wrote them.
    pub input: Box<RawValue>,
}

/// The outcome of one call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    /// The call it answers.
    pub call: CallId,
    /// What the model reads.
    pub content: Vec<Content>,
    /// Whether the tool failed.
    pub failed: bool,
}

/// How a compaction stands in for earlier entries.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compaction {
    /// Text any provider can read.
    View(String),
    /// A block of the provider, sent back as is.
    Native {
        /// Who wrote it.
        origin: Origin,
        /// The block, byte for byte.
        native: Box<RawValue>,
    },
}

/// The model that wrote a response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// The format of `native`.
    pub provider: ProviderId,
    /// The model, as the provider names it.
    pub model: String,
}

/// Names a `native` format. Only the provider with the same id gets it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderId(String);

/// Identifies a call within a session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CallId(String);

impl Report {
    /// Its first line: which child, how it ended, and its task.
    #[must_use]
    pub fn heading(&self) -> String {
        format!(
            "report of session {}, {}: {}",
            self.session, self.ended, self.task
        )
    }
}

impl fmt::Display for Ended {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Done => formatter.write_str("done"),
            Self::Stopped => formatter.write_str("stopped"),
            Self::Failed(ref why) => write!(formatter, "failed ({why})"),
            Self::Interrupted => formatter.write_str("interrupted"),
        }
    }
}

/// What a model reads.
impl fmt::Display for Report {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.heading())?;
        if !self.text.is_empty() {
            write!(formatter, "\n\n{}", self.text)?;
        }
        Ok(())
    }
}

impl Effort {
    /// All of them, from the least.
    pub const ALL: [Self; 5] = [Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max];

    /// The word for it, as it is stored.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl ProviderId {
    /// Wraps an id.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl CallId {
    /// Wraps an id.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How much work the model puts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    /// The least.
    Low,
    /// Between low and high.
    Medium,
    /// The usual.
    High,
    /// Above high.
    Xhigh,
    /// The most.
    Max,
}

/// The tokens of one response.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Read at full price.
    pub input: u64,
    /// Written by the model.
    pub output: u64,
    /// Read from the cache.
    pub cache_read: u64,
    /// Written to the cache.
    pub cache_write: u64,
    /// Whether it was given in the provider's fast mode, which has its own cache and price.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
}

impl Usage {
    /// The size of the context after the response.
    #[must_use]
    pub fn context(self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

#[cfg(test)]
mod tests {
    use super::{Effort, Ended, Entry, ProviderId, Report};

    #[test]
    fn native_json_survives_storage_byte_for_byte() {
        let native = r#"{"z": 1.0,  "a":[1e2, "\u00e9"]}"#;
        // Fast mode is named only when it was used.
        for speed in ["", r#","fast":true"#] {
            let body = format!(
                r#"{{"assistant":{{"origin":{{"provider":"anthropic","model":"m"}},"parts":[{{"call":{{"id":"c1","name":"nu","input":{native}}}}}],"native":{native},"usage":{{"input":1,"output":2,"cache_read":3,"cache_write":4{speed}}}}}}}"#
            );
            let entry: Entry = serde_json::from_str(&body).unwrap();
            assert_eq!(serde_json::to_string(&entry).unwrap(), body);
        }
    }

    #[test]
    fn a_report_is_read_as_its_heading_then_its_text() {
        let mut report = Report {
            session: 12,
            entry: 345,
            task: "Fix it".to_owned(),
            ended: Ended::Failed("overloaded".to_owned()),
            text: "Half done.".to_owned(),
        };
        assert_eq!(
            report.to_string(),
            "report of session 12, failed (overloaded): Fix it\n\nHalf done."
        );
        assert_eq!(
            serde_json::to_string(&Entry::Report(report.clone())).unwrap(),
            r#"{"report":{"session":12,"entry":345,"task":"Fix it","ended":{"failed":"overloaded"},"text":"Half done."}}"#
        );
        report.ended = Ended::Done;
        report.text = String::new();
        assert_eq!(report.to_string(), "report of session 12, done: Fix it");
    }

    #[test]
    fn an_effort_and_a_provider_are_stored_as_their_words() {
        for effort in Effort::ALL {
            let stored = serde_json::to_string(&effort).unwrap();
            assert_eq!(stored, format!("\"{}\"", effort.name()));
        }
        assert_eq!(ProviderId::new("p").as_str(), "p");
    }
}
