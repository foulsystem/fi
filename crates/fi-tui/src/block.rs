// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One block of the conversation, and the rows it keeps for one width.

use std::time::Instant;

use ratatui::style::{Modifier, Style};

use crate::{
    markdown,
    text::{self, Frame, Row},
    theme,
    tools::{self, Invocation},
};

/// What a block holds.
#[derive(Debug, Clone)]
pub(crate) enum Body {
    /// A message of the user.
    User(String),
    Thinking(String),
    Answer(String),
    Call(Box<Invocation>),
    /// Something fi or the UI says.
    Notice(String),
    Error(String),
}

/// How blocks are drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) width: usize,
    /// All output of the tools, not a preview.
    pub(crate) expanded: bool,
    pub(crate) thinking_hidden: bool,
}

/// A block of the conversation.
#[derive(Debug, Clone)]
pub(crate) struct Block {
    pub(crate) body: Body,
    /// It is of the response that is arriving, which may be lost to a retry.
    pub(crate) open: bool,
    /// The rows for the last [`Look`], the empty row above them included.
    rows: Option<Vec<Row>>,
}

impl Block {
    pub(crate) fn new(body: Body) -> Self {
        Self {
            body,
            open: false,
            rows: None,
        }
    }

    /// Forgets the rows, after a change.
    pub(crate) fn stale(&mut self) {
        self.rows = None;
    }

    /// The rows, as `look` last asked for them. Empty until [`Block::draw`].
    pub(crate) fn rows(&self) -> &[Row] {
        self.rows.as_deref().unwrap_or_default()
    }

    /// Makes the rows, unless they are still good.
    pub(crate) fn draw(&mut self, look: Look, now: Instant) {
        if self.rows.is_none() {
            self.rows = Some(render(&self.body, look, now));
        }
    }
}

/// The rows of `body`, below an empty one.
fn render(body: &Body, look: Look, now: Instant) -> Vec<Row> {
    let mut rows = vec![Row::blank(None)];
    let plain = Frame {
        width: look.width,
        bg: None,
    };
    match *body {
        Body::User(ref message) => {
            let bg = Some(theme::USER_MESSAGE_BG);
            let frame = Frame {
                width: look.width,
                bg,
            };
            let style = Style::new().fg(theme::USER_MESSAGE_TEXT);
            rows.push(Row::blank(bg));
            markdown::render(message, style, frame, &mut rows);
            rows.push(Row::blank(bg));
        }
        Body::Thinking(ref thinking) => {
            if !look.thinking_hidden {
                let style = Style::new()
                    .fg(theme::THINKING_TEXT)
                    .add_modifier(Modifier::ITALIC);
                markdown::render(thinking, style, plain, &mut rows);
            }
        }
        Body::Answer(ref answer) => {
            let style = Style::new().fg(theme::TEXT);
            markdown::render(answer, style, plain, &mut rows);
        }
        Body::Call(ref call) => {
            tools::render(call, look.width, look.expanded, now, &mut rows);
        }
        Body::Notice(ref notice) => {
            for line in text::lines(notice, Style::new().fg(theme::DIM)) {
                plain.wrap(&line, &mut rows);
            }
        }
        Body::Error(ref error) => {
            let error = format!("Error: {error}");
            for line in text::lines(&error, Style::new().fg(theme::ERROR)) {
                plain.wrap(&line, &mut rows);
            }
        }
    }
    // Nothing to show takes no place.
    if rows.len() == 1 {
        return Vec::new();
    }
    // A text of only spaces is nothing to show.
    if rows
        .iter()
        .skip(1)
        .all(|row| row.bg.is_none() && empty(row))
    {
        return Vec::new();
    }
    rows
}

fn empty(row: &Row) -> bool {
    let mut spans = row.lead.iter().chain(&row.spans);
    spans.all(|span| span.content.trim().is_empty())
}
