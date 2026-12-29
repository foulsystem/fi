// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Markdown as rows of the conversation.

use std::{mem, ops::Range};

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::Span,
};

use crate::{
    text::{Frame, Joint, Line, Row, clean, clean_but_tabs},
    theme,
};

/// Adds the rows of `source` to `rows`, its plain text in `style`.
pub(crate) fn render(source: &str, style: Style, frame: Frame, rows: &mut Vec<Row>) {
    let source = clean_but_tabs(source);
    let start = rows.len();
    let mut writer = Writer {
        frame,
        rows,
        start,
        base: style,
        styles: Vec::new(),
        spans: Vec::new(),
        fresh: false,
        containers: Vec::new(),
        lists: Vec::new(),
        code: None,
        links: Vec::new(),
        table: None,
    };
    let options = Options::ENABLE_TABLES
        .union(Options::ENABLE_STRIKETHROUGH)
        .union(Options::ENABLE_TASKLISTS);
    for (event, range) in Parser::new_ext(&source, options).into_offset_iter() {
        writer.event(event, range, &source);
    }
    writer.flush();
}

/// A table that is being read.
struct Table {
    /// Where it is in the source.
    source: Range<usize>,
    /// Its rows, the head first, each a list of cells.
    rows: Vec<Vec<Vec<Span<'static>>>>,
}

/// What holds blocks, and leads each of their rows.
enum Container {
    Quote,
    Item {
        /// The width of its marker.
        width: usize,
        /// The marker, until a row shows it.
        marker: Option<String>,
    },
}

/// What is open while the events are read.
struct Writer<'a> {
    frame: Frame,
    rows: &'a mut Vec<Row>,
    /// The rows before the first one of this text.
    start: usize,
    base: Style,
    styles: Vec<Style>,
    /// The line that is being read.
    spans: Vec<Span<'static>>,
    /// The next block follows what opened it without an empty line.
    fresh: bool,
    /// The open quotes and items, the outer ones first.
    containers: Vec<Container>,
    /// The next number of each open list, `None` for bullets.
    lists: Vec<Option<u64>>,
    /// The text of the open code block.
    code: Option<String>,
    /// The address of each open link and where its text starts.
    links: Vec<(String, usize)>,
    table: Option<Table>,
}

impl Writer<'_> {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or(self.base)
    }

    fn push_style(&mut self, style: Style) {
        let style = self.style().patch(style);
        self.styles.push(style);
    }

    /// What leads the next row: the borders of the quotes, and the markers no row has shown yet or
    /// the space below them.
    fn lead(&mut self) -> Vec<Span<'static>> {
        self.containers
            .iter_mut()
            .map(|container| match *container {
                Container::Quote => Span::styled("│ ", Style::new().fg(theme::MD_QUOTE_BORDER)),
                Container::Item {
                    width,
                    ref mut marker,
                } => match marker.take() {
                    Some(marker) => Span::styled(marker, Style::new().fg(theme::MD_LIST_BULLET)),
                    None => Span::raw(" ".repeat(width)),
                },
            })
            .collect()
    }

    /// The width of what leads a row.
    fn margin(&self) -> usize {
        self.containers
            .iter()
            .map(|container| match *container {
                Container::Quote => 2,
                Container::Item { width, .. } => width,
            })
            .sum()
    }

    /// Ends the line that is being read.
    fn flush(&mut self) {
        if !self.spans.is_empty() {
            self.line();
        }
    }

    /// Adds the line that is being read, even if it is empty.
    fn line(&mut self) {
        let mut first = self.lead();
        let rest = self.lead();
        // The markers and the indentation are copied with the text, the borders are not.
        let quoted = self
            .containers
            .iter()
            .rposition(|container| matches!(*container, Container::Quote))
            .map_or(0, |last| last + 1);
        let mut spans = first.split_off(quoted);
        spans.append(&mut self.spans);
        self.frame
            .wrap(&Line { first, rest, spans }, &mut *self.rows);
    }

    /// Starts a block. An empty line separates it from the one above, but in an item only if it is
    /// a paragraph: the parser gives those of loose lists alone.
    fn block(&mut self, paragraph: bool) {
        self.flush();
        let fresh = mem::take(&mut self.fresh);
        let in_item = matches!(self.containers.last(), Some(&Container::Item { .. }));
        if !fresh && (paragraph || !in_item) && self.rows.len() > self.start {
            let mut row = Row::blank(self.frame.bg);
            row.lead.push(Span::raw(" "));
            // Without the item that starts here, whose marker is still to be shown.
            let style = Style::new().fg(theme::MD_QUOTE_BORDER);
            row.lead
                .extend(self.containers.iter().map(|container| match *container {
                    Container::Quote => Span::styled("│ ", style),
                    Container::Item { width, .. } => Span::raw(" ".repeat(width)),
                }));
            self.rows.push(row);
        }
    }

    /// A line that is not wrapped at the indentation of the text, as in a code block.
    fn whole_line(&mut self, text: String, style: Style, lead: &str) {
        let mut first = self.lead();
        let mut rest = self.lead();
        first.push(Span::raw(lead.to_owned()));
        rest.push(Span::raw(lead.to_owned()));
        self.frame.wrap(
            &Line {
                first,
                rest,
                spans: vec![Span::styled(text, style)],
            },
            &mut *self.rows,
        );
    }

    fn text(&mut self, text: &str) {
        if let Some(ref mut code) = self.code {
            code.push_str(text);
            return;
        }
        let style = self.style();
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                self.flush();
            }
            if !part.is_empty() {
                self.spans.push(Span::styled(part.to_owned(), style));
            }
        }
    }

    fn event(&mut self, event: Event<'_>, range: Range<usize>, source: &str) {
        match event {
            Event::Start(tag) => self.open(tag, range),
            Event::End(tag) => self.close(tag, source),
            Event::Text(text)
            | Event::Html(text)
            | Event::InlineHtml(text)
            | Event::InlineMath(text)
            | Event::DisplayMath(text)
            | Event::FootnoteReference(text) => self.text(&text),
            Event::Code(code) => {
                let style = self.style().fg(theme::MD_CODE);
                self.spans.push(Span::styled(code.into_string(), style));
            }
            Event::SoftBreak | Event::HardBreak => self.flush(),
            Event::Rule => {
                self.block(false);
                let width = self.frame.inner().saturating_sub(self.margin());
                let style = Style::new().fg(theme::MD_HR);
                self.whole_line("─".repeat(width), style, "");
            }
            Event::TaskListMarker(done) => {
                self.text(if done { "[x] " } else { "[ ] " });
            }
        }
    }

    fn open(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Paragraph => self.block(true),
            Tag::HtmlBlock => self.block(false),
            Tag::Heading { level, .. } => {
                self.block(false);
                let mut style = Style::new()
                    .fg(theme::MD_HEADING)
                    .add_modifier(Modifier::BOLD);
                if level == HeadingLevel::H1 {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                self.push_style(style);
                let marks = match level {
                    HeadingLevel::H1 | HeadingLevel::H2 => "",
                    HeadingLevel::H3 => "### ",
                    HeadingLevel::H4 => "#### ",
                    HeadingLevel::H5 => "##### ",
                    HeadingLevel::H6 => "###### ",
                };
                self.text(marks);
            }
            Tag::BlockQuote(_) => {
                self.block(false);
                self.containers.push(Container::Quote);
                self.fresh = true;
                self.push_style(
                    Style::new()
                        .fg(theme::MD_QUOTE)
                        .add_modifier(Modifier::ITALIC),
                );
            }
            Tag::CodeBlock(kind) => {
                self.block(false);
                let language = match kind {
                    CodeBlockKind::Fenced(language) => language.into_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                let style = Style::new().fg(theme::MD_CODE_BLOCK_BORDER);
                self.whole_line(format!("```{language}"), style, "");
                self.code = Some(String::new());
            }
            Tag::List(number) => {
                self.block(false);
                self.fresh = true;
                self.lists.push(number);
            }
            Tag::Item => {
                let marker = match self.lists.last_mut() {
                    Some(&mut Some(ref mut number)) => {
                        let marker = format!("{number}. ");
                        *number = number.saturating_add(1);
                        marker
                    }
                    Some(&mut None) | None => "- ".to_owned(),
                };
                self.containers.push(Container::Item {
                    width: marker.len(),
                    marker: Some(marker),
                });
            }
            Tag::Table(_) => {
                self.block(false);
                self.table = Some(Table {
                    source: range,
                    rows: Vec::new(),
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(ref mut table) = self.table {
                    table.rows.push(Vec::new());
                }
            }
            Tag::TableCell => self.spans.clear(),
            Tag::Emphasis => self.push_style(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => {
                self.push_style(Style::new().add_modifier(Modifier::CROSSED_OUT));
            }
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push((dest_url.into_string(), self.spans.len()));
                self.push_style(
                    Style::new()
                        .fg(theme::MD_LINK)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            // Not parsed: their options are off.
            Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn close(&mut self, tag: TagEnd, source: &str) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.containers.pop();
                self.fresh = false;
                self.styles.pop();
            }
            TagEnd::CodeBlock => {
                let code = self.code.take().unwrap_or_default();
                let style = Style::new().fg(theme::MD_CODE_BLOCK);
                for line in code.strip_suffix('\n').unwrap_or(&code).split('\n') {
                    self.whole_line(line.to_owned(), style, "  ");
                }
                let style = Style::new().fg(theme::MD_CODE_BLOCK_BORDER);
                self.whole_line("```".to_owned(), style, "");
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.fresh = false;
            }
            TagEnd::Item => {
                self.flush();
                let last = self.containers.last();
                if matches!(
                    last,
                    Some(&Container::Item {
                        marker: Some(_),
                        ..
                    })
                ) {
                    self.line();
                }
                self.containers.pop();
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table(&table, source);
                }
            }
            TagEnd::TableCell => {
                let mut cell = mem::take(&mut self.spans);
                // Now, since the columns are as wide as what is shown.
                for span in &mut cell {
                    span.content = clean(&span.content).into();
                }
                if let Some(row) = self.table.as_mut().and_then(|table| table.rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                if let Some((url, from)) = self.links.pop() {
                    let shown: String = self
                        .spans
                        .iter()
                        .skip(from)
                        .map(|span| &*span.content)
                        .collect();
                    if shown != url && !url.is_empty() {
                        let style = Style::new().fg(theme::MD_LINK_URL);
                        let space = if shown.is_empty() { "" } else { " " };
                        self.spans
                            .push(Span::styled(format!("{space}({url})"), style));
                    }
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    /// Draws `table` with borders, or as it is written if the window is too narrow for them.
    fn table(&mut self, table: &Table, source: &str) {
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        let around = self.margin() + columns * 3 + 1;
        let room = self.frame.inner().saturating_sub(around);
        if columns == 0 || room < columns * 2 {
            let written = source.get(table.source.clone()).unwrap_or_default();
            for line in written.trim_end().split('\n') {
                let style = self.style();
                self.whole_line(line.to_owned(), style, "");
            }
            return;
        }
        let natural: Vec<usize> = (0..columns)
            .map(|column| {
                table
                    .rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(|cell| cell.iter().map(Span::width).sum())
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect();
        let widths = fit(&natural, room);
        let border = |left: &str, middle: &str, right: &str| {
            let lines: Vec<String> = widths.iter().map(|&width| "─".repeat(width + 2)).collect();
            format!("{left}{}{right}", lines.join(middle))
        };
        let style = self.style();
        self.whole_line(border("┌", "┬", "┐"), style, "");
        for (index, row) in table.rows.iter().enumerate() {
            if index > 0 {
                self.whole_line(border("├", "┼", "┤"), style, "");
            }
            self.table_row(row, &widths, index == 0);
        }
        self.whole_line(border("└", "┴", "┘"), style, "");
    }

    /// The rows of one table row, as high as its highest cell.
    fn table_row(&mut self, row: &[Vec<Span<'static>>], widths: &[usize], head: bool) {
        let cells: Vec<Vec<Row>> = widths
            .iter()
            .enumerate()
            .map(|(column, &width)| {
                let frame = Frame {
                    width: width + 2,
                    bg: None,
                };
                let mut spans = row.get(column).cloned().unwrap_or_default();
                if head {
                    for span in &mut spans {
                        span.style = span.style.add_modifier(Modifier::BOLD);
                    }
                }
                let mut rows = Vec::new();
                let line = Line {
                    spans,
                    ..Line::default()
                };
                frame.wrap(&line, &mut rows);
                rows
            })
            .collect();
        let height = cells.iter().map(Vec::len).max().unwrap_or(0);
        for line in 0..height {
            let mut spans = vec![Span::styled("│ ", self.style())];
            for (column, (cell, &width)) in cells.iter().zip(widths).enumerate() {
                if column > 0 {
                    spans.push(Span::styled(" │ ", self.style()));
                }
                let content = cell.get(line).map(|row| row.spans.clone());
                let content = content.unwrap_or_default();
                let used: usize = content.iter().map(Span::width).sum();
                spans.extend(content);
                spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
            }
            spans.push(Span::styled(" │", self.style()));
            let mut lead = self.lead();
            lead.insert(0, Span::raw(" "));
            self.rows.push(Row {
                lead,
                spans,
                bg: self.frame.bg,
                joint: Joint::Line,
            });
        }
    }
}

/// The widths of columns that want `natural` ones and have `room` for all: the narrow ones stay as
/// they are and the wide ones share the rest.
fn fit(natural: &[usize], room: usize) -> Vec<usize> {
    if natural.iter().sum::<usize>() <= room {
        return natural.to_vec();
    }
    let used = |cap: usize| natural.iter().map(|&width| width.min(cap)).sum::<usize>();
    let (mut low, mut high) = (0, room);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if used(middle) <= room {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let mut spare = room - used(low);
    natural
        .iter()
        .map(|&width| {
            if width > low && spare > 0 {
                spare -= 1;
                low + 1
            } else {
                width.min(low)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn the_narrow_columns_stay_and_the_wide_ones_share_the_rest() {
        for (natural, room, widths) in [
            (&[3, 4][..], 7, &[3, 4][..]),
            (&[10], 4, &[4]),
            (&[10, 10], 7, &[4, 3]),
            (&[10, 10], 6, &[3, 3]),
            (&[3, 10, 10], 10, &[3, 4, 3]),
            (&[1, 10, 10], 8, &[1, 4, 3]),
        ] {
            assert_eq!(fit(natural, room), widths, "{natural:?} in {room}");
        }
    }
}
