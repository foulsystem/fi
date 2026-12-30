// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tables among the results, one at a time, to scroll and sort, in place of the prompt.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    text::{self, Frame, truncate},
    theme,
};

/// The most columns a column of a table takes.
const WIDEST: usize = 40;
/// The room a name leaves for the mark of the sort.
const MARK: usize = 2;
/// The columns before the first one, where the chosen row is marked.
const MARGIN: usize = 2;
const KEYS: &str = "↑↓←→ move  s sort  enter cell  p/n table  esc close";

/// A table that a command wrote.
#[derive(Debug, Clone)]
pub struct TableData {
    /// What was run.
    pub command: String,
    /// The names of its columns.
    pub columns: Vec<String>,
    /// Each row has a cell for each column, or none where it has no value.
    pub rows: Vec<Vec<Option<TableCell>>>,
}

/// A value in a table.
#[derive(Debug, Clone)]
pub struct TableCell {
    /// What it says.
    pub text: String,
    /// Where its value stands among those of its column: the smallest is 0, equal ones share a
    /// place.
    pub order: usize,
}

#[derive(Debug, Clone, Copy)]
struct Sort {
    column: usize,
    reversed: bool,
}

/// Where the user is in the table that is shown.
#[derive(Debug, Default)]
struct At {
    /// The rows of the table, in the order they are shown.
    order: Vec<usize>,
    widths: Vec<usize>,
    sort: Option<Sort>,
    /// The chosen row, among those in `order`.
    row: usize,
    /// The chosen column.
    column: usize,
    /// The first column shown.
    left: usize,
    /// The first line shown of the chosen cell, while the whole of it is.
    cell: Option<usize>,
}

impl At {
    fn new(table: &TableData) -> Self {
        let widths = table.columns.iter().enumerate().map(|(column, name)| {
            let mut widest = text::line(name).width().saturating_add(MARK);
            for row in &table.rows {
                if widest >= WIDEST {
                    break;
                }
                if let Some(cell) = row.get(column).and_then(Option::as_ref) {
                    widest = widest.max(shown_width(&cell.text));
                }
            }
            widest.min(WIDEST)
        });
        Self {
            order: (0..table.rows.len()).collect(),
            widths: widths.collect(),
            ..Self::default()
        }
    }

    /// Orders the rows by the chosen column, reverses that, or gives back the first order.
    fn sort(&mut self, table: &TableData) {
        let column = self.column;
        self.sort = match self.sort {
            Some(sort) if sort.column == column => (!sort.reversed).then_some(Sort {
                column,
                reversed: true,
            }),
            Some(_) | None => Some(Sort {
                column,
                reversed: false,
            }),
        };
        self.order = (0..table.rows.len()).collect();
        if let Some(Sort { column, reversed }) = self.sort {
            // Stable, and the empty ones last either way.
            self.order.sort_by_cached_key(|&row| {
                let cell = table.rows.get(row).and_then(|row| row.get(column));
                match cell.and_then(Option::as_ref) {
                    Some(cell) if reversed => (false, usize::MAX - cell.order),
                    Some(cell) => (false, cell.order),
                    None => (true, 0),
                }
            });
        }
    }

    /// Moves the first column shown so that the chosen one is, in `room` columns.
    fn scroll_to_column(&mut self, room: usize) {
        self.left = self.left.min(self.column);
        while self.left < self.column {
            let shown = self.widths.iter().take(self.column + 1).skip(self.left);
            let taken: usize = shown.map(|width| width + 2).sum();
            if taken.saturating_sub(2) <= room {
                break;
            }
            self.left += 1;
        }
    }
}

/// The lines of the whole of `cell` from `top` on, at most `most`.
fn whole(
    cell: Option<&TableCell>,
    top: &mut usize,
    width: usize,
    most: usize,
) -> impl Iterator<Item = Line<'static>> {
    let (value, color) = cell.map_or(("empty", theme::MUTED), |cell| {
        (cell.text.as_str(), theme::TEXT)
    });
    let frame = Frame { width, bg: None };
    let mut rows = Vec::new();
    for line in text::lines(value, Style::new().fg(color)) {
        frame.wrap(&line, &mut rows);
    }
    *top = (*top).min(rows.len().saturating_sub(most));
    let shown = rows.into_iter().skip(*top).take(most);
    shown.map(|row| Line::from_iter(row.lead.into_iter().chain(row.spans)))
}

/// The columns `text` takes as a cell. A long one is not measured past [`WIDEST`].
fn shown_width(text: &str) -> usize {
    if text.chars().any(char::is_control) {
        text::line(text).width()
    } else {
        text.width()
    }
}

/// The tables, of which one is shown.
#[derive(Debug)]
pub(crate) struct Tables {
    all: Vec<TableData>,
    shown: usize,
    at: At,
    /// The rows last drawn.
    page: usize,
}

impl Tables {
    /// Shows the last of `tables`. None without one.
    pub(crate) fn new(tables: Vec<TableData>) -> Option<Self> {
        let shown = tables.len().checked_sub(1)?;
        let at = At::new(tables.get(shown)?);
        Some(Self {
            all: tables,
            shown,
            at,
            page: 1,
        })
    }

    /// Leaves the whole of the cell, if it is shown.
    pub(crate) fn back(&mut self) -> bool {
        self.at.cell.take().is_some()
    }

    fn show(&mut self, index: usize) {
        if index != self.shown
            && let Some(table) = self.all.get(index)
        {
            self.shown = index;
            self.at = At::new(table);
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every other key means nothing to a table"
    )]
    pub(crate) fn key(&mut self, key: KeyEvent) {
        let Some(table) = self.all.get(self.shown) else {
            return;
        };
        let at = &mut self.at;
        if let Some(ref mut top) = at.cell {
            match key.code {
                KeyCode::Enter => at.cell = None,
                KeyCode::Up => *top = top.saturating_sub(1),
                KeyCode::Down => *top = top.saturating_add(1),
                KeyCode::PageUp => *top = top.saturating_sub(self.page),
                KeyCode::PageDown => *top = top.saturating_add(self.page),
                KeyCode::Home => *top = 0,
                KeyCode::End => *top = usize::MAX,
                _ => {}
            }
            return;
        }
        let last = table.rows.len().saturating_sub(1);
        let right = table.columns.len().saturating_sub(1);
        match key.code {
            KeyCode::Up => at.row = at.row.saturating_sub(1),
            KeyCode::Down => at.row = at.row.saturating_add(1).min(last),
            KeyCode::PageUp => at.row = at.row.saturating_sub(self.page),
            KeyCode::PageDown => at.row = at.row.saturating_add(self.page).min(last),
            KeyCode::Home => at.row = 0,
            KeyCode::End => at.row = last,
            KeyCode::Left => at.column = at.column.saturating_sub(1),
            KeyCode::Right => at.column = at.column.saturating_add(1).min(right),
            KeyCode::Enter => at.cell = Some(0),
            KeyCode::Char('s') => at.sort(table),
            KeyCode::Char('p') => self.show(self.shown.saturating_sub(1)),
            KeyCode::Char('n') => self.show(self.shown.saturating_add(1)),
            _ => {}
        }
    }

    /// Its lines, with at most `most` rows.
    pub(crate) fn lines(&mut self, width: usize, most: usize) -> Vec<Line<'static>> {
        self.page = most;
        let Some(table) = self.all.get(self.shown) else {
            return Vec::new();
        };
        let at = &mut self.at;
        let muted = Style::new().fg(theme::MUTED);
        let bold = Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD);
        let title = format!(
            "Table {} of {}: {}",
            self.shown + 1,
            self.all.len(),
            text::line(&table.command)
        );
        let mut lines = vec![Line::styled(truncate(&title, width), bold)];
        let chosen = at.order.get(at.row).and_then(|&row| table.rows.get(row));

        if let Some(ref mut top) = at.cell {
            let name = table.columns.get(at.column).map_or("", String::as_str);
            let place = format!("{}, row {}", text::line(name), at.row + 1);
            lines.push(Line::styled(truncate(&place, width), muted));
            let cell = chosen.and_then(|row| row.get(at.column));
            lines.extend(whole(cell.and_then(Option::as_ref), top, width, most));
            let keys = "↑↓ scroll  enter/esc back";
            lines.push(Line::styled(truncate(keys, width), muted));
            return lines;
        }

        at.scroll_to_column(width.saturating_sub(MARGIN));
        let cursor = Style::new().add_modifier(Modifier::REVERSED);
        // The cells of one row from the first column shown, as far as they fit.
        let row =
            |sign: &'static str, style: Style, value: &dyn Fn(usize, usize) -> (String, Style)| {
                let mut spans = vec![Span::styled(sign, style)];
                let mut used = MARGIN;
                for (column, &wide) in at.widths.iter().enumerate().skip(at.left) {
                    if column > at.left {
                        spans.push(Span::raw("  "));
                        used += 2;
                    }
                    let room = wide.min(width.saturating_sub(used));
                    if room == 0 {
                        break;
                    }
                    let (value, style) = value(column, room);
                    let value = truncate(&value, room);
                    let padding = " ".repeat(room.saturating_sub(value.width()));
                    spans.push(Span::styled(value, style));
                    spans.push(Span::raw(padding));
                    used += room;
                }
                Line::from(spans)
            };
        lines.push(row("  ", muted, &|column, room| {
            let name = table.columns.get(column).map_or("", String::as_str);
            let mut name = text::line(name);
            if let Some(sort) = at.sort
                && sort.column == column
            {
                name = truncate(&name, room.saturating_sub(MARK));
                name.push_str(if sort.reversed { " ↓" } else { " ↑" });
            }
            let style = if column == at.column {
                bold.add_modifier(Modifier::UNDERLINED)
            } else {
                bold
            };
            (name, style)
        }));
        let count = at.order.len();
        let first = at
            .row
            .saturating_sub(most / 2)
            .min(count.saturating_sub(most));
        for (index, &record) in at.order.iter().enumerate().skip(first).take(most) {
            let (sign, color) = if index == at.row {
                ("→ ", theme::ACCENT)
            } else {
                ("  ", theme::MUTED)
            };
            let style = Style::new().fg(color);
            lines.push(row(sign, style, &|column, _| {
                let cell = table.rows.get(record).and_then(|row| row.get(column));
                let value = cell
                    .and_then(Option::as_ref)
                    .map_or_else(String::new, |cell| text::line(&cell.text));
                let chosen = index == at.row && column == at.column;
                (value, if chosen { style.patch(cursor) } else { style })
            }));
        }
        lines.push(Line::styled(truncate(KEYS, width), muted));
        lines
    }
}
