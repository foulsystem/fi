// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What an edit changes: the removed lines red, the added ones green.

use ratatui::{
    style::{Color, Modifier, Style},
    text::Span,
};
use similar::{ChangeTag, TextDiff};

use crate::{
    text::{Line, clean},
    theme,
};

/// The lines that show `old` becoming `new`.
pub(crate) fn lines(old: &str, new: &str) -> Vec<Line> {
    let (old, new) = (clean(old), clean(new));
    let mut lines = Vec::new();
    let mut removed = Vec::new();
    let mut added = Vec::new();
    for change in TextDiff::from_lines(&old, &new).iter_all_changes() {
        let text = change.value().trim_end_matches('\n').to_owned();
        match change.tag() {
            ChangeTag::Delete => removed.push(text),
            ChangeTag::Insert => added.push(text),
            ChangeTag::Equal => {
                replaced(&mut removed, &mut added, &mut lines);
                lines.push(plain("  ", &text, theme::DIFF_CONTEXT));
            }
        }
    }
    replaced(&mut removed, &mut added, &mut lines);
    lines
}

fn plain(sign: &str, text: &str, color: Color) -> Line {
    Line::styled(format!("{sign}{text}"), Style::new().fg(color))
}

/// Adds the lines that stand for each other, and empties both lists. When one line stands for one,
/// the words that differ are marked.
fn replaced(removed: &mut Vec<String>, added: &mut Vec<String>, lines: &mut Vec<Line>) {
    if let (Some(old), Some(new), 1, 1) =
        (removed.first(), added.first(), removed.len(), added.len())
    {
        let diff = TextDiff::from_words(old.as_str(), new.as_str());
        for (sign, side, color) in [
            ("- ", ChangeTag::Delete, theme::DIFF_REMOVED),
            ("+ ", ChangeTag::Insert, theme::DIFF_ADDED),
        ] {
            let style = Style::new().fg(color);
            let mut spans = vec![Span::styled(sign, style)];
            let mut first = true;
            for change in diff.iter_all_changes() {
                let text = change.value();
                if change.tag() == ChangeTag::Equal {
                    spans.push(Span::styled(text.to_owned(), style));
                } else if change.tag() == side {
                    // The indentation is not marked.
                    let word = if first { text.trim_start() } else { text };
                    let indent = text.len() - word.len();
                    let indent = text.get(..indent).unwrap_or_default();
                    spans.push(Span::styled(indent.to_owned(), style));
                    let marked = style.add_modifier(Modifier::REVERSED);
                    spans.push(Span::styled(word.to_owned(), marked));
                    first = false;
                }
            }
            lines.push(Line {
                spans,
                ..Line::default()
            });
        }
        removed.clear();
        added.clear();
    } else {
        lines.extend(
            removed
                .drain(..)
                .map(|text| plain("- ", &text, theme::DIFF_REMOVED)),
        );
        lines.extend(
            added
                .drain(..)
                .map(|text| plain("+ ", &text, theme::DIFF_ADDED)),
        );
    }
}
