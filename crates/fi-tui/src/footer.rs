// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The two lines below the prompt: the directory, then the tokens and the model.

use fi_core::{Cost, Effort, Usage};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    text::{clean, truncate},
    theme,
};

/// What the footer shows beside what the UI counts itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Footer {
    /// The working directory, as the user writes it.
    pub directory: String,
    /// The git branch, if there is one.
    pub branch: Option<String>,
    /// The name of the model.
    pub model: String,
    /// The effort of the next prompt.
    pub effort: Effort,
    /// The size of the context at which it is compacted.
    pub limit: u64,
    /// What the requests of the session cost.
    pub cost: Cost,
    /// Whether they are paid by a subscription.
    pub subscription: bool,
}

impl Default for Footer {
    fn default() -> Self {
        Self {
            directory: String::new(),
            branch: None,
            model: String::new(),
            effort: Effort::High,
            limit: 0,
            cost: Cost::default(),
            subscription: false,
        }
    }
}

/// The tokens of the responses of the conversation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Totals {
    sum: Usage,
    /// The size of the context, unknown after a compaction.
    context: Option<u64>,
    /// The share of the last prompt that was read from the cache, in thousandths.
    hit: Option<u64>,
}

impl Default for Totals {
    fn default() -> Self {
        Self {
            sum: Usage::default(),
            context: Some(0),
            hit: None,
        }
    }
}

impl Totals {
    pub(crate) fn add(&mut self, usage: Usage) {
        let sum = &mut self.sum;
        sum.input = sum.input.saturating_add(usage.input);
        sum.output = sum.output.saturating_add(usage.output);
        sum.cache_read = sum.cache_read.saturating_add(usage.cache_read);
        sum.cache_write = sum.cache_write.saturating_add(usage.cache_write);
        self.context = Some(usage.context());
        let prompt = usage
            .input
            .saturating_add(usage.cache_read)
            .saturating_add(usage.cache_write);
        self.hit = usage.cache_read.saturating_mul(1000).checked_div(prompt);
    }

    pub(crate) fn compacted(&mut self) {
        self.context = None;
    }
}

/// `tokens` in few characters.
fn short(tokens: u64) -> String {
    let tenths = |unit: u64| {
        let tenths = tokens.saturating_add(unit / 20) / (unit / 10);
        format!("{}.{}", tenths / 10, tenths % 10)
    };
    let whole = |unit: u64| tokens.saturating_add(unit / 2) / unit;
    match tokens {
        0..1000 => tokens.to_string(),
        1000..10_000 => format!("{}k", tenths(1000)),
        10_000..1_000_000 => format!("{}k", whole(1000)),
        1_000_000..10_000_000 => format!("{}M", tenths(1_000_000)),
        _ => format!("{}M", whole(1_000_000)),
    }
}

/// The lines of the footer in a window of `width`.
pub(crate) fn lines(footer: &Footer, totals: &Totals, width: usize) -> [Line<'static>; 2] {
    let dim = Style::new().fg(theme::DIM);
    let mut place = clean(&footer.directory);
    if let Some(ref branch) = footer.branch {
        place = format!("{place} ({})", clean(branch));
    }
    let place = truncate(&place.replace('\n', " "), width);

    let mut parts = Vec::new();
    for (sign, tokens) in [
        ("↑", totals.sum.input),
        ("↓", totals.sum.output),
        ("R", totals.sum.cache_read),
        ("W", totals.sum.cache_write),
    ] {
        if tokens > 0 {
            parts.push(format!("{sign}{}", short(tokens)));
        }
    }
    if let Some(hit) = totals.hit
        && (totals.sum.cache_read > 0 || totals.sum.cache_write > 0)
    {
        parts.push(format!("CH{}.{}%", hit / 10, hit % 10));
    }
    if let Some(cost) = footer.cost.shown() {
        let paid = if footer.subscription { " (sub)" } else { "" };
        parts.push(format!("{cost}{paid}"));
    }
    let mut left = parts.join(" ");
    if !left.is_empty() {
        left.push(' ');
    }

    let share = totals
        .context
        .and_then(|context| context.saturating_mul(1000).checked_div(footer.limit));
    let percent = match share {
        Some(share) => format!("{}.{}%", share / 10, share % 10),
        None => "?".to_owned(),
    };
    let context = format!("{percent}/{} (auto)", short(footer.limit));
    let color = match share {
        Some(901..) => theme::ERROR,
        Some(701..) => theme::WARNING,
        Some(_) | None => theme::DIM,
    };

    let right = format!("{} • {}", clean(&footer.model), footer.effort.name());
    // The right side gives way to the left one, which is cut only when it does not fit alone.
    if left.width() + context.width() > width {
        left = truncate(&format!("{left}{context}"), width);
        return [
            Line::styled(place, dim),
            Line::styled(left, dim.patch(Style::new().fg(color))),
        ];
    }
    let used = left.width() + context.width();
    let right = truncate(&right.replace('\n', " "), width.saturating_sub(used + 2));
    let space = width.saturating_sub(used + right.width());
    let line = Line::from(vec![
        Span::styled(left, dim),
        Span::styled(context, Style::new().fg(color)),
        Span::styled(format!("{}{right}", " ".repeat(space)), dim),
    ]);
    [Line::styled(place, dim), line]
}

#[cfg(test)]
mod tests {
    use fi_core::{Cost, Money, Usage};
    use ratatui::text::Line;

    use super::{Footer, Totals, lines, short};
    use crate::theme;

    #[test]
    fn tokens_are_short() {
        for (tokens, text) in [
            (0, "0"),
            (999, "999"),
            (1200, "1.2k"),
            (9999, "10.0k"),
            (10_499, "10k"),
            (46_400, "46k"),
            (46_500, "47k"),
            (200_000, "200k"),
            (1_250_000, "1.3M"),
            (41_000_000, "41M"),
        ] {
            assert_eq!(short(tokens), text);
        }
    }

    fn footer() -> Footer {
        Footer {
            directory: "~/code".to_owned(),
            model: "opus-5-6".to_owned(),
            limit: 200_000,
            ..Footer::default()
        }
    }

    /// The line of the tokens and the model in `width` columns, after responses that took `usage`.
    fn second(usage: Usage, width: usize) -> Line<'static> {
        let mut totals = Totals::default();
        totals.add(usage);
        let [_, second] = lines(&footer(), &totals, width);
        second
    }

    #[test]
    fn only_tokens_that_were_used_are_counted() {
        let none = Usage::default();
        for (usage, left) in [
            (none, ""),
            (Usage { input: 10, ..none }, "↑10 "),
            (Usage { output: 10, ..none }, "↓10 "),
            (
                Usage {
                    cache_read: 10,
                    ..none
                },
                "R10 CH100.0% ",
            ),
            (
                Usage {
                    cache_write: 10,
                    ..none
                },
                "W10 CH0.0% ",
            ),
        ] {
            let line = second(usage, 80).to_string();
            let expected = format!("{left}0.0%/200k (auto) ");
            assert!(line.starts_with(&expected), "{line}");
        }
    }

    #[test]
    fn the_model_gives_way_to_the_tokens() {
        let usage = Usage {
            input: 150_000,
            ..Usage::default()
        };
        let left = "↑150k 75.0%/200k (auto)";
        for (width, expected) in [
            (40, format!("{left}  opus-5-6 • high")),
            (39, format!("{left}  opus-5-6 • ...")),
        ] {
            assert_eq!(second(usage, width).to_string(), expected);
        }
        // The left side fits exactly, so it keeps its colours.
        let exact = second(usage, left.chars().count());
        assert_eq!(exact.to_string(), left);
        assert_eq!(exact.spans[0].style.fg, Some(theme::DIM));
        assert_eq!(exact.spans[1].style.fg, Some(theme::WARNING));
    }

    #[test]
    fn a_context_near_its_limit_warns() {
        for (input, color) in [
            (140_000, theme::DIM),
            (140_200, theme::WARNING),
            (180_000, theme::WARNING),
            (180_200, theme::ERROR),
        ] {
            let usage = Usage {
                input,
                ..Usage::default()
            };
            let line = second(usage, 80);
            assert_eq!(line.spans[1].style.fg, Some(color), "{input}");
        }
    }

    #[test]
    fn the_cost_follows_the_tokens() {
        let footer = Footer {
            cost: Cost {
                spent: Money(420_000),
                priced: 2,
                unpriced: 1,
            },
            subscription: true,
            ..footer()
        };
        let mut totals = Totals::default();
        totals.add(Usage {
            input: 1200,
            output: 300,
            cache_read: 46_000,
            cache_write: 2000,
        });
        for (width, expected) in [
            (40, "↑1.2k ↓300 R46k W2.0k CH93.4% $0.42+ ..."),
            (80, ""),
            (200, ""),
        ] {
            let [_, second] = lines(&footer, &totals, width);
            let second = second.to_string();
            assert!(second.starts_with(expected), "{second}");
            assert!(second.chars().count() <= width, "{second}");
            if width > 40 {
                let left = "↑1.2k ↓300 R46k W2.0k CH93.4% $0.42+ (sub) 24.7%/200k (auto)";
                assert!(second.starts_with(left), "{second}");
                assert!(second.ends_with("opus-5-6 • high"), "{second}");
            }
        }
    }

    #[test]
    fn the_context_is_unknown_after_a_compaction() {
        let mut totals = Totals::default();
        totals.compacted();
        let [_, second] = lines(&footer(), &totals, 80);
        assert!(second.to_string().starts_with("?/200k (auto) "), "{second}");
    }
}
