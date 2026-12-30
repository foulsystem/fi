// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tables among the results, in place of the prompt.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::style::Modifier;

use super::Window;
use crate::{Command, TableCell, TableData, Update};

/// A table whose cells are ordered by the number beside them.
fn table(command: &str, columns: &[&str], rows: &[&[Option<(&str, usize)>]]) -> TableData {
    let cell = |&cell: &Option<(&str, usize)>| {
        cell.map(|(text, order)| TableCell {
            text: text.to_owned(),
            order,
        })
    };
    TableData {
        command: command.to_owned(),
        columns: columns.iter().map(|&name| name.to_owned()).collect(),
        rows: rows
            .iter()
            .map(|row| row.iter().map(cell).collect())
            .collect(),
    }
}

/// Files and their sizes, two of one size and one without.
fn files() -> TableData {
    table(
        "ls",
        &["name", "size"],
        &[
            &[Some(("b", 1)), Some(("20", 1))],
            &[Some(("c", 2)), None],
            &[Some(("a", 0)), Some(("3", 0))],
            &[Some(("d", 3)), Some(("20", 1))],
        ],
    )
}

fn numbered(count: usize) -> TableData {
    let rows = (0..count).map(|n| {
        vec![Some(TableCell {
            text: format!("row {n}"),
            order: n,
        })]
    });
    TableData {
        command: "seq".to_owned(),
        columns: vec!["n".to_owned()],
        rows: rows.collect(),
    }
}

fn open(width: u16, tables: Vec<TableData>) -> Window {
    let mut window = Window::new(width, 24);
    window.update(Update::Working(true));
    window.write("/table");
    let command = window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(command, Some(Command::Tables));
    window.update(Update::Tables(tables));
    window
}

/// The rows from the title of the table on.
fn shown(window: &mut Window) -> Vec<String> {
    let screen = window.screen();
    let title = screen.iter().position(|row| row.starts_with("Table "));
    let from = title.expect("no table is shown");
    let rows = screen.into_iter().skip(from);
    rows.take_while(|row| !row.starts_with('─')).collect()
}

/// The names in the first column, in the order shown.
fn names(window: &mut Window) -> String {
    let rows = shown(window);
    let body = &rows[2..rows.len() - 1];
    body.iter().filter_map(|row| row.chars().nth(2)).collect()
}

#[test]
fn the_last_table_is_shown_and_p_and_n_go_to_the_others() {
    for width in [80, 30] {
        let other = table("ps", &["pid"], &[&[Some(("1", 0))]]);
        let mut window = open(width, vec![other, files()]);
        assert_eq!(
            shown(&mut window)[..6],
            [
                "Table 2 of 2: ls",
                "  name    size",
                "→ b       20",
                "  c",
                "  a       3",
                "  d       20",
            ]
        );
        window.key(KeyCode::Char('n'));
        assert_eq!(shown(&mut window)[0], "Table 2 of 2: ls");
        window.key(KeyCode::Char('p'));
        assert_eq!(
            shown(&mut window)[..3],
            ["Table 1 of 2: ps", "  pid", "→ 1"]
        );
        window.key(KeyCode::Char('p'));
        assert_eq!(shown(&mut window)[0], "Table 1 of 2: ps");
        window.key(KeyCode::Char('n'));
        assert_eq!(shown(&mut window)[0], "Table 2 of 2: ls");
        assert!(window.key(KeyCode::Esc).is_empty());
        assert!(!window.text().contains("Table"));
    }
}

#[test]
fn a_sort_reverses_and_gives_back_the_first_order() {
    for width in [80, 30] {
        let mut window = open(width, vec![files()]);
        assert_eq!(names(&mut window), "bcad");
        window.key(KeyCode::Right);
        window.key(KeyCode::Char('s'));
        // The equal ones keep their order, and the empty one is last.
        assert_eq!(names(&mut window), "abdc");
        assert_eq!(shown(&mut window)[1], "  name    size ↑");
        window.key(KeyCode::Char('s'));
        assert_eq!(names(&mut window), "bdac");
        assert_eq!(shown(&mut window)[1], "  name    size ↓");
        window.key(KeyCode::Char('s'));
        assert_eq!(names(&mut window), "bcad");
        assert_eq!(shown(&mut window)[1], "  name    size");

        // Another column starts anew.
        window.key(KeyCode::Char('s'));
        window.key(KeyCode::Left);
        window.key(KeyCode::Char('s'));
        assert_eq!(names(&mut window), "abcd");
        assert_eq!(shown(&mut window)[1], "  name ↑  size");
    }
}

#[test]
fn the_names_stay_on_top_while_the_rows_move() {
    for width in [80, 30] {
        let mut window = open(width, vec![numbered(100)]);
        let chosen = |window: &mut Window| {
            let rows = shown(window);
            assert_eq!(rows[1], "  n");
            rows.into_iter()
                .find_map(|row| row.strip_prefix("→ ").map(str::to_owned))
                .unwrap()
        };
        let page = shown(&mut window).len() - 3;
        assert_eq!(chosen(&mut window), "row 0");
        window.key(KeyCode::Up);
        assert_eq!(chosen(&mut window), "row 0");
        window.key(KeyCode::Down);
        window.key(KeyCode::Down);
        window.key(KeyCode::Up);
        assert_eq!(chosen(&mut window), "row 1");
        window.key(KeyCode::PageDown);
        assert_eq!(chosen(&mut window), format!("row {}", 1 + page));
        window.key(KeyCode::PageUp);
        assert_eq!(chosen(&mut window), "row 1");
        window.key(KeyCode::End);
        assert_eq!(chosen(&mut window), "row 99");
        window.key(KeyCode::Down);
        window.key(KeyCode::PageDown);
        assert_eq!(chosen(&mut window), "row 99");
        assert_eq!(shown(&mut window).len(), page + 3);
        window.key(KeyCode::Home);
        assert_eq!(chosen(&mut window), "row 0");

        // In the middle of the rows shown, away from both ends.
        for _ in 0_u32..50 {
            window.key(KeyCode::Down);
        }
        let rows = shown(&mut window);
        assert_eq!(rows[2 + page / 2], "→ row 50", "{rows:?}");
    }
}

#[test]
fn only_the_chosen_cell_is_reversed() {
    let cells = table(
        "c",
        &["a", "b"],
        &[
            &[Some(("north", 0)), Some(("east", 0))],
            &[Some(("south", 0)), Some(("west", 0))],
        ],
    );
    let mut window = open(80, vec![cells]);
    window.key(KeyCode::Right);
    let reversed = ["north", "east", "south", "west"].map(|name| {
        let (x, y) = window.place(name);
        window.draw();
        let buffer = window.terminal.backend().buffer();
        buffer[(x, y)].modifier.contains(Modifier::REVERSED)
    });
    assert_eq!(reversed, [false, true, false, false]);
}

#[test]
fn a_column_is_scrolled_only_as_far_as_the_chosen_one_needs() {
    let cells = table(
        "c",
        &["aaaaaaaa", "bbbbbbbb", "cccccccc", "dddddddd"],
        &[&[None, None, None, None]],
    );
    // Room for two of them, with the space between them.
    let mut window = open(24, vec![cells]);
    for _ in 0_u32..2 {
        window.key(KeyCode::Right);
    }
    assert_eq!(shown(&mut window)[1], "  bbbbbbbb    cccccccc");
}

#[test]
fn a_column_is_as_wide_as_its_cells_and_at_most_40_and_the_chosen_one_is_in_view() {
    let long = "x".repeat(60);
    let wide = || {
        table(
            "w",
            &["first", "long", "a much longer name"],
            &[&[Some(("1", 0)), Some((long.as_str(), 0)), Some(("end", 0))]],
        )
    };
    let mut window = open(80, vec![wide()]);
    let cut = format!("{}...", "x".repeat(37));
    assert_eq!(shown(&mut window)[2], format!("→ 1        {cut}  end"));
    let underlined = |window: &mut Window, name: &str| {
        let (x, y) = window.place(name);
        window.draw();
        let buffer = window.terminal.backend().buffer();
        buffer[(x, y)].modifier.contains(Modifier::UNDERLINED)
    };
    assert!(underlined(&mut window, "first"));
    window.key(KeyCode::Right);
    assert!(underlined(&mut window, "long"));
    assert!(!underlined(&mut window, "first"));

    let mut window = open(30, vec![wide()]);
    assert_eq!(shown(&mut window)[1], "  first    long");
    // Cut where the window ends.
    assert_eq!(
        shown(&mut window)[2],
        format!("→ 1        {}...", "x".repeat(16))
    );
    window.key(KeyCode::Right);
    assert_eq!(shown(&mut window)[1], "  long");
    window.key(KeyCode::Right);
    window.key(KeyCode::Right);
    assert_eq!(shown(&mut window)[1], "  a much longer name");
    assert_eq!(shown(&mut window)[2], "→ end");
    window.key(KeyCode::Left);
    assert_eq!(shown(&mut window)[1], "  long");
    window.key(KeyCode::Left);
    assert_eq!(shown(&mut window)[1], "  first    long");
}

#[test]
fn enter_shows_the_whole_of_a_cell() {
    let long = (0_u32..40).map(|n| format!("line {n}")).collect::<Vec<_>>();
    let long = long.join("\n");
    for width in [80, 30] {
        let cells = table("c", &["text", "none"], &[&[Some((long.as_str(), 0)), None]]);
        let mut window = open(width, vec![cells]);
        assert!(window.key(KeyCode::Enter).is_empty());
        let rows = shown(&mut window);
        assert_eq!(
            rows[..4],
            ["Table 1 of 1: c", "text, row 1", " line 0", " line 1"]
        );
        assert_eq!(
            rows.last().map(String::as_str),
            Some("↑↓ scroll  enter/esc back")
        );
        window.key(KeyCode::Down);
        assert_eq!(shown(&mut window)[2], " line 1");
        window.key(KeyCode::Up);
        assert_eq!(shown(&mut window)[2], " line 0");
        window.key(KeyCode::PageDown);
        assert_ne!(shown(&mut window)[2], " line 0");
        window.key(KeyCode::PageUp);
        assert_eq!(shown(&mut window)[2], " line 0");
        window.key(KeyCode::End);
        let rows = shown(&mut window);
        assert_eq!(rows[rows.len() - 2], " line 39");
        window.key(KeyCode::Home);
        assert_eq!(shown(&mut window)[2], " line 0");
        // Other keys do nothing there.
        window.key(KeyCode::Char('s'));
        assert_eq!(shown(&mut window)[2], " line 0");

        window.key(KeyCode::Enter);
        let header = shown(&mut window).swap_remove(1);
        let none = if width == 80 { " none" } else { "  text" };
        assert!(header.ends_with(none), "{header}");
        window.key(KeyCode::Right);
        window.key(KeyCode::Enter);
        assert_eq!(shown(&mut window)[1..3], ["none, row 1", " empty"]);
        // Esc leaves the cell before it closes the table.
        window.key(KeyCode::Esc);
        assert!(shown(&mut window)[2].starts_with('→'));
        window.key(KeyCode::Esc);
        assert!(!window.text().contains("Table"));
    }
}

#[test]
fn control_characters_in_names_cells_and_commands_are_not_shown() {
    for width in [80, 30] {
        let dirty = table(
            "a\x1b[2J\nb",
            &["x\ty\x07"],
            &[&[Some(("1\n2\x1b[31m3", 0))]],
        );
        let mut window = open(width, vec![dirty]);
        assert_eq!(
            shown(&mut window)[..3],
            ["Table 1 of 1: a b", "  x   y", "→ 1 23"]
        );
        window.key(KeyCode::Enter);
        assert_eq!(shown(&mut window)[1..4], ["x   y, row 1", " 1", " 23"]);
    }
}

#[test]
fn nothing_is_opened_without_a_table_or_over_something_else() {
    let mut window = open(80, Vec::new());
    assert!(!window.text().contains("Table"));
    // It is at the prompt still.
    window.write("x");
    assert_eq!(window.app.prompt.text(), "x");

    let mut window = Window::new(80, 24);
    window.write("/model");
    window.key(KeyCode::Enter);
    window.update(Update::Tables(vec![files()]));
    assert!(!window.text().contains("Table"));
}

#[test]
fn a_table_of_100000_rows_opens_moves_and_sorts() {
    let table = numbered(100_000);
    let mut window = Window::new(80, 24);
    let started = Instant::now();
    // Few rounds: AddressSanitizer makes each about eight times slower.
    for _ in 0_u32..4 {
        window.update(Update::Tables(vec![table.clone()]));
        window.key(KeyCode::End);
        window.key(KeyCode::PageUp);
        window.key(KeyCode::Char('s'));
        window.key(KeyCode::Char('s'));
        window.key(KeyCode::Esc);
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}
