// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A side question and its answer, in place of the prompt. Nothing of it is in the conversation.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    style::{Modifier, Style},
    text::Line,
};

use crate::{
    Command,
    list::Picked,
    markdown,
    text::{self, Frame, Row, truncate},
    theme,
};

const KEYS: &str = "↑↓ scroll  esc close";

/// What happens to a side question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideNews {
    /// A piece of the answer.
    Text(String),
    /// The try failed for this reason, and another one follows: nothing of it is kept.
    Retry(String),
    /// The whole answer.
    Answer(String),
    /// Why there is none.
    Failed(String),
}

#[derive(Debug)]
enum State {
    /// With what was said of the last try that failed.
    Asking(Option<String>),
    Answered,
    Failed(String),
    /// Closed before the answer had ended.
    Stopped,
}

/// The last side question.
#[derive(Debug)]
pub(crate) struct Side {
    /// What tells the news of this question from those of one before.
    pub(crate) id: u64,
    question: String,
    answer: String,
    state: State,
    /// The first line shown. `None` follows the end.
    top: Option<usize>,
    /// The lines and the rows last drawn.
    length: usize,
    page: usize,
}

impl Side {
    pub(crate) fn new(id: u64, question: String) -> Self {
        Self {
            id,
            question,
            answer: String::new(),
            state: State::Asking(None),
            top: None,
            length: 0,
            page: 1,
        }
    }

    pub(crate) fn news(&mut self, news: SideNews) {
        if !matches!(self.state, State::Asking(_)) {
            return;
        }
        match news {
            SideNews::Text(text) => {
                self.answer.push_str(&text);
                self.state = State::Asking(None);
            }
            SideNews::Retry(reason) => {
                self.answer.clear();
                self.state = State::Asking(Some(reason));
            }
            SideNews::Answer(answer) => {
                self.answer = answer;
                self.state = State::Answered;
            }
            SideNews::Failed(reason) => self.state = State::Failed(reason),
        }
    }

    /// Stops the question if it is under way.
    pub(crate) fn close(&mut self) -> Picked {
        let stops = matches!(self.state, State::Asking(_));
        if stops {
            self.state = State::Stopped;
        }
        Picked {
            command: stops.then_some(Command::StopSide),
            prompt: None,
        }
    }

    /// Scrolls by `rows`, down when positive.
    pub(crate) fn scroll(&mut self, rows: isize) {
        let last = self.length.saturating_sub(self.page);
        // The window may have grown since it was scrolled.
        let top = self.top.map_or(last, |top| top.min(last));
        let top = top.saturating_add_signed(rows);
        self.top = (top < last).then_some(top);
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every other key means nothing to a side question"
    )]
    pub(crate) fn key(&mut self, key: KeyEvent) {
        let page = isize::try_from(self.page).unwrap_or(isize::MAX);
        match key.code {
            KeyCode::Up => self.scroll(-1),
            KeyCode::Down => self.scroll(1),
            KeyCode::PageUp => self.scroll(-page),
            KeyCode::PageDown => self.scroll(page),
            KeyCode::Home => self.scroll(isize::MIN),
            KeyCode::End => self.top = None,
            _ => {}
        }
    }

    /// The question, the answer as far as it is there, and how it stands.
    fn rows(&self, width: usize) -> Vec<Row> {
        let frame = Frame { width, bg: None };
        let mut rows = Vec::new();
        let asked = Style::new().fg(theme::ACCENT);
        for line in text::lines(&self.question, asked) {
            frame.wrap(&line, &mut rows);
        }
        rows.push(Row::blank(None));
        markdown::render(&self.answer, Style::new().fg(theme::TEXT), frame, &mut rows);
        let muted = Style::new().fg(theme::MUTED);
        let said = match self.state {
            State::Asking(Some(ref reason)) => Some((reason.clone(), muted)),
            State::Asking(None) if self.answer.is_empty() => Some(("asking...".to_owned(), muted)),
            State::Asking(None) | State::Answered => None,
            State::Failed(ref reason) => {
                Some((format!("Error: {reason}"), Style::new().fg(theme::ERROR)))
            }
            State::Stopped => Some(("stopped".to_owned(), muted)),
        };
        if let Some((said, style)) = said {
            for line in text::lines(&said, style) {
                frame.wrap(&line, &mut rows);
            }
        }
        rows
    }

    /// Its lines, with at most `most` rows.
    pub(crate) fn lines(&mut self, width: usize, most: usize) -> Vec<Line<'static>> {
        let rows = self.rows(width);
        self.length = rows.len();
        self.page = most;
        let last = self.length.saturating_sub(most);
        let top = self.top.map_or(last, |top| top.min(last));
        let title = Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD);
        let mut lines = vec![Line::styled(truncate("Side question", width), title)];
        lines.extend(rows.into_iter().skip(top).take(most).map(|row| {
            let style = row.bg.map_or_else(Style::new, |bg| Style::new().bg(bg));
            Line::from_iter(row.lead.into_iter().chain(row.spans)).style(style)
        }));
        let muted = Style::new().fg(theme::MUTED);
        lines.push(Line::styled(truncate(KEYS, width), muted));
        lines
    }
}
