// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The two lines below the prompt: the directory, then the tokens and the model.

use std::time::{Duration, SystemTime};

use fi_core::{Cost, Effort, Quota, Usage};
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
    /// Whether the next prompt asks for fast mode.
    pub fast: bool,
    /// The size of the context at which it is compacted.
    pub limit: u64,
    /// The same, for a prompt sent when the cache does not hold it.
    pub idle_limit: u64,
    /// What the requests of the session cost.
    pub cost: Cost,
    /// Whether they are paid by a subscription.
    pub subscription: bool,
    /// How much of the subscription is used, when it is known.
    pub quota: Option<Quota>,
    /// Until when the cache of the model holds the conversation. `None` before its first response
    /// in it.
    pub cache: Option<SystemTime>,
    /// How many sessions work for this one. `None` when fi cannot run any.
    pub children: Option<usize>,
}

impl Footer {
    /// The size at which a context of `tokens` is compacted, if a prompt is sent at `wall`.
    pub(crate) fn limit_at(&self, tokens: Option<u64>, wall: SystemTime) -> u64 {
        let warm = self.cache.is_some_and(|until| until > wall);
        // A context without a response is never compacted.
        if warm || tokens.is_none_or(|tokens| tokens == 0) {
            self.limit
        } else {
            self.limit.min(self.idle_limit)
        }
    }
}

impl Default for Footer {
    fn default() -> Self {
        Self {
            directory: String::new(),
            branch: None,
            model: String::new(),
            effort: Effort::High,
            fast: false,
            limit: 0,
            idle_limit: 0,
            cost: Cost::default(),
            subscription: false,
            quota: None,
            cache: None,
            children: None,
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
pub(crate) fn short(tokens: u64) -> String {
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

const MINUTE: Duration = Duration::from_secs(60);

/// How long after `wall` the time the cache still holds reads otherwise, a started minute
/// counted whole. `None` once it holds no more.
pub(crate) fn cache_change(until: SystemTime, wall: SystemTime) -> Option<Duration> {
    let left = until.duration_since(wall).ok()?;
    if left.is_zero() {
        return None;
    }
    match u64::try_from(left.as_nanos() % MINUTE.as_nanos()) {
        Ok(0) | Err(_) => Some(MINUTE),
        Ok(part) => Some(Duration::from_nanos(part)),
    }
}

fn cache(until: SystemTime, wall: SystemTime) -> String {
    let left = until.duration_since(wall).unwrap_or_default();
    match left.as_nanos().div_ceil(MINUTE.as_nanos()) {
        0 => " cache expired".to_owned(),
        minutes => format!(" cache {minutes}m"),
    }
}

/// The lines of the footer in a window of `width` at the time `wall`.
pub(crate) fn lines(
    footer: &Footer,
    totals: &Totals,
    width: usize,
    wall: SystemTime,
) -> [Line<'static>; 2] {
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
        let percent = |thousandths: u64| thousandths.saturating_add(5) / 10;
        let paid = match footer.quota {
            _ if !footer.subscription => String::new(),
            None => " (sub)".to_owned(),
            Some(quota) => format!(
                " (sub 5h {}% 7d {}%)",
                percent(quota.five_hours),
                percent(quota.seven_days)
            ),
        };
        parts.push(format!("{cost}{paid}"));
    }
    match footer.children {
        None | Some(0) => {}
        Some(1) => parts.push("1 agent".to_owned()),
        Some(count) => parts.push(format!("{count} agents")),
    }
    let mut left = parts.join(" ");
    if !left.is_empty() {
        left.push(' ');
    }

    let limit = footer.limit_at(totals.context, wall);
    let share = totals
        .context
        .and_then(|context| context.saturating_mul(1000).checked_div(limit));
    let percent = match share {
        Some(share) => format!("{}.{}%", share / 10, share % 10),
        None => "?".to_owned(),
    };
    let context = format!("{percent}/{} (auto)", short(limit));
    let color = match share {
        Some(901..) => theme::ERROR,
        Some(701..) => theme::WARNING,
        Some(_) | None => theme::DIM,
    };

    let cache = footer
        .cache
        .map_or_else(String::new, |until| cache(until, wall));

    // The right side gives way to the left one, which is cut only when it does not fit alone. Fast
    // mode is said first, as it doubles the price.
    let speed = if footer.fast { "fast • " } else { "" };
    let right = format!("{speed}{} • {}", clean(&footer.model), footer.effort.name());
    let used = left.width() + context.width() + cache.width();
    if used > width {
        left = truncate(&format!("{left}{context}{cache}"), width);
        return [
            Line::styled(place, dim),
            Line::styled(left, dim.patch(Style::new().fg(color))),
        ];
    }
    let right = truncate(&right.replace('\n', " "), width.saturating_sub(used + 2));
    let space = width.saturating_sub(used + right.width());
    let line = Line::from(vec![
        Span::styled(left, dim),
        Span::styled(context, Style::new().fg(color)),
        Span::styled(cache, dim),
        Span::styled(format!("{}{right}", " ".repeat(space)), dim),
    ]);
    [Line::styled(place, dim), line]
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use fi_core::{Cost, Money, Quota, Usage};
    use ratatui::text::Line;

    use super::{Footer, Totals, cache_change, lines, short};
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
            idle_limit: 200_000,
            ..Footer::default()
        }
    }

    #[test]
    fn the_context_is_shown_against_the_idle_limit_once_the_cache_is_cold() {
        let mut used = Totals::default();
        used.add(Usage {
            input: 139_000,
            ..Usage::default()
        });
        let mut compacted = used;
        compacted.compacted();
        let until = UNIX_EPOCH + Duration::from_hours(1);
        let before = until - Duration::from_secs(1);
        for (totals, cache, wall, expected) in [
            (used, Some(until), before, "69.5%/200k (auto) cache 1m "),
            (
                used,
                Some(until),
                until,
                "139.0%/100k (auto) cache expired ",
            ),
            // A model that was not sent the context yet.
            (used, None, before, "139.0%/100k (auto) "),
            (compacted, None, before, "?/200k (auto) "),
            (Totals::default(), None, before, "0.0%/200k (auto) "),
        ] {
            let footer = Footer {
                idle_limit: 100_000,
                cache,
                ..footer()
            };
            let [_, second] = lines(&footer, &totals, 80, wall);
            assert!(second.to_string().contains(expected), "{second}");
        }
    }

    /// The line of the tokens and the model in `width` columns, after responses that took `usage`.
    fn second(usage: Usage, width: usize) -> Line<'static> {
        let mut totals = Totals::default();
        totals.add(usage);
        let [_, second] = lines(&footer(), &totals, width, UNIX_EPOCH);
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
            fast: false,
        });
        for (width, expected) in [
            (40, "↑1.2k ↓300 R46k W2.0k CH93.4% $0.42+ ..."),
            (80, ""),
            (200, ""),
        ] {
            let [_, second] = lines(&footer, &totals, width, UNIX_EPOCH);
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
    fn fast_mode_is_said_before_the_model() {
        let footer = Footer {
            fast: true,
            ..footer()
        };
        let [_, second] = lines(&footer, &Totals::default(), 80, UNIX_EPOCH);
        let second = second.to_string();
        assert!(second.ends_with(" fast • opus-5-6 • high"), "{second}");
    }

    #[test]
    fn the_quota_is_shown_with_a_subscription() {
        let quota = Quota {
            five_hours: 20,
            seven_days: 915,
        };
        for (subscription, quota, expected) in [
            (true, Some(quota), "$0.42 (sub 5h 2% 7d 92%) "),
            (true, None, "$0.42 (sub) "),
            (false, Some(quota), "$0.42 0.0%"),
        ] {
            let footer = Footer {
                cost: Cost {
                    spent: Money(420_000),
                    priced: 1,
                    unpriced: 0,
                },
                subscription,
                quota,
                ..footer()
            };
            let [_, second] = lines(&footer, &Totals::default(), 80, UNIX_EPOCH);
            assert!(second.to_string().starts_with(expected), "{second}");
        }
    }

    #[test]
    fn the_context_is_unknown_after_a_compaction() {
        let mut totals = Totals::default();
        totals.compacted();
        let [_, second] = lines(&footer(), &totals, 80, UNIX_EPOCH);
        assert!(second.to_string().starts_with("?/200k (auto) "), "{second}");
    }

    /// The line of the tokens in `width` columns, `left` before the cache expires.
    fn cached(left: Duration, width: usize) -> String {
        let until = UNIX_EPOCH + Duration::from_hours(1);
        let footer = Footer {
            cache: Some(until),
            ..footer()
        };
        let [_, second] = lines(&footer, &Totals::default(), width, until - left);
        second.to_string()
    }

    #[test]
    fn the_time_the_cache_holds_follows_the_context() {
        let second = Duration::from_secs(1);
        let minute = Duration::from_mins(1);
        for (left, expected) in [
            (Duration::from_hours(1), "cache 60m"),
            (52 * minute, "cache 52m"),
            (51 * minute + second, "cache 52m"),
            (51 * minute, "cache 51m"),
            (second, "cache 1m"),
            (Duration::ZERO, "cache expired"),
        ] {
            let line = cached(left, 80);
            let expected = format!("0.0%/200k (auto) {expected} ");
            assert!(line.starts_with(&expected), "{line}");
            assert!(line.ends_with(" opus-5-6 • high"), "{line}");
        }
        let past = SystemTime::now();
        let footer = Footer {
            cache: Some(UNIX_EPOCH),
            ..footer()
        };
        let [_, line] = lines(&footer, &Totals::default(), 80, past);
        assert!(line.to_string().contains("cache expired"), "{line}");
    }

    #[test]
    fn the_cache_is_cut_after_the_context() {
        let left = Duration::from_mins(52);
        assert_eq!(cached(left, 30), "0.0%/200k (auto) cache 52m  ..");
        assert_eq!(cached(left, 26), "0.0%/200k (auto) cache 52m");
        assert_eq!(cached(left, 25), "0.0%/200k (auto) cache...");
    }

    #[test]
    fn the_footer_changes_at_each_minute_until_the_cache_expires() {
        let until = UNIX_EPOCH + Duration::from_hours(1);
        let second = Duration::from_secs(1);
        let minute = Duration::from_mins(1);
        for (left, change) in [
            (52 * minute, Some(minute)),
            (51 * minute + second, Some(second)),
            (second, Some(second)),
            (Duration::ZERO, None),
        ] {
            assert_eq!(cache_change(until, until - left), change, "{left:?}");
        }
        assert_eq!(cache_change(until, until + second), None);
    }
}
