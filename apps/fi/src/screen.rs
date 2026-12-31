// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a prompt shows: the answer on stdout, everything else on stderr.

use std::io::{self, Write};

use fi_core::{Cost, Event, Usage};

/// The display of one prompt.
#[derive(Debug, Default)]
pub(crate) struct Screen {
    /// Whether stdout is in the middle of a line.
    open: bool,
    total: Usage,
}

impl Screen {
    pub(crate) fn show(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::Text(text) => {
                let mut out = io::stdout().lock();
                out.write_all(text.as_bytes())?;
                out.flush()?;
                if !text.is_empty() {
                    self.open = !text.ends_with('\n');
                }
            }
            Event::Call(call) => {
                self.end_line()?;
                eprintln!("{} {}", call.name, call.input.get());
            }
            Event::Report(report) => {
                self.end_line()?;
                eprintln!("{}", report.heading());
            }
            Event::Sent(_) | Event::Thinking(_) | Event::Ran(_) => {}
            Event::Retry { reason, wait } => {
                self.end_line()?;
                let seconds = wait.as_millis().div_ceil(1000);
                eprintln!("{reason}; trying again in {seconds} s");
            }
            Event::Usage(usage) => {
                let total = &mut self.total;
                total.input = total.input.saturating_add(usage.input);
                total.output = total.output.saturating_add(usage.output);
                total.cache_read = total.cache_read.saturating_add(usage.cache_read);
                total.cache_write = total.cache_write.saturating_add(usage.cache_write);
            }
            Event::Compacted { tokens, bytes } => {
                self.end_line()?;
                let kib = bytes.div_ceil(1024);
                eprintln!("compacted {tokens} tokens into {kib} KiB");
            }
            Event::CacheMiss { reason, tokens } => {
                self.end_line()?;
                eprintln!("cache lost: {reason}, about {tokens} tokens");
            }
            Event::Slowed { reason } => {
                self.end_line()?;
                eprintln!("fast mode is off, at standard speed now: {reason}");
            }
            Event::Fallback { from, to, category } => {
                self.end_line()?;
                let category = category.as_deref().unwrap_or("no category");
                eprintln!("{from} declined ({category}), {to} goes on");
            }
            Event::Refused {
                category,
                explanation,
                busy,
            } => {
                self.end_line()?;
                let category = category.as_deref().unwrap_or("no category");
                match explanation {
                    Some(explanation) => eprintln!("declined ({category}): {explanation}"),
                    None => eprintln!("declined ({category})"),
                }
                if let Some(busy) = busy {
                    eprintln!("{busy} would go on, but is too busy");
                }
            }
        }
        Ok(())
    }

    /// Ends the answer and shows the totals of the prompt, which cost `spent`, paid by a
    /// `subscription` or not.
    pub(crate) fn end(&mut self, spent: Cost, subscription: bool) -> io::Result<()> {
        self.end_line()?;
        let Usage {
            input,
            output,
            cache_read,
            cache_write,
            fast: _,
        } = self.total;
        let paid = if subscription { " (sub)" } else { "" };
        let cost = spent
            .shown()
            .map_or_else(String::new, |cost| format!(", {cost}{paid}"));
        eprintln!(
            "tokens: {input} new, {cache_read} cached, {cache_write} written to cache, {output} out{cost}"
        );
        Ok(())
    }

    fn end_line(&mut self) -> io::Result<()> {
        if self.open {
            writeln!(io::stdout())?;
            self.open = false;
        }
        Ok(())
    }
}
