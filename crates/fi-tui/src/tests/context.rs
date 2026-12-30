// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What fills the context, listed in place of the prompt.

use crossterm::event::{KeyCode, KeyModifiers};

use super::Window;
use crate::{Command, ContextRow, Update};

fn row(name: &str, tokens: u64, entries: usize) -> ContextRow {
    ContextRow {
        name: name.to_owned(),
        tokens,
        entries,
    }
}

fn rows() -> Vec<ContextRow> {
    vec![
        row("read src/app.rs", 60_000, 3),
        row("nu: cargo\ntest", 40_000, 1),
        row("system prompt", 18_000, 0),
        row("answers", 100, 2),
    ]
}

/// Opens the list with `/context` and fills it.
fn open(width: u16, compaction: Option<u64>) -> Window {
    let mut window = Window::new(width, 24);
    window.update(Update::Working(true));
    window.write("/context");
    let command = window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(command, Some(Command::Context));
    window.update(Update::Context {
        rows: rows(),
        compaction,
    });
    window
}

/// The rows of the list, from its title on.
fn listed(window: &mut Window) -> Vec<String> {
    let screen = window.screen();
    let title = screen.iter().position(|row| row.starts_with("Context"));
    let from = title.expect("the context is not listed");
    let rows = screen.into_iter().skip(from);
    rows.take_while(|row| !row.starts_with('─')).collect()
}

#[test]
fn each_row_has_its_tokens_its_share_and_its_entries() {
    let mut window = open(80, Some(14_000));
    assert_eq!(
        listed(&mut window),
        [
            "Context: 118k of 200k (auto), 59%",
            "a compaction now: about 14k",
            ">",
            "→   read src/app.rs  60k  51%  3 entries",
            "    nu: cargo test   40k  34%  1 entry",
            "    system prompt    18k  15%",
            "    answers          100  <1%  2 entries",
            "↑↓ move  enter/esc close",
        ]
    );
    let mut narrow = open(30, None);
    assert_eq!(
        listed(&mut narrow),
        [
            "Context: 118k of 200k (auto...",
            ">",
            "→   read src/...  60k  51% ...",
            "    nu: cargo...  40k  34% ...",
            "    system pr...  18k  15%",
            "    answers       100  <1% ...",
            "↑↓ move  enter/esc close",
        ]
    );
}

#[test]
fn it_takes_half_of_the_window() {
    for (height, shown) in [(40, 14), (24, 6), (1, 0)] {
        let mut window = Window::new(80, height);
        window.write("/context");
        window.command(KeyCode::Enter, KeyModifiers::NONE);
        window.update(Update::Context {
            rows: (0..30_u8)
                .map(|n| row(&format!("file {n}"), 10, 1))
                .collect(),
            compaction: None,
        });
        let screen = window.screen();
        let rows = screen
            .iter()
            .filter(|line| line.contains("  file "))
            .count();
        assert_eq!(rows, shown, "at {height} rows");
    }
}

#[test]
fn it_is_open_before_it_is_filled_and_keeps_its_row_when_filled_again() {
    let mut window = Window::new(80, 24);
    window.write("/context");
    window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(listed(&mut window)[0], "Context");

    let fill = |window: &mut Window, rows| {
        window.update(Update::Context {
            rows,
            compaction: None,
        });
    };
    fill(&mut window, rows());
    window.key(KeyCode::Down);
    let mut again = rows();
    again.rotate_right(1);
    again.push(row("nothing", 0, 0));
    fill(&mut window, again);
    let listed = listed(&mut window);
    let taken = listed.iter().find(|row| row.starts_with('→')).unwrap();
    assert!(taken.contains("nu: cargo test"), "{taken}");
    let nothing = listed.iter().find(|row| row.contains("nothing")).unwrap();
    assert!(nothing.ends_with("0    0%"), "{nothing}");
}

#[test]
fn it_is_filtered_and_enter_only_closes_it() {
    for width in [80, 30] {
        let mut window = open(width, None);
        window.write("cargo");
        let rows = listed(&mut window);
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert!(rows[2].starts_with("→   nu: cargo"), "{rows:?}");
        assert!(window.key(KeyCode::Enter).is_empty());
        assert!(!window.text().contains("Context:"));
    }
}
