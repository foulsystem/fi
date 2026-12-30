// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Text made safe to draw, and wrapped into the rows of the conversation.

use std::{iter::Peekable, ops::Range, str::Chars};

use ratatui::{
    style::{Color, Modifier, Style},
    text::Span,
};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::theme;

/// `text` without what a terminal would obey: no escape sequence and no control character but
/// `\n`. A tab is three spaces.
pub(crate) fn clean(text: &str) -> String {
    strip(text, "   ")
}

/// The same, on one line.
pub(crate) fn line(text: &str) -> String {
    clean(text).replace('\n', " ")
}

/// The same, with the tabs as they are, for a parser to which they mean something.
pub(crate) fn clean_but_tabs(text: &str) -> String {
    strip(text, "\t")
}

fn strip(text: &str, tab: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => skip_escape(&mut chars),
            '\n' => out.push('\n'),
            '\t' => out.push_str(tab),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Reads past the rest of an escape sequence, so that no part of it is shown.
fn skip_escape(chars: &mut Peekable<Chars<'_>>) {
    match chars.peek() {
        Some(&'[') => {
            chars.next();
            // Parameters and intermediates, then one final byte.
            while let Some(&c) = chars.peek() {
                if c == '\n' {
                    break;
                }
                chars.next();
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
        }
        Some(&(']' | 'P' | 'X' | '^' | '_')) => {
            chars.next();
            // A string, ended by BEL or by ESC `\`.
            while let Some(&c) = chars.peek() {
                if c == '\n' {
                    break;
                }
                chars.next();
                if c == '\u{7}' {
                    break;
                }
                if c == '\u{1b}' {
                    if chars.peek() == Some(&'\\') {
                        chars.next();
                    }
                    break;
                }
            }
        }
        Some(&c) if c != '\n' => {
            chars.next();
        }
        Some(_) | None => {}
    }
}

/// How a row continues the one above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Joint {
    /// It starts a line.
    Line,
    /// It was cut at a space, which is not in either row.
    Space,
    /// It was cut in the middle of a word.
    Glue,
}

impl Joint {
    /// What stands between the two rows in the text.
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Line => "\n",
            Self::Space => " ",
            Self::Glue => "",
        }
    }
}

/// One row of the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    /// What is drawn before the text: padding, borders, indentation. It is never copied.
    pub(crate) lead: Vec<Span<'static>>,
    /// The text, which a selection copies.
    pub(crate) spans: Vec<Span<'static>>,
    /// The colour behind the whole width.
    pub(crate) bg: Option<Color>,
    /// How it continues the row above.
    pub(crate) joint: Joint,
}

impl Row {
    /// An empty row.
    pub(crate) fn blank(bg: Option<Color>) -> Self {
        Self {
            lead: Vec::new(),
            spans: Vec::new(),
            bg,
            joint: Joint::Line,
        }
    }

    /// The columns before the text.
    pub(crate) fn margin(&self) -> usize {
        self.lead.iter().map(Span::width).sum()
    }
}

/// A line before it is wrapped. It holds no `\n`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Line {
    /// What leads its first row.
    pub(crate) first: Vec<Span<'static>>,
    /// What leads the rows it goes on in.
    pub(crate) rest: Vec<Span<'static>>,
    /// Its text.
    pub(crate) spans: Vec<Span<'static>>,
}

impl Line {
    /// A line of one `style`, without a lead.
    pub(crate) fn styled(text: impl Into<String>, style: Style) -> Self {
        Self {
            spans: vec![Span::styled(text.into(), style)],
            ..Self::default()
        }
    }
}

/// Each line of `text`, cleaned, in one `style`.
pub(crate) fn lines(text: &str, style: Style) -> impl Iterator<Item = Line> {
    let cleaned: Vec<String> = clean(text).split('\n').map(str::to_owned).collect();
    cleaned
        .into_iter()
        .map(move |line| Line::styled(line, style))
}

/// Where rows of one block go: their width, padding and colour.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Frame {
    /// The width of the window.
    pub(crate) width: usize,
    /// The colour behind the rows.
    pub(crate) bg: Option<Color>,
}

/// The columns left free on each side of a block.
pub(crate) const PADDING: usize = 1;

impl Frame {
    /// The columns a row has for its lead and text.
    pub(crate) fn inner(self) -> usize {
        self.width.saturating_sub(PADDING * 2).max(1)
    }

    /// Adds the rows of `line`, cleaned and wrapped, its URLs coloured, to `rows`.
    pub(crate) fn wrap(self, line: &Line, rows: &mut Vec<Row>) {
        let text: Vec<(String, Style)> = line
            .spans
            .iter()
            .map(|span| (clean(&span.content).replace('\n', ""), span.style))
            .collect();
        let mut cells: Vec<(&str, Style, usize)> = text
            .iter()
            .flat_map(|&(ref content, style)| {
                content
                    .graphemes(true)
                    .map(move |grapheme| (grapheme, style, grapheme.width()))
            })
            .collect();
        color_urls(&mut cells);
        let mut start = 0;
        let mut joint = Joint::Line;
        loop {
            let lead = if joint == Joint::Line {
                &line.first
            } else {
                &line.rest
            };
            let margin: usize = lead.iter().map(Span::width).sum();
            let room = self.inner().saturating_sub(margin).max(1);
            let (end, next, after) = cut(&cells, start, room);
            let mut padded = vec![Span::raw(" ".repeat(PADDING))];
            padded.extend(lead.iter().cloned());
            rows.push(Row {
                lead: padded,
                spans: spans(cells.get(start..end).unwrap_or_default()),
                bg: self.bg,
                joint,
            });
            if next >= cells.len() {
                break;
            }
            start = next;
            joint = after;
        }
    }
}

/// Colours the URLs of `cells`. The parser of Markdown may cut one into several spans, so they are
/// looked for in the whole line.
fn color_urls(cells: &mut [(&str, Style, usize)]) {
    let text: String = cells.iter().map(|&(grapheme, _, _)| grapheme).collect();
    let mut urls = urls(&text).into_iter().peekable();
    let mut at = 0;
    for &mut (grapheme, ref mut style, _) in cells {
        while urls.next_if(|url| url.end <= at).is_some() {}
        let Some(url) = urls.peek() else {
            return;
        };
        if url.contains(&at) {
            *style = style.fg(theme::MD_LINK).add_modifier(Modifier::UNDERLINED);
        }
        at += grapheme.len();
    }
}

/// Where the URLs of `text` are, in bytes.
fn urls(text: &str) -> Vec<Range<usize>> {
    let mut urls = Vec::new();
    let mut from = 0;
    while let Some(rest) = text.get(from..)
        && let Some(at) = rest.find("http")
    {
        let start = from + at;
        let found = rest.get(at..).unwrap_or_default();
        let url = without_punctuation(found.split(ends_url).next().unwrap_or_default());
        let address = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"));
        from = start + "http".len();
        if address.is_some_and(|address| !address.is_empty()) {
            from = start + url.len();
            urls.push(start..from);
        }
    }
    urls
}

/// Whether `c` cannot be in a URL. A backslash starts an escape in the string that holds one.
fn ends_url(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`' | '\\')
}

/// `url` without the end that belongs to the sentence around it.
fn without_punctuation(mut url: &str) -> &str {
    let unopened =
        |url: &str, open: char, close: char| url.matches(close).count() > url.matches(open).count();
    while let Some((last, c)) = url.char_indices().next_back() {
        let cut = match c {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
            ')' => unopened(url, '(', ')'),
            ']' => unopened(url, '[', ']'),
            _ => false,
        };
        if !cut {
            break;
        }
        url = url.get(..last).unwrap_or_default();
    }
    url
}

/// Where the row that starts at `start` ends, where the next one starts, and how it continues.
fn cut(cells: &[(&str, Style, usize)], start: usize, room: usize) -> (usize, usize, Joint) {
    let mut used = 0;
    let mut end = start;
    let mut space = None;
    while let Some(&(grapheme, _, width)) = cells.get(end)
        && used + width <= room
    {
        if grapheme == " " {
            space = Some(end);
        }
        used += width;
        end += 1;
    }
    let Some(&(grapheme, _, _)) = cells.get(end) else {
        return (end, end, Joint::Line);
    };
    // A grapheme wider than the row still takes one.
    if end == start {
        return (end + 1, end + 1, Joint::Glue);
    }
    // A space that ends the line stays in a row, or the line could not be given back.
    if grapheme == " " && end + 1 < cells.len() {
        (end, end + 1, Joint::Space)
    } else if let Some(space) = space.filter(|&space| space > start) {
        (space, space + 1, Joint::Space)
    } else {
        (end, end, Joint::Glue)
    }
}

/// The spans of `cells`, neighbours of one style as one.
fn spans(cells: &[(&str, Style, usize)]) -> Vec<Span<'static>> {
    let mut spans: Vec<(String, Style)> = Vec::new();
    for &(grapheme, style, _) in cells {
        match spans.last_mut() {
            Some(&mut (ref mut content, last)) if last == style => content.push_str(grapheme),
            Some(_) | None => spans.push((grapheme.to_owned(), style)),
        }
    }
    spans
        .into_iter()
        .map(|(content, style)| Span::styled(content, style))
        .collect()
}

/// `text` cut to `width` columns, with `...` at its end if it did not fit.
pub(crate) fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let dots = "...".get(..width.min(3)).unwrap_or_default();
    let room = width - dots.len();
    let mut used = 0;
    let mut short: String = text
        .graphemes(true)
        .take_while(|grapheme| {
            used += grapheme.width();
            used <= room
        })
        .collect();
    short.push_str(dots);
    short
}

#[cfg(test)]
mod tests {
    use ratatui::style::Style;

    use super::{Frame, Joint, Line, clean, truncate, urls};
    use crate::theme;

    #[test]
    fn nothing_a_terminal_obeys_is_left() {
        let dirty =
            "a\u{1b}[31mred\u{1b}[0m\u{1b}]52;c;eA==\u{7}b\r\u{8}\u{7f}\u{9b}c\td\n\u{1b}(e";
        assert_eq!(clean(dirty), "aredbc   d\ne");
        // A sequence cut short takes no line with it.
        assert_eq!(clean("x\u{1b}]0;title\ny\u{1b}[\nz\u{1b}"), "x\ny\nz");
        assert_eq!(clean("a\u{1b}\nb"), "a\nb");
    }

    /// The rows of `text` in a window of `width`, with their joints.
    fn wrapped(text: &str, width: usize) -> Vec<(String, Joint)> {
        let mut rows = Vec::new();
        Frame { width, bg: None }.wrap(&Line::styled(text, Style::new()), &mut rows);
        rows.iter()
            .map(|row| {
                let text = row.spans.iter().map(|span| &*span.content).collect();
                (text, row.joint)
            })
            .collect()
    }

    #[test]
    fn the_joints_give_the_line_back() {
        for text in [
            "one two three four",
            "two  spaces   three, and a ratherlongwordthatiscut",
            "漢字漢字 🦀 combining e\u{301} at the end ",
            "",
        ] {
            for width in 1..30_usize {
                let rows = wrapped(text, width);
                let joined: String = rows
                    .iter()
                    .enumerate()
                    .flat_map(|(index, &(ref row, joint))| {
                        let joint = if index == 0 { "" } else { joint.text() };
                        [joint, row]
                    })
                    .collect();
                assert_eq!(joined, text, "{width}");
            }
        }
    }

    #[test]
    fn a_line_is_cut_at_its_spaces() {
        let rows = wrapped("one two three", 9);
        assert_eq!(
            rows,
            [
                ("one two".to_owned(), Joint::Line),
                ("three".to_owned(), Joint::Space)
            ]
        );
        assert_eq!(wrapped("漢字", 5)[1], ("字".to_owned(), Joint::Glue));
    }

    #[test]
    fn a_word_is_cut_only_when_no_space_comes_before_it() {
        let texts = |text, width| {
            let rows = wrapped(text, width);
            rows.into_iter().map(|(row, _)| row).collect::<Vec<_>>()
        };
        assert_eq!(texts("one twothree", 9), ["one", "twothre", "e"]);
        // A space at the start of the row is no place to cut.
        assert_eq!(texts(" abcdefgh", 7), [" abcd", "efgh"]);
    }

    #[test]
    fn a_url_ends_before_what_is_not_its_own() {
        for (text, found) in [
            ("(see https://a.b/c).", vec!["https://a.b/c"]),
            ("https://a.b/A_(b)", vec!["https://a.b/A_(b)"]),
            ("[http://a.b/x[1]], é", vec!["http://a.b/x[1]"]),
            ("'https://a.b?c=d#e'!", vec!["https://a.b?c=d#e"]),
            (r#"{"a":"https://a.b\n"}"#, vec!["https://a.b"]),
            ("<https://a.b> `http://c`", vec!["https://a.b", "http://c"]),
            ("http https:// http://. httphttp://a", vec!["http://a"]),
            ("ftp://a.b a.b/c", vec![]),
        ] {
            let urls: Vec<&str> = urls(text)
                .into_iter()
                .map(|url| text.get(url).unwrap())
                .collect();
            assert_eq!(urls, found, "{text}");
        }
    }

    #[test]
    fn a_url_is_coloured_on_each_of_its_rows() {
        let mut rows = Vec::new();
        let frame = Frame {
            width: 12,
            bg: None,
        };
        let line = Line::styled("é https://a.b/cde f", Style::new());
        frame.wrap(&line, &mut rows);
        let coloured: Vec<&str> = rows
            .iter()
            .flat_map(|row| &row.spans)
            .filter(|span| span.style.fg == Some(theme::MD_LINK))
            .map(|span| &*span.content)
            .collect();
        assert_eq!(coloured.concat(), "https://a.b/cde");
        assert!(coloured.len() > 1, "{coloured:?}");
    }

    #[test]
    fn a_long_text_ends_with_dots() {
        assert_eq!(truncate("abcdef", 6), "abcdef");
        assert_eq!(truncate("abcdef", 5), "ab...");
        assert_eq!(truncate("abcdef", 2), "..");
        assert_eq!(truncate("漢字漢字", 6), "漢...");
    }
}
