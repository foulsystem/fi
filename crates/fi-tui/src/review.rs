// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What changed in the files, which takes the window but for the footer, and the comments of the
//! user on it.

use std::{fmt::Write as _, iter};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};

use crate::{
    prompt::Prompt,
    text::{self, Frame, truncate},
    theme,
    view::put,
};

/// The most characters of a line that a comment quotes.
const MOST_QUOTED: usize = 200;

/// The sign before the chosen row, and what stands before the others.
const CHOSEN: &str = "→ ";
const OTHER: &str = "  ";

/// A file that changed, as a review shows it.
#[derive(Debug, Clone)]
pub struct ReviewFile {
    /// Its path.
    pub path: String,
    /// The path it had, when it was renamed.
    pub from: Option<String>,
    /// What happened to it.
    pub kind: ReviewKind,
    /// Its changed lines and those around them, in parts that are apart in the file. None when
    /// they are not shown.
    pub hunks: Option<Vec<Vec<ReviewLine>>>,
}

/// What happened to a file.
#[derive(Debug, Clone, Copy)]
pub enum ReviewKind {
    /// It is new.
    Added,
    /// It is gone.
    Deleted,
    /// Its text or its mode changed.
    Modified,
    /// It has another path.
    Renamed,
    /// It is not text.
    Binary,
}

/// A line of a file in a review.
#[derive(Debug, Clone)]
pub struct ReviewLine {
    /// Whether it changed.
    pub sign: ReviewSign,
    /// Its number in the new file, or in the old one for a removed line.
    pub number: u32,
    /// Its text, without the line end.
    pub text: String,
}

/// Whether a line changed.
#[derive(Debug, Clone, Copy)]
pub enum ReviewSign {
    /// Only the new file has it.
    Added,
    /// Only the old file has it.
    Removed,
    /// Both have it.
    Same,
}

/// A row of the review, without the lines of its comment.
#[derive(Debug)]
enum Row {
    /// What starts a file.
    File {
        path: String,
        title: String,
        comment: Option<String>,
    },
    /// A line of the file above.
    Line {
        line: ReviewLine,
        comment: Option<String>,
    },
    /// Between two parts of a file. It cannot be chosen.
    Gap,
}

impl Row {
    fn comment(&self) -> Option<&str> {
        match *self {
            Self::File { ref comment, .. } | Self::Line { ref comment, .. } => comment.as_deref(),
            Self::Gap => None,
        }
    }

    /// The lines of its comment, under it, in a window of `width`.
    fn comment_lines(&self, width: usize) -> Vec<Line<'static>> {
        let Some(comment) = self.comment() else {
            return Vec::new();
        };
        let bar = Span::styled(" │ ", Style::new().fg(theme::WARNING));
        let frame = Frame { width, bg: None };
        let mut rows = Vec::new();
        for line in comment.split('\n') {
            let line = text::Line {
                first: vec![bar.clone()],
                rest: vec![bar.clone()],
                spans: vec![Span::styled(line.to_owned(), Style::new().fg(theme::TEXT))],
            };
            frame.wrap(&line, &mut rows);
        }
        rows.into_iter()
            .map(|row| Line::from_iter(row.lead.into_iter().chain(row.spans)))
            .collect()
    }

    /// The lines it takes in a window of `width`.
    fn height(&self, width: usize) -> usize {
        1 + self.comment_lines(width).len()
    }
}

/// What the window keeps in view as it is drawn.
#[derive(Debug, Clone, Copy)]
enum Follow {
    /// The chosen row, with as little scrolling as it takes.
    Choice,
    /// The chosen row, as the first one.
    Top,
    /// The rows it shows: the choice comes to them.
    Window,
}

#[derive(Debug)]
pub(crate) struct Review {
    rows: Vec<Row>,
    title: String,
    /// The columns of the longest line number.
    digits: usize,
    /// The chosen row.
    selected: usize,
    /// The first line shown, the lines of the comments counted.
    top: usize,
    follow: Follow,
    /// The lines the rows last had.
    page: usize,
    /// The comment that is typed for the chosen row.
    typing: Option<Prompt>,
}

impl Review {
    /// The review of `files`. None without a file.
    pub(crate) fn new(files: Vec<ReviewFile>) -> Option<Self> {
        if files.is_empty() {
            return None;
        }
        let count = files.len();
        let (mut added, mut removed, mut last) = (0_usize, 0_usize, 0);
        let mut rows = Vec::new();
        for file in files {
            let path = text::line(&file.path);
            let mut title = match file.from {
                Some(from) => format!("{} → {path}", text::line(&from)),
                None => path.clone(),
            };
            title.push_str(match file.kind {
                ReviewKind::Added => " (new)",
                ReviewKind::Deleted => " (deleted)",
                ReviewKind::Binary => " (binary)",
                ReviewKind::Modified | ReviewKind::Renamed => "",
            });
            if file.hunks.is_none() {
                title.push_str(" (not shown)");
            }
            rows.push(Row::File {
                path,
                title,
                comment: None,
            });
            let hunks = file.hunks.into_iter().flatten();
            for (index, hunk) in hunks.filter(|hunk| !hunk.is_empty()).enumerate() {
                if index > 0 {
                    rows.push(Row::Gap);
                }
                for mut line in hunk {
                    match line.sign {
                        ReviewSign::Added => added += 1,
                        ReviewSign::Removed => removed += 1,
                        ReviewSign::Same => {}
                    }
                    last = last.max(line.number);
                    line.text = text::line(&line.text);
                    rows.push(Row::Line {
                        line,
                        comment: None,
                    });
                }
            }
        }
        let files = if count == 1 { "file" } else { "files" };
        Some(Self {
            rows,
            title: format!("{count} {files}  +{added} -{removed}"),
            digits: last.to_string().len(),
            selected: 0,
            top: 0,
            follow: Follow::Choice,
            page: 0,
            typing: None,
        })
    }

    /// Takes a key. `true` once the review is closed.
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every other key is for the comment, or means nothing"
    )]
    pub(crate) fn key(&mut self, key: KeyEvent) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let cancel = key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && control);
        self.follow = Follow::Choice;
        if let Some(ref mut typing) = self.typing {
            match key.code {
                _ if cancel => self.typing = None,
                KeyCode::Char('j') if control => typing.newline(),
                KeyCode::Enter if !key.modifiers.is_empty() => typing.newline(),
                KeyCode::Enter => {
                    let comment = typing.text();
                    self.keep(comment.trim());
                }
                _ => typing.key(key),
            }
            return false;
        }
        match key.code {
            _ if cancel => return true,
            KeyCode::Up => self.step(1, true),
            KeyCode::Down => self.step(1, false),
            KeyCode::PageUp => self.step(self.page.max(1), true),
            KeyCode::PageDown => self.step(self.page.max(1), false),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.step(self.rows.len(), false),
            KeyCode::Char('n') => self.step_file(false),
            KeyCode::Char('p') => self.step_file(true),
            KeyCode::Enter => {
                let mut typing = Prompt::default();
                let comment = self.rows.get(self.selected).and_then(Row::comment);
                typing.set(comment.unwrap_or_default());
                self.typing = Some(typing);
            }
            _ => {}
        }
        false
    }

    /// Adds pasted text to the comment that is typed.
    pub(crate) fn paste(&mut self, text: &str) {
        if let Some(ref mut typing) = self.typing {
            typing.insert(text);
        }
    }

    /// Scrolls by `lines`, down if positive.
    pub(crate) fn scroll(&mut self, lines: isize) {
        self.top = self.top.saturating_add_signed(lines);
        self.follow = Follow::Window;
    }

    /// Puts `comment` on the chosen row. An empty one removes what it has.
    fn keep(&mut self, comment: &str) {
        let kept = (!comment.is_empty()).then(|| comment.to_owned());
        match self.rows.get_mut(self.selected) {
            Some(
                &mut (Row::File {
                    ref mut comment, ..
                }
                | Row::Line {
                    ref mut comment, ..
                }),
            ) => *comment = kept,
            Some(&mut Row::Gap) | None => {}
        }
        self.typing = None;
    }

    /// Chooses the row `count` rows away, or the last one that way.
    fn step(&mut self, count: usize, back: bool) {
        let rows = self.rows.iter().enumerate();
        let chosen = |&(_, row): &(usize, &Row)| !matches!(*row, Row::Gap);
        let found = if back {
            let before = rows.take(self.selected).rev();
            before.filter(chosen).take(count).last()
        } else {
            let after = rows.skip(self.selected + 1);
            after.filter(chosen).take(count).last()
        };
        if let Some((index, _)) = found {
            self.selected = index;
        }
    }

    /// Chooses the start of the file before or after the one of the chosen row, and shows it from
    /// there.
    fn step_file(&mut self, back: bool) {
        let mut files = self
            .rows
            .iter()
            .enumerate()
            .filter(|&(_, row)| matches!(*row, Row::File { .. }))
            .map(|(index, _)| index);
        let found = if back {
            let mut upto = files.take_while(|&index| index <= self.selected);
            let (mut before, mut current) = (None, None);
            for index in &mut upto {
                (before, current) = (current, Some(index));
            }
            before.or(current)
        } else {
            files.find(|&index| index > self.selected)
        };
        if let Some(index) = found {
            self.selected = index;
            self.follow = Follow::Top;
        }
    }

    /// The message the comments make, if there is one.
    pub(crate) fn message(&self) -> Option<String> {
        let mut message = "Review of the changes:".to_owned();
        let mut file = "";
        let mut any = false;
        for row in &self.rows {
            let (line, comment) = match *row {
                Row::File {
                    ref path,
                    ref comment,
                    ..
                } => {
                    file = path;
                    (None, comment)
                }
                Row::Line {
                    ref line,
                    ref comment,
                } => (Some(line), comment),
                Row::Gap => continue,
            };
            let Some(ref comment) = *comment else {
                continue;
            };
            any = true;
            message.push_str("\n\n");
            message.push_str(file);
            if let Some(line) = line {
                let removed = match line.sign {
                    ReviewSign::Removed => " (removed)",
                    ReviewSign::Added | ReviewSign::Same => "",
                };
                let quoted: String = line.text.chars().take(MOST_QUOTED).collect();
                // An empty line ends the quote, else Markdown takes the comment as more of it.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "writing to a string does not fail"
                )]
                let _ = write!(message, ":{}{removed}\n> {quoted}\n", line.number);
            }
            message.push('\n');
            message.push_str(comment);
        }
        any.then_some(message)
    }

    /// Draws it in `area`. A comment that is typed takes at most `most` lines, between borders of
    /// `border`.
    pub(crate) fn draw(&mut self, area: Rect, buffer: &mut Buffer, most: u16, border: Style) {
        let width = usize::from(area.width);
        let typed = self.typing.as_mut();
        let typed = typed.map(|typing| typing.height(area.width, most));
        // The title, the keys, and the comment with its borders.
        let around = typed.map_or(2, |typed| typed.saturating_add(4));
        let body = area.height.saturating_sub(around);
        self.page = usize::from(body);
        let title = Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD);
        let title = Line::styled(truncate(&self.title, width), title);
        put(buffer, area, area.y, &title);
        let mut y = area.y.saturating_add(1);
        for line in self.shown(width) {
            put(buffer, area, y, &line);
            y = y.saturating_add(1);
        }
        let mut y = area.y.saturating_add(1).saturating_add(body);
        let mut keys = "↑↓ move  n/p file  enter comment  esc close";
        if let (Some(typing), Some(height)) = (self.typing.as_ref(), typed) {
            keys = "enter keep  esc cancel";
            let rule = Line::styled("─".repeat(width), border);
            put(buffer, area, y, &rule);
            y = y.saturating_add(1);
            let inside = Rect { y, height, ..area };
            typing.render(inside.intersection(area), buffer);
            y = y.saturating_add(height);
            put(buffer, area, y, &rule);
            y = y.saturating_add(1);
        }
        let muted = Style::new().fg(theme::MUTED);
        put(buffer, area, y, &Line::styled(truncate(keys, width), muted));
    }

    /// Scrolls as `follow` says, and gives the lines of the window.
    fn shown(&mut self, width: usize) -> Vec<Line<'static>> {
        let page = self.page.max(1);
        let heights: Vec<usize> = self.rows.iter().map(|row| row.height(width)).collect();
        let starts: Vec<usize> = heights
            .iter()
            .scan(0, |next, &height| {
                let start = *next;
                *next += height;
                Some(start)
            })
            .collect();
        let total: usize = heights.iter().sum();
        let span = |index: usize| {
            let start = starts.get(index).copied().unwrap_or_default();
            (
                start,
                start + heights.get(index).copied().unwrap_or_default(),
            )
        };
        let (start, end) = span(self.selected);
        match self.follow {
            Follow::Top => self.top = start,
            // As little as shows the row and its comment; from the row on, when they are taller
            // than the window.
            Follow::Choice => self.top = self.top.max(end.saturating_sub(page)).min(start),
            Follow::Window => {}
        }
        self.top = self.top.min(total.saturating_sub(page));
        let visible = |index: usize| {
            let (start, end) = span(index);
            end > self.top && start < self.top + page
        };
        if !visible(self.selected) {
            let mut seen = (0..self.rows.len())
                .filter(|&index| visible(index))
                .filter(|&index| !matches!(self.rows.get(index), Some(&Row::Gap)));
            // The nearest one that shows.
            let nearest = if end <= self.top {
                seen.next()
            } else {
                seen.next_back()
            };
            self.selected = nearest.unwrap_or(self.selected);
        }
        let digits = self.digits;
        self.rows
            .iter()
            .enumerate()
            .zip(&starts)
            .filter(|&((index, _), _)| visible(index))
            .flat_map(|((index, row), &start)| {
                let first = row_line(row, index == self.selected, digits, width);
                iter::once(first)
                    .chain(row.comment_lines(width))
                    .skip(self.top.saturating_sub(start))
            })
            .take(self.page)
            .collect()
    }
}

/// The line of `row`, cut to `width`.
fn row_line(row: &Row, chosen: bool, digits: usize, width: usize) -> Line<'static> {
    let (text, style) = match *row {
        Row::File { ref title, .. } => (
            title.clone(),
            Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
        ),
        Row::Line { ref line, .. } => {
            let (sign, color) = match line.sign {
                ReviewSign::Added => ('+', theme::DIFF_ADDED),
                ReviewSign::Removed => ('-', theme::DIFF_REMOVED),
                ReviewSign::Same => (' ', theme::DIFF_CONTEXT),
            };
            let text = format!("{:>digits$} {sign} {}", line.number, line.text);
            (text, Style::new().fg(color))
        }
        Row::Gap => ("⋯".to_owned(), Style::new().fg(theme::DIM)),
    };
    let sign = if chosen { CHOSEN } else { OTHER };
    Line::from(vec![
        Span::styled(sign, Style::new().fg(theme::ACCENT)),
        Span::styled(truncate(&text, width.saturating_sub(2)), style),
    ])
}
