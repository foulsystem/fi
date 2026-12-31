// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The window: the conversation, what waits, the search, the prompt and the footer.

use std::time::{Duration, Instant, SystemTime};

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::{Line, Span},
};

use crate::{
    app::App,
    footer,
    text::{self, truncate},
    theme,
};

/// The frames of the spinner, and how long each one is shown.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub(crate) const SPIN: Duration = Duration::from_millis(80);

pub(crate) fn draw(app: &mut App, area: Rect, buffer: &mut Buffer, now: Instant, wall: SystemTime) {
    let width = usize::from(area.width);
    let rows = area.height;
    let most = (rows.saturating_mul(3) / 10).max(5);
    let border = Style::new().fg(theme::effort(app.footer.effort));
    if app.review.is_some() || app.log.is_some() {
        let footer = footer::lines(&app.footer, &app.session.totals, width, wall);
        let below = u16::try_from(footer.len()).unwrap_or(u16::MAX);
        let above = Rect {
            height: rows.saturating_sub(below),
            ..area
        };
        if let Some(ref mut review) = app.review {
            review.draw(above, buffer, most, border);
        } else if let Some(ref mut log) = app.log {
            log.draw(above, buffer, now);
        }
        for (y, line) in (above.bottom()..area.bottom()).zip(footer) {
            put(buffer, area, y, &line);
        }
        return;
    }
    // A list or the tree takes the place of the prompt.
    let picker = app.picker.as_mut();
    let picker = picker.map(|picker| picker.lines(width, rows, wall));
    let prompt = picker.as_ref().map_or_else(
        || app.prompt.height(area.width, most),
        |lines| u16::try_from(lines.len()).unwrap_or(u16::MAX),
    );
    let waiting = waiting(app, width);
    let waiting_rows = u16::try_from(waiting.len()).unwrap_or(u16::MAX);
    // The footer, the prompt and its two borders.
    let below = prompt
        .saturating_add(4)
        .saturating_add(waiting_rows)
        .saturating_add(u16::from(app.session.search.is_some()));
    // The search takes the keys, so the list is not shown beside it.
    let menu = app.menu.as_ref().filter(|_| app.session.search.is_none());
    let menu = menu.map_or_else(Vec::new, |menu| {
        menu.lines(width, usize::from(rows.saturating_sub(below)))
    });
    let below = below.saturating_add(u16::try_from(menu.len()).unwrap_or(u16::MAX));
    let conversation = Rect {
        height: rows.saturating_sub(below),
        ..area
    };
    app.session.draw(conversation, buffer, now);

    let mut y = conversation.bottom();
    for line in waiting {
        put(buffer, area, y, &line);
        y = y.saturating_add(1);
    }
    if let Some(ref search) = app.session.search {
        let style = Style::new().fg(theme::MUTED);
        let line = truncate(&search.line(width), width);
        put(buffer, area, y, &Line::styled(line, style));
        y = y.saturating_add(1);
    }
    for line in menu {
        put(buffer, area, y, &line);
        y = y.saturating_add(1);
    }
    put(buffer, area, y, &top_border(app, width, border, now));
    y = y.saturating_add(1);
    if let Some(lines) = picker {
        for line in lines {
            put(buffer, area, y, &line);
            y = y.saturating_add(1);
        }
    } else {
        app.prompt.render(
            Rect {
                y,
                height: prompt,
                ..area
            }
            .intersection(area),
            buffer,
        );
        y = y.saturating_add(prompt);
    }
    put(buffer, area, y, &Line::styled("─".repeat(width), border));
    y = y.saturating_add(1);
    for line in footer::lines(&app.footer, &app.session.totals, width, wall) {
        put(buffer, area, y, &line);
        y = y.saturating_add(1);
    }
}

/// Draws `line` in the row `y`, if the window has it.
pub(crate) fn put(buffer: &mut Buffer, area: Rect, y: u16, line: &Line<'_>) {
    if y >= area.top() && y < area.bottom() {
        buffer.set_line(area.x, y, line, area.width);
    }
}

/// The line above the prompt, which says when fi works.
fn top_border(app: &App, width: usize, border: Style, now: Instant) -> Line<'static> {
    let Some(since) = app.working else {
        return Line::styled("─".repeat(width), border);
    };
    let frames = now.saturating_duration_since(since).as_millis() / SPIN.as_millis();
    let frame = SPINNER
        .get(usize::try_from(frames % 10).unwrap_or(0))
        .copied()
        .unwrap_or_default();
    let label = format!(" {frame} Working... ");
    let rest = width.saturating_sub(2 + label.chars().count());
    Line::from(vec![
        Span::styled("──", border),
        Span::styled(label, Style::new().fg(theme::MUTED)),
        Span::styled("─".repeat(rest), border),
    ])
}

/// The lines of the messages that wait to be sent.
fn waiting(app: &App, width: usize) -> Vec<Line<'static>> {
    let now = app.waiting_now.iter().map(|text| ("Steering", text));
    let end = app.waiting_end.iter().map(|text| ("Follow-up", text));
    let style = Style::new().fg(theme::DIM);
    let mut lines: Vec<Line<'static>> = now
        .chain(end)
        .map(|(kind, text)| {
            let text = text::line(text);
            let line = truncate(&format!("{kind}: {text}"), width.saturating_sub(1));
            Line::styled(format!(" {line}"), style)
        })
        .collect();
    if !lines.is_empty() {
        let hint = truncate(
            "↳ alt+up to edit all queued messages",
            width.saturating_sub(1),
        );
        lines.push(Line::styled(format!(" {hint}"), style));
    }
    lines
}
