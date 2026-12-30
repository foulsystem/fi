// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What changed in the files, and the comments on it.

use std::time::{Duration, Instant};

use crossterm::event::{Event as Input, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::style::Color;

use super::Window;
use crate::{ReviewFile, ReviewKind, ReviewLine, ReviewSign, Update, theme};

const KEYS: &str = "↑↓ move  n/p file  enter comment  esc close";

fn line(sign: ReviewSign, number: u32, text: &str) -> ReviewLine {
    ReviewLine {
        sign,
        number,
        text: text.to_owned(),
    }
}

fn file(path: &str, kind: ReviewKind, hunks: Vec<Vec<ReviewLine>>) -> ReviewFile {
    ReviewFile {
        path: path.to_owned(),
        from: None,
        kind,
        hunks: Some(hunks),
    }
}

/// Two files of two parts each. Their rows are numbered from 0 to 14, with the gaps at 5 and 12.
fn files() -> Vec<ReviewFile> {
    use ReviewSign::{Added, Removed, Same};

    let app = file(
        "src/app.rs",
        ReviewKind::Modified,
        vec![
            vec![
                line(Same, 1, "fn main() {"),
                line(Removed, 2, "    let a = 1;"),
                line(Added, 2, "    let row = 1;"),
                line(Same, 3, "}"),
            ],
            vec![
                line(Same, 40, "fn other() {"),
                line(Added, 41, "    done();"),
                line(Same, 42, "}"),
            ],
        ],
    );
    let mut readme = file(
        "README.md",
        ReviewKind::Renamed,
        vec![
            vec![line(Same, 1, "# fi"), line(Added, 2, "A minimal agent.")],
            vec![line(Removed, 10, "old"), line(Same, 10, "end")],
        ],
    );
    readme.from = Some("READ.md".to_owned());
    vec![app, readme]
}

/// A window that shows the review of `files`.
fn reviewing(width: u16, height: u16, files: Vec<ReviewFile>) -> Window {
    let mut window = Window::new(width, height);
    window.update(Update::Review(files));
    window.draw();
    window
}

fn opened(width: u16, height: u16) -> Window {
    reviewing(width, height, files())
}

/// The chosen row, without its sign.
fn chosen(window: &mut Window) -> String {
    let screen = window.screen();
    let mut rows = screen.iter().filter_map(|row| row.strip_prefix("→ "));
    let chosen = rows.next().unwrap_or_default().trim_start().to_owned();
    assert_eq!(rows.next(), None);
    chosen
}

/// Writes `text` as the comment of the chosen row, after what it has.
fn comment(window: &mut Window, text: &str) {
    window.key(KeyCode::Enter);
    window.write(text);
    window.key(KeyCode::Enter);
}

fn wheel(window: &mut Window, kind: MouseEventKind) {
    window.mouse(kind, 0, 1);
}

fn paste(window: &mut Window, text: &str) {
    window.app.input(Input::Paste(text.to_owned()), window.now);
    window.draw();
}

/// The colour of the text that starts with `needle`.
fn color(window: &mut Window, needle: &str) -> Color {
    let at = window.place(needle);
    window.terminal.backend().buffer()[at].fg
}

#[test]
fn the_review_takes_the_window_but_the_footer() {
    let footer: Vec<String> = Window::new(80, 24).screen().split_off(22);
    let mut window = opened(80, 24);
    let screen = window.screen();
    assert_eq!(
        screen[..17],
        [
            "2 files  +3 -2",
            "→ src/app.rs",
            "   1   fn main() {",
            "   2 -     let a = 1;",
            "   2 +     let row = 1;",
            "   3   }",
            "  ⋯",
            "  40   fn other() {",
            "  41 +     done();",
            "  42   }",
            "  READ.md → README.md",
            "   1   # fi",
            "   2 + A minimal agent.",
            "  ⋯",
            "  10 - old",
            "  10   end",
            "",
        ]
    );
    assert_eq!(screen[17..21], ["", "", "", ""]);
    assert_eq!(screen[21], KEYS);
    assert_eq!(screen[22..], footer);

    assert_eq!(color(&mut window, "- old"), theme::DIFF_REMOVED);
    assert_eq!(color(&mut window, "+ A minimal"), theme::DIFF_ADDED);
    assert_eq!(color(&mut window, "fn main"), theme::DIFF_CONTEXT);
    assert_eq!(color(&mut window, "⋯"), theme::DIM);
    assert_eq!(color(&mut window, "→"), theme::ACCENT);
}

#[test]
fn long_lines_are_cut() {
    let mut window = opened(30, 24);
    window.key(KeyCode::Down);
    let screen = window.screen();
    assert_eq!(screen[2], "→  1   fn main() {");
    assert_eq!(screen[12], "   2 + A minimal agent.");
    assert_eq!(screen[21], "↑↓ move  n/p file  enter co...");

    let long = "a line that is much longer than the window";
    let files = vec![file(
        "src/a/very/long/path/of/a/file.rs",
        ReviewKind::Added,
        vec![vec![line(ReviewSign::Added, 1, long)]],
    )];
    let screen = reviewing(30, 24, files).screen();
    assert_eq!(
        screen[..3],
        [
            "1 file  +1 -0",
            "→ src/a/very/long/path/of/a...",
            "  1 + a line that is much l...",
        ]
    );
}

#[test]
fn a_file_says_what_happened_to_it() {
    let files = vec![
        file("new", ReviewKind::Added, Vec::new()),
        file("gone", ReviewKind::Deleted, Vec::new()),
        file("image", ReviewKind::Binary, Vec::new()),
        file("mode", ReviewKind::Modified, vec![Vec::new()]),
        ReviewFile {
            hunks: None,
            ..file("large", ReviewKind::Modified, Vec::new())
        },
    ];
    for width in [80, 30] {
        let screen = reviewing(width, 24, files.clone()).screen();
        assert_eq!(
            screen[..7],
            [
                "5 files  +0 -0",
                "→ new (new)",
                "  gone (deleted)",
                "  image (binary)",
                "  mode",
                "  large (not shown)",
                "",
            ]
        );
    }
}

#[test]
fn without_a_file_nothing_opens() {
    let mut window = Window::new(80, 24);
    let before = window.screen();
    window.update(Update::Review(Vec::new()));
    assert_eq!(window.screen(), before);
    window.write("hello");
    assert_eq!(window.app.prompt.text(), "hello");
}

#[test]
fn the_keys_choose_a_row() {
    for width in [80, 30] {
        let mut window = opened(width, 10);
        for (key, row) in [
            (KeyCode::Up, "src/app.rs"),
            (KeyCode::Down, "1   fn main() {"),
            (KeyCode::Down, "2 -     let a = 1;"),
            (KeyCode::Down, "2 +     let row = 1;"),
            (KeyCode::Down, "3   }"),
            // Over the gap.
            (KeyCode::Down, "40   fn other() {"),
            (KeyCode::Up, "3   }"),
            (KeyCode::End, "10   end"),
            (KeyCode::Down, "10   end"),
            (KeyCode::PageUp, "41 +     done();"),
            (KeyCode::PageDown, "10   end"),
            (KeyCode::PageUp, "41 +     done();"),
            (KeyCode::PageUp, "src/app.rs"),
            (KeyCode::PageUp, "src/app.rs"),
            (KeyCode::PageDown, "41 +     done();"),
            (KeyCode::Home, "src/app.rs"),
            (KeyCode::Char('n'), "READ.md → README.md"),
            (KeyCode::Char('n'), "READ.md → README.md"),
            (KeyCode::Char('p'), "src/app.rs"),
            (KeyCode::Char('p'), "src/app.rs"),
            (KeyCode::End, "10   end"),
            (KeyCode::Char('n'), "10   end"),
            (KeyCode::Char('p'), "src/app.rs"),
            (KeyCode::PageDown, "41 +     done();"),
            (KeyCode::Char('p'), "src/app.rs"),
            // No key of the review.
            (KeyCode::Char('c'), "src/app.rs"),
        ] {
            window.key(key);
            assert_eq!(chosen(&mut window), row, "{width} {key:?}");
        }
    }
}

#[test]
fn the_window_scrolls_to_the_chosen_row() {
    let mut window = opened(80, 10);
    for _ in 0..6_u8 {
        window.key(KeyCode::Down);
    }
    assert_eq!(
        window.screen()[1..7],
        [
            "   2 -     let a = 1;",
            "   2 +     let row = 1;",
            "   3   }",
            "  ⋯",
            "  40   fn other() {",
            "→ 41 +     done();",
        ]
    );
    window.key(KeyCode::Up);
    assert_eq!(window.screen()[5], "→ 40   fn other() {");
    for _ in 0..4_u8 {
        window.key(KeyCode::Up);
    }
    assert_eq!(window.screen()[1], "→  1   fn main() {");
    // The file that `n` and `p` go to is shown from its start.
    window.key(KeyCode::Home);
    window.key(KeyCode::Char('n'));
    assert_eq!(window.screen()[1], "→ READ.md → README.md");
    window.key(KeyCode::Char('p'));
    assert_eq!(window.screen()[1], "→ src/app.rs");
}

#[test]
fn the_wheel_scrolls_and_keeps_a_shown_row_chosen() {
    let mut window = opened(80, 10);
    wheel(&mut window, MouseEventKind::ScrollDown);
    assert_eq!(window.screen()[1], "→  2 +     let row = 1;");
    for _ in 0..5_u8 {
        wheel(&mut window, MouseEventKind::ScrollDown);
    }
    assert_eq!(window.screen()[1], "→ READ.md → README.md");
    assert_eq!(window.screen()[6], "  10   end");
    wheel(&mut window, MouseEventKind::ScrollUp);
    assert_eq!(window.screen()[1], "  40   fn other() {");
    assert_eq!(chosen(&mut window), "READ.md → README.md");
    wheel(&mut window, MouseEventKind::ScrollUp);
    assert_eq!(window.screen()[6], "→ 42   }");
    // The last row of the window is a gap, which cannot be chosen.
    wheel(&mut window, MouseEventKind::ScrollUp);
    assert_eq!(window.screen()[5..7], ["→  3   }", "  ⋯"]);
    // A click does nothing.
    wheel(&mut window, MouseEventKind::Down(MouseButton::Left));
    wheel(&mut window, MouseEventKind::Drag(MouseButton::Left));
    assert_eq!(window.screen()[5], "→  3   }");
}

#[test]
fn comments_show_under_their_line_and_become_the_next_message() {
    for width in [80, 30] {
        let mut window = Window::new(width, 30);
        window.write("and more");
        window.update(Update::Review(files()));
        window.draw();
        comment(&mut window, "Split this.");
        window.key(KeyCode::Down);
        window.key(KeyCode::Down);
        comment(&mut window, "Keep it.");
        window.key(KeyCode::Down);
        comment(&mut window, "Name it.");
        window.key(KeyCode::Down);
        comment(&mut window, "Gone soon.");
        // An empty comment removes it.
        window.key(KeyCode::Enter);
        for _ in 0..10_u8 {
            window.key(KeyCode::Backspace);
        }
        window.write("  ");
        window.key(KeyCode::Enter);
        window.key(KeyCode::Char('n'));
        comment(&mut window, "Is this needed?");
        // It has the comment that is replaced.
        comment(&mut window, "!");
        window.key(KeyCode::End);
        comment(&mut window, "same");
        window.key(KeyCode::Home);
        assert_eq!(
            window.screen()[1..10],
            [
                "→ src/app.rs",
                "  │ Split this.",
                "   1   fn main() {",
                "   2 -     let a = 1;",
                "  │ Keep it.",
                "   2 +     let row = 1;",
                "  │ Name it.",
                "   3   }",
                "  ⋯",
            ]
        );
        assert_eq!(color(&mut window, "│"), theme::WARNING);
        assert_eq!(window.app.prompt.text(), "and more");
        window.key(KeyCode::Esc);
        assert_eq!(
            window.app.prompt.text(),
            "Review of the changes:\n\n\
             src/app.rs\nSplit this.\n\n\
             src/app.rs:2 (removed)\n>     let a = 1;\n\nKeep it.\n\n\
             src/app.rs:2\n>     let row = 1;\n\nName it.\n\n\
             README.md\nIs this needed?!\n\n\
             README.md:10\n> end\n\nsame\n\n\
             and more"
        );
        assert!(window.text().contains("same"));
        assert!(!window.text().contains(KEYS));
    }
}

#[test]
fn the_comment_is_typed_below() {
    let mut window = opened(30, 12);
    window.key(KeyCode::Down);
    window.key(KeyCode::Enter);
    window.write("why");
    assert_eq!(
        window.screen()[..10],
        [
            "2 files  +3 -2",
            "  src/app.rs",
            "→  1   fn main() {",
            "   2 -     let a = 1;",
            "   2 +     let row = 1;",
            "   3   }",
            "──────────────────────────────",
            "why",
            "──────────────────────────────",
            "enter keep  esc cancel",
        ]
    );
    // At most five lines in a small window, and the last row stays in view.
    for _ in 0..8_u8 {
        window.control('j');
    }
    window.write("end");
    let screen = window.screen();
    assert_eq!(screen[1], "→  1   fn main() {");
    assert_eq!(screen[2], "──────────────────────────────");
    assert_eq!(
        screen[7..10],
        ["end", screen[2].as_str(), "enter keep  esc cancel"]
    );
}

#[test]
fn escape_leaves_the_comment_as_it_was() {
    let mut window = opened(80, 24);
    comment(&mut window, "first");
    window.key(KeyCode::Enter);
    window.write(" second");
    window.key(KeyCode::Esc);
    assert_eq!(window.screen()[2], "  │ first");
    window.key(KeyCode::Enter);
    window.control('c');
    assert_eq!(window.screen()[21], KEYS);
    window.control('c');
    assert_eq!(
        window.app.prompt.text(),
        "Review of the changes:\n\nsrc/app.rs\nfirst"
    );

    let mut silent = Window::new(80, 24);
    silent.write("typed");
    silent.update(Update::Review(files()));
    silent.key(KeyCode::Enter);
    silent.write("never kept");
    silent.key(KeyCode::Esc);
    paste(&mut silent, "lost");
    silent.key(KeyCode::Esc);
    assert_eq!(silent.app.prompt.text(), "typed");
}

#[test]
fn a_comment_has_more_than_one_line() {
    let mut window = opened(80, 24);
    window.key(KeyCode::Enter);
    window.write("j");
    window.control('j');
    window.write("c");
    window.press(KeyCode::Enter, KeyModifiers::SHIFT);
    paste(&mut window, "pasted\ntext");
    window.key(KeyCode::Up);
    window.write("!");
    window.key(KeyCode::Enter);
    assert_eq!(
        window.screen()[1..6],
        ["→ src/app.rs", "  │ j", "  │ c", "  │ past!ed", "  │ text",]
    );
}

#[test]
fn a_comment_wraps_and_scrolls_with_its_line() {
    let mut window = opened(30, 10);
    window.key(KeyCode::Down);
    comment(&mut window, "one two three four five six seven eight");
    assert_eq!(
        window.screen()[2..5],
        [
            "→  1   fn main() {",
            "  │ one two three four five",
            "  │ six seven eight",
        ]
    );
    // The lines of the comment count as rows do.
    for _ in 0..4_u8 {
        window.key(KeyCode::Down);
    }
    assert_eq!(window.screen()[1], "  │ six seven eight");
    assert_eq!(window.screen()[6], "→ 40   fn other() {");

    // A comment taller than the window leaves its line at the top.
    window.key(KeyCode::Home);
    window.key(KeyCode::Down);
    window.key(KeyCode::Enter);
    for n in 0..8_u8 {
        window.control('j');
        window.write(&n.to_string());
    }
    window.key(KeyCode::Enter);
    assert_eq!(window.screen()[1], "→  1   fn main() {");
    // The wheel goes through its lines, and it stays chosen.
    wheel(&mut window, MouseEventKind::ScrollDown);
    assert_eq!(window.screen()[1..4], ["  │ 0", "  │ 1", "  │ 2"]);
    wheel(&mut window, MouseEventKind::ScrollUp);
    assert_eq!(window.screen()[1], "→  1   fn main() {");
}

#[test]
fn what_comes_from_outside_is_cleaned_and_a_quote_is_cut() {
    let long = "é".repeat(300);
    let mut dirty = file(
        "a\u{1b}[31m\nb",
        ReviewKind::Renamed,
        vec![vec![
            line(ReviewSign::Added, 7, "x\u{1b}]0;title\u{7}\ty\r"),
            line(ReviewSign::Added, 8, &long),
        ]],
    );
    dirty.from = Some("c\u{9b}\n".to_owned());
    let mut window = reviewing(80, 24, vec![dirty]);
    assert_eq!(window.screen()[1..3], ["→ c  → a b", "  7 + x   y"]);
    window.key(KeyCode::Down);
    comment(&mut window, "one");
    window.key(KeyCode::Down);
    comment(&mut window, "two");
    window.key(KeyCode::Esc);
    let quoted = "é".repeat(200);
    assert_eq!(
        window.app.prompt.text(),
        format!("Review of the changes:\n\na b:7\n> x   y\n\none\n\na b:8\n> {quoted}\n\ntwo")
    );
}

#[test]
fn a_review_closes_the_list_of_commands() {
    let mut window = Window::new(80, 24);
    window.write("/");
    window.update(Update::Review(files()));
    window.key(KeyCode::Esc);
    assert!(!window.text().contains("/resume"));
}

#[test]
fn a_large_review_opens_and_moves_at_once() {
    let lines = (1..=20_000).map(|n| line(ReviewSign::Added, n, "    let row = 1;"));
    let files = vec![file("large", ReviewKind::Added, vec![lines.collect()])];
    let mut window = Window::new(80, 24);
    let start = Instant::now();
    window.update(Update::Review(files));
    // Many moves, so that work on every line at each of them shows, on a slow machine too.
    for _ in 0..20_u8 {
        window.key(KeyCode::End);
        window.draw();
        window.key(KeyCode::Home);
        window.draw();
    }
    let took = start.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
    window.key(KeyCode::End);
    assert_eq!(chosen(&mut window), "20000 +     let row = 1;");
}
