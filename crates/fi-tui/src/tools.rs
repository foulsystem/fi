// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A call and its output.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use fi_core::{CallId, Content, Ended, Report};
use ratatui::{
    style::{Modifier, Style},
    text::Span,
};
use serde::Deserialize;

use crate::{
    diff,
    text::{self, Frame, Line, Row},
    theme,
};

/// The rows of the output of a command that are shown without `Ctrl+O`.
const OUTPUT_ROWS: usize = 5;

/// The lines of a written file, or of a report, that are shown without `Ctrl+O`.
const WRITTEN_LINES: usize = 10;

/// What a call asks for, as far as it is drawn differently.
#[derive(Debug, Clone)]
pub(crate) enum Tool {
    Nu(Nu),
    Read(Read),
    Edit(Edit),
    Write(Write),
    /// Any other tool, and an input that could not be read.
    Other {
        name: String,
        input: String,
    },
}

/// A command of the `nu` tool.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Nu {
    command: String,
    timeout_secs: Option<u64>,
}

/// A file to read.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Read {
    path: String,
    offset: Option<u64>,
    limit: Option<u64>,
}

/// The replacements to make in a file.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Edit {
    path: String,
    edits: Vec<Replacement>,
}

#[derive(Debug, Clone, Deserialize)]
struct Replacement {
    old: String,
    new: String,
}

/// A file to write.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Write {
    path: String,
    content: String,
}

impl Tool {
    /// Reads the input of a call of `name`.
    pub(crate) fn parse(name: &str, input: &str) -> Self {
        let tool = match name {
            "nu" => serde_json::from_str(input).map(Self::Nu),
            "read" => serde_json::from_str(input).map(Self::Read),
            "edit" => serde_json::from_str(input).map(Self::Edit),
            "write" => serde_json::from_str(input).map(Self::Write),
            _ => return Self::other(name, input),
        };
        tool.unwrap_or_else(|_| Self::other(name, input))
    }

    /// The file that the call changes.
    pub(crate) fn changed(&self) -> Option<&str> {
        match *self {
            Self::Edit(ref edit) => Some(&edit.path),
            Self::Write(ref write) => Some(&write.path),
            Self::Nu(_) | Self::Read(_) | Self::Other { .. } => None,
        }
    }

    /// The name of the tool and what it was asked.
    pub(crate) fn summary(&self) -> String {
        match *self {
            Self::Nu(ref nu) => format!("nu: {}", nu.command),
            Self::Read(ref read) => format!("read: {}", read.path),
            Self::Edit(ref edit) => format!("edit: {}", edit.path),
            Self::Write(ref write) => format!("write: {}", write.path),
            Self::Other {
                ref name,
                ref input,
            } => format!("{name}: {input}"),
        }
    }

    fn other(name: &str, input: &str) -> Self {
        Self::Other {
            name: name.to_owned(),
            input: input.to_owned(),
        }
    }
}

/// How far a call is.
#[derive(Debug, Clone)]
pub(crate) enum State {
    /// It has no result yet. The time is unknown for a stored call.
    Running(Option<Instant>),
    Done {
        output: String,
        failed: bool,
        /// Not stored, so unknown for a resumed session.
        took: Option<Duration>,
    },
}

/// A command of the user in the shell of the model.
#[derive(Debug, Clone)]
pub(crate) struct UserRun {
    pub(crate) command: String,
    /// Its output is sent with the next message.
    pub(crate) told: bool,
    /// [`State::Running`] without a time until the ones before it ended.
    pub(crate) state: State,
}

/// A call, from the moment the model made it.
#[derive(Debug, Clone)]
pub(crate) struct Invocation {
    pub(crate) id: CallId,
    pub(crate) tool: Tool,
    pub(crate) state: State,
}

/// What a result says, as text.
pub(crate) fn output(content: &[Content]) -> String {
    let parts: Vec<String> = content
        .iter()
        .map(|content| match *content {
            Content::Text(ref text) => text.clone(),
            Content::Media { ref mime, .. } => format!("[{mime}]"),
        })
        .collect();
    parts.join("\n")
}

/// Adds the rows of `run`, drawn as a command of the `nu` tool.
pub(crate) fn render_run(
    run: &UserRun,
    width: usize,
    expanded: bool,
    now: Instant,
    rows: &mut Vec<Row>,
) {
    let mut block = Block::new(&run.state, width, expanded, rows);
    let sign = if run.told { "!" } else { "!!" };
    let mut spans = vec![bold(format!("{sign} {}", run.command))];
    if !run.told {
        spans.push(muted(" (not sent to the model)".to_owned()));
    }
    block.title(spans);
    if let State::Done { ref output, .. } = run.state {
        block.tail(output.trim_end());
    }
    block.time(&run.state, now);
    block.blank();
}

/// How much of the text of a report is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shown {
    /// Only how long it is.
    Folded,
    Start,
    Whole,
}

/// Adds the rows of `report`, on the colour of a call that ended the same way.
pub(crate) fn render_report(report: &Report, shown: Shown, width: usize, rows: &mut Vec<Row>) {
    let state = State::Done {
        output: String::new(),
        failed: match report.ended {
            Ended::Done | Ended::Stopped => false,
            Ended::Failed(_) | Ended::Interrupted => true,
        },
        took: None,
    };
    let mut block = Block::new(&state, width, shown == Shown::Whole, rows);
    let mut spans = vec![bold(report.heading())];
    let text = report.text.trim_end();
    if shown == Shown::Folded && !text.is_empty() {
        let ending = match text.lines().count() {
            1 => "1 line".to_owned(),
            lines => format!("{lines} lines"),
        };
        spans.push(muted(format!(" ({ending}, ctrl+o to expand)")));
    }
    block.title(spans);
    if shown != Shown::Folded && !text.is_empty() {
        block.head(text);
    }
    block.blank();
}

/// Adds the rows of `call`, on the colour of its state.
pub(crate) fn render(
    call: &Invocation,
    width: usize,
    expanded: bool,
    now: Instant,
    rows: &mut Vec<Row>,
) {
    let mut block = Block::new(&call.state, width, expanded, rows);
    let (output, failed) = match call.state {
        State::Running(_) => ("", false),
        State::Done {
            ref output, failed, ..
        } => (output.trim_end(), failed),
    };
    match call.tool {
        Tool::Nu(ref nu) => {
            let mut spans: Vec<Span<'static>> = skills(&nu.command)
                .into_iter()
                .flat_map(|name| [label("[skill] "), path(name), bold(" ".to_owned())])
                .collect();
            spans.push(bold(format!("$ {}", nu.command)));
            if let Some(timeout) = nu.timeout_secs {
                spans.push(muted(format!(" (timeout {timeout}s)")));
            }
            block.title(spans);
            block.tail(output);
            block.time(&call.state, now);
        }
        Tool::Read(ref read) => {
            let mut spans = match Guide::of(&read.path) {
                Some(Guide::Skill(name)) => vec![label("[skill] "), path(name)],
                Some(Guide::Context) => vec![label("[context] "), path(&read.path)],
                None => vec![bold("read ".to_owned()), path(&read.path)],
            };
            if read.offset.is_some() || read.limit.is_some() {
                let first = read.offset.unwrap_or(1);
                let range = match read.limit {
                    Some(limit) => {
                        format!(":{first}-{}", first.saturating_add(limit).saturating_sub(1))
                    }
                    None => format!(":{first}"),
                };
                spans.push(Span::styled(range, Style::new().fg(theme::WARNING)));
            }
            block.title(spans);
            if failed || expanded {
                block.output(output, failed);
            }
        }
        Tool::Edit(ref edit) => {
            block.title(vec![bold("edit ".to_owned()), path(&edit.path)]);
            for replacement in &edit.edits {
                block.blank();
                for line in diff::lines(&replacement.old, &replacement.new) {
                    block.line(&line);
                }
            }
            if failed {
                block.output(output, failed);
            }
        }
        Tool::Write(ref write) => {
            block.title(vec![bold("write ".to_owned()), path(&write.path)]);
            block.head(&write.content);
            if failed {
                block.output(output, failed);
            }
        }
        Tool::Other {
            ref name,
            ref input,
        } => {
            block.title(vec![bold(name.clone())]);
            block.blank();
            for line in text::lines(input, Style::new().fg(theme::TOOL_OUTPUT)) {
                block.line(&line);
            }
            block.tail(output);
        }
    }
    block.blank();
}

/// A file that tells the model how to work.
enum Guide<'a> {
    /// The `SKILL.md` of the skill of this name.
    Skill(&'a str),
    /// A file of instructions.
    Context,
}

impl<'a> Guide<'a> {
    fn of(path: &'a str) -> Option<Self> {
        let path = Path::new(path);
        match path.file_name()?.to_str()? {
            "SKILL.md" => path.parent()?.file_name()?.to_str().map(Self::Skill),
            "AGENTS.md" | "CLAUDE.md" => Some(Self::Context),
            _ => None,
        }
    }
}

/// The skills whose `SKILL.md` `command` names, each once. It may only mention the file. A name
/// that Nushell still has to work out, as a variable or a wildcard, is left out.
fn skills(command: &str) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for (end, _) in command.match_indices("/SKILL.md") {
        let before = command.get(..end).unwrap_or_default();
        let name = before
            .rsplit(|c: char| c == '/' || c.is_whitespace() || "'\"`".contains(c))
            .next()
            .unwrap_or_default();
        let plain = |c: char| c.is_alphanumeric() || "-_".contains(c);
        if !name.is_empty() && name.chars().all(plain) && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn label(text: &'static str) -> Span<'static> {
    let style = Style::new().fg(theme::WARNING).add_modifier(Modifier::BOLD);
    Span::styled(text, style)
}

fn bold(text: String) -> Span<'static> {
    let style = Style::new()
        .fg(theme::TOOL_TITLE)
        .add_modifier(Modifier::BOLD);
    Span::styled(text, style)
}

fn muted(text: String) -> Span<'static> {
    Span::styled(text, Style::new().fg(theme::MUTED))
}

fn path(path: &str) -> Span<'static> {
    Span::styled(path.to_owned(), Style::new().fg(theme::ACCENT))
}

/// The rows of one call while they are built.
struct Block<'a> {
    frame: Frame,
    expanded: bool,
    rows: &'a mut Vec<Row>,
}

impl<'a> Block<'a> {
    /// The rows of a call in `state`, on its colour, after an empty one.
    fn new(state: &State, width: usize, expanded: bool, rows: &'a mut Vec<Row>) -> Self {
        let bg = match *state {
            State::Running(_) => theme::TOOL_PENDING_BG,
            State::Done { failed: false, .. } => theme::TOOL_SUCCESS_BG,
            State::Done { failed: true, .. } => theme::TOOL_ERROR_BG,
        };
        let mut block = Self {
            frame: Frame {
                width,
                bg: Some(bg),
            },
            expanded,
            rows,
        };
        block.blank();
        block
    }

    fn blank(&mut self) {
        self.rows.push(Row::blank(self.frame.bg));
    }

    fn line(&mut self, line: &Line) {
        self.frame.wrap(line, &mut *self.rows);
    }

    /// The first line, which may hold a command of several.
    fn title(&mut self, spans: Vec<Span<'static>>) {
        let mut line = Line::default();
        for span in spans {
            let mut parts = span.content.split('\n');
            if let Some(part) = parts.next() {
                line.spans.push(Span::styled(part.to_owned(), span.style));
            }
            for part in parts {
                self.line(&line);
                line = Line::styled(part, span.style);
            }
        }
        self.line(&line);
    }

    /// A note about what is not shown.
    fn note(&mut self, note: String) {
        self.line(&Line::styled(note, Style::new().fg(theme::MUTED)));
    }

    /// The whole of `output`, red if the call failed.
    fn output(&mut self, output: &str, failed: bool) {
        if output.is_empty() {
            return;
        }
        let color = if failed {
            theme::ERROR
        } else {
            theme::TOOL_OUTPUT
        };
        self.blank();
        for line in text::lines(output, Style::new().fg(color)) {
            self.line(&line);
        }
    }

    /// The end of `output`: its last rows as they are shown.
    fn tail(&mut self, output: &str) {
        if output.is_empty() {
            return;
        }
        self.blank();
        let style = Style::new().fg(theme::TOOL_OUTPUT);
        let mut rows = Vec::new();
        for line in text::lines(output, style) {
            self.frame.wrap(&line, &mut rows);
        }
        if !self.expanded && rows.len() > OUTPUT_ROWS {
            let hidden = rows.len() - OUTPUT_ROWS;
            self.note(format!("... ({hidden} earlier lines, ctrl+o to expand)"));
            rows.drain(..hidden);
        }
        self.rows.append(&mut rows);
    }

    /// The start of a written file or of a report.
    fn head(&mut self, content: &str) {
        self.blank();
        let style = Style::new().fg(theme::TOOL_OUTPUT);
        let content = content.strip_suffix('\n').unwrap_or(content);
        let total = content.split('\n').count();
        let shown = if self.expanded { total } else { WRITTEN_LINES };
        for line in text::lines(content, style).take(shown) {
            self.line(&line);
        }
        if total > shown {
            let hidden = total - shown;
            self.note(format!(
                "... ({hidden} more lines, {total} total, ctrl+o to expand)"
            ));
        }
    }

    /// How long a command runs, or ran.
    fn time(&mut self, state: &State, now: Instant) {
        let time = match *state {
            State::Running(Some(since)) => {
                let secs = now.saturating_duration_since(since).as_secs();
                format!("Elapsed {secs}s")
            }
            State::Done {
                took: Some(took), ..
            } => format!("Took {:.1}s", took.as_secs_f64()),
            State::Running(None) | State::Done { took: None, .. } => return,
        };
        self.blank();
        self.note(time);
    }
}
