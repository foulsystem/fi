// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the user types, and the earlier prompts of the session.

use std::mem;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{buffer::Buffer, layout::Rect, style::Style, widgets::Widget as _};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};

use crate::theme;

/// An earlier prompt in the place of what is typed.
#[derive(Debug)]
struct Recalled {
    /// Its place in the history.
    index: usize,
    /// What was typed before.
    draft: String,
}

#[derive(Debug)]
pub(crate) struct Prompt {
    area: TextArea<'static>,
    /// The width it was last laid out for.
    width: u16,
    /// The oldest first.
    history: Vec<String>,
    recalled: Option<Recalled>,
}

impl Default for Prompt {
    fn default() -> Self {
        Self {
            area: area(""),
            width: 0,
            history: Vec::new(),
            recalled: None,
        }
    }
}

/// An editor that holds `text`.
fn area(text: &str) -> TextArea<'static> {
    let mut area = TextArea::new(text.split('\n').map(str::to_owned).collect());
    area.set_wrap_mode(WrapMode::WordOrGlyph);
    area.set_style(Style::new().fg(theme::TEXT));
    area.set_cursor_line_style(Style::new());
    area.set_tab_length(3);
    area.move_cursor(CursorMove::Jump(u16::MAX, u16::MAX));
    area
}

impl Prompt {
    pub(crate) fn text(&self) -> String {
        self.area.lines().join("\n")
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.area.is_empty()
    }

    /// Puts `text` in place of what is there, the cursor at its end.
    pub(crate) fn set(&mut self, text: &str) {
        self.area = area(text);
        self.lay_out(u16::MAX);
    }

    pub(crate) fn clear(&mut self) {
        self.set("");
        self.recalled = None;
    }

    /// Takes the text to send it, and keeps it in the history.
    pub(crate) fn submit(&mut self) -> String {
        let text = self.text();
        self.clear();
        self.history.push(text.clone());
        text
    }

    /// Takes `history` as the earlier prompts.
    pub(crate) fn remember(&mut self, history: Vec<String>) {
        self.history = history;
        self.recalled = None;
    }

    /// Puts `text` before what is typed.
    pub(crate) fn prepend(&mut self, text: &str) {
        let typed = self.text();
        if typed.is_empty() {
            self.set(text);
        } else {
            self.set(&format!("{text}\n\n{typed}"));
        }
        self.recalled = None;
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every other key is one of the text area"
    )]
    pub(crate) fn key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let changed = match key.code {
            // As in pi. The text area has other keys for these.
            KeyCode::Char('u') if control => self.area.delete_line_by_head(),
            // Most terminals send Ctrl+7 for Ctrl+-.
            KeyCode::Char('-' | '7') if control => self.area.undo(),
            _ => self.area.input(key),
        };
        if changed {
            self.recalled = None;
        }
    }

    pub(crate) fn insert(&mut self, text: &str) {
        self.area.insert_str(text);
        self.recalled = None;
    }

    /// The row and the column of the cursor, the column in characters.
    pub(crate) fn cursor(&self) -> (usize, usize) {
        let cursor = self.area.cursor();
        (cursor.0, cursor.1)
    }

    /// What follows the `@` that starts the word before the cursor.
    pub(crate) fn mention(&self) -> Option<&str> {
        let (row, column) = self.cursor();
        let line = self.area.lines().get(row)?;
        let end = line
            .char_indices()
            .nth(column)
            .map_or(line.len(), |(end, _)| end);
        let word = line.get(..end)?.rsplit(char::is_whitespace).next()?;
        word.strip_prefix('@')
    }

    /// Puts `text` in place of the `typed` characters before the cursor.
    pub(crate) fn replace(&mut self, typed: usize, text: &str) {
        for _ in 0..typed {
            self.area.delete_char();
        }
        self.insert(text);
    }

    pub(crate) fn newline(&mut self) {
        self.area.insert_newline();
        self.recalled = None;
    }

    /// Moves up a row, or to the prompt before from the first one.
    pub(crate) fn up(&mut self) {
        if self.area.screen_cursor().row > 0 {
            self.area.move_cursor(CursorMove::Up);
            return;
        }
        let index = self
            .recalled
            .as_ref()
            .map_or(self.history.len(), |recalled| recalled.index);
        let Some(index) = index.checked_sub(1) else {
            self.area.move_cursor(CursorMove::Head);
            return;
        };
        let draft = match self.recalled.take() {
            Some(recalled) => recalled.draft,
            None => self.text(),
        };
        self.show(index);
        self.area.move_cursor(CursorMove::Jump(0, 0));
        self.recalled = Some(Recalled { index, draft });
    }

    /// Moves down a row, or to the prompt after from the last one.
    pub(crate) fn down(&mut self) {
        if self.area.screen_cursor().row + 1 < self.rows() {
            self.area.move_cursor(CursorMove::Down);
            return;
        }
        let Some(mut recalled) = self.recalled.take() else {
            self.area.move_cursor(CursorMove::End);
            return;
        };
        recalled.index += 1;
        if recalled.index < self.history.len() {
            self.show(recalled.index);
            self.recalled = Some(recalled);
        } else {
            let draft = mem::take(&mut recalled.draft);
            self.set(&draft);
        }
    }

    fn show(&mut self, index: usize) {
        let text = self.history.get(index).cloned().unwrap_or_default();
        self.set(&text);
    }

    /// The rows the text takes at the last width.
    fn rows(&self) -> usize {
        let mut end = self.area.clone();
        end.move_cursor(CursorMove::Jump(u16::MAX, u16::MAX));
        end.screen_cursor().row + 1
    }

    /// Wraps the text for the last width, without drawing it.
    fn lay_out(&mut self, height: u16) {
        // The editor learns its size from drawing alone, and draws what it was given. Before the
        // first width, it draws nothing and wraps nothing.
        let area = Rect::new(0, 0, self.width, height.min(64));
        (&self.area).render(area, &mut Buffer::empty(area));
    }

    /// The rows it takes in a window of `width`, at most `most`.
    pub(crate) fn height(&mut self, width: u16, most: u16) -> u16 {
        self.width = width;
        self.lay_out(most);
        u16::try_from(self.rows()).unwrap_or(u16::MAX).min(most)
    }

    pub(crate) fn render(&self, area: Rect, buffer: &mut Buffer) {
        if !area.is_empty() {
            (&self.area).render(area, buffer);
        }
    }
}
