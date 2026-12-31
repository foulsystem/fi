// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The conversation on the normal screen, once the UI is gone.

use std::{
    io::{self, Write},
    time::Instant,
};

use crossterm::{
    queue,
    style::{Color, PrintStyledContent, ResetColor, SetBackgroundColor, StyledContent},
    terminal::{self, Clear, ClearType},
};
use ratatui::{backend::IntoCrossterm as _, text::Span};

use crate::{app::App, block::Block, text::Joint, text::Row};

/// Prints the conversation as it was shown. A line that was wrapped is printed whole, so that the
/// terminal wraps it and it can be copied.
pub(crate) fn conversation(app: &mut App) -> io::Result<()> {
    let (width, _) = terminal::size()?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    write_to(app, width, &mut out)?;
    out.flush()
}

/// Writes the conversation for a window of `width`.
pub(crate) fn write_to(app: &mut App, width: u16, out: &mut impl Write) -> io::Result<()> {
    app.session.search = None;
    app.session.relook(usize::from(width));
    let look = app.session.transcript.look();
    let now = Instant::now();
    for block in app.session.transcript.blocks_mut() {
        write(out, block, look, now)?;
    }
    Ok(())
}

fn write(
    out: &mut impl Write,
    block: &mut Block,
    look: crate::block::Look,
    now: Instant,
) -> io::Result<()> {
    block.draw(look, now);
    let mut rows = block.rows().iter().peekable();
    while let Some(first) = rows.next() {
        line(out, first)?;
        while let Some(row) = rows.next_if(|row| row.joint != Joint::Line) {
            queue!(
                out,
                PrintStyledContent(styled(&Span::raw(row.joint.text()), first))
            )?;
            for span in &row.spans {
                queue!(out, PrintStyledContent(styled(span, first)))?;
            }
        }
        if first.bg.is_some() {
            // Paints the rest of the line.
            queue!(out, Clear(ClearType::UntilNewLine))?;
        }
        queue!(out, ResetColor)?;
        writeln!(out)?;
    }
    Ok(())
}

/// Starts a line with `row`.
fn line(out: &mut impl Write, row: &Row) -> io::Result<()> {
    if let Some(bg) = row.bg {
        let bg: Color = bg.into_crossterm();
        queue!(out, SetBackgroundColor(bg))?;
    }
    for span in row.lead.iter().chain(&row.spans) {
        queue!(out, PrintStyledContent(styled(span, row)))?;
    }
    Ok(())
}

/// The text of `span` on the colour of `row`.
fn styled<'a>(span: &'a Span<'_>, row: &Row) -> StyledContent<&'a str> {
    let mut style = span.style;
    style.bg = style.bg.or(row.bg);
    StyledContent::new(style.into_crossterm(), &*span.content)
}
