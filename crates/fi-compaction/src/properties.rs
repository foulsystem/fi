// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What holds for any items.

use proptest::prelude::*;

use crate::{Item, Kind, view};

/// Which [`Kind`], whether it starts a new entry, and its text, with neither `#` nor `[`, so that
/// no line of it reads as one of the view's own.
fn generated() -> impl Strategy<Value = Vec<(u8, bool, String)>> {
    let text = prop::collection::vec(
        prop::sample::select(vec!['a', 'é', '€', '𝄞', ' ', '\n']),
        0..40,
    )
    .prop_flat_map(|characters| {
        let unit: String = characters.into_iter().collect();
        (Just(unit), 0..80_usize)
    })
    .prop_map(|(unit, times)| unit.repeat(times));
    prop::collection::vec((0..4_u8, any::<bool>(), text), 1..40)
}

/// The items, each text starting with its index between angle brackets.
fn texts(generated: &[(u8, bool, String)]) -> Vec<String> {
    generated
        .iter()
        .enumerate()
        .map(|(index, item)| format!("<{index}>{}", item.2))
        .collect()
}

fn items<'a>(generated: &[(u8, bool, String)], texts: &'a [String]) -> Vec<Item<'a>> {
    let mut id = 1;
    generated
        .iter()
        .zip(texts)
        .map(|(&(kind, next, _), text)| {
            id += i64::from(next);
            let kind = match kind {
                0 => Kind::User(text),
                1 => Kind::Assistant(text),
                2 => Kind::Call {
                    name: text,
                    input: text,
                    failed: false,
                },
                _ => Kind::Output(text),
            };
            Item { id, kind }
        })
        .collect()
}

/// The numbers under a heading of `view`, and the ranges of the lines about what is left out.
fn numbers(view: &str) -> (Vec<i64>, Vec<(i64, i64)>) {
    let number = |word: &str| word.strip_prefix('#')?.parse::<i64>().ok();
    let shown = view
        .lines()
        .filter_map(|line| number(line.split(' ').next()?))
        .collect();
    let left_out = view
        .lines()
        .filter_map(|line| {
            let range = line.strip_prefix("[left out: ")?.strip_suffix(']')?;
            let (from, to) = range.split_once(" to ").unwrap_or((range, range));
            Some((number(from)?, number(to)?))
        })
        .collect();
    (shown, left_out)
}

proptest! {
    #[test]
    fn a_view_keeps_its_limit_and_accounts_for_every_entry(
        generated in generated(),
        max_bytes in 4096..20_000_usize,
    ) {
        let texts = texts(&generated);
        let items = items(&generated, &texts);
        let view = view(&items, max_bytes);
        prop_assert!(view.len() <= max_bytes, "{} bytes", view.len());

        let is_shown = |index: usize| view.contains(&format!("<{index}>"));
        let is = |wanted: u8| move |&(kind, _, _): &(u8, bool, String)| kind == wanted;
        let first = generated.iter().position(is(0));
        let last = generated.iter().rposition(is(0));
        let output = generated.iter().rposition(is(3));
        for index in [first, last, output].into_iter().flatten() {
            prop_assert!(is_shown(index), "<{index}> is missing");
        }
        // The rest gets room once all the user said has it.
        let (users, rest): (Vec<_>, Vec<_>) = generated
            .iter()
            .map(|&(kind, _, _)| kind)
            .enumerate()
            .filter(|&(_, kind)| kind != 3)
            .partition(|&(_, kind)| kind == 0);
        prop_assert!(
            users.iter().all(|&(index, _)| is_shown(index))
                || !rest.iter().any(|&(index, _)| is_shown(index))
        );

        let (shown, left_out) = numbers(&view);
        for item in &items {
            let in_range = left_out.iter().any(|&(from, to)| (from..=to).contains(&item.id));
            prop_assert!(shown.contains(&item.id) || in_range, "#{} is missing", item.id);
        }
    }

    #[test]
    fn no_items_make_it_panic(generated in generated(), max_bytes in 0..10_000_usize) {
        let texts = texts(&generated);
        let _view: String = view(&items(&generated, &texts), max_bytes);
    }
}
