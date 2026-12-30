// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tree of a session and the lists of sessions and of models.

use std::time::{Duration, Instant};

use crossterm::event::{Event as Input, KeyCode, KeyModifiers};
use fi_core::{CallId, Compaction, Content, Effort, Entry, ToolResult, Usage};
use serde_json::json;

use super::Window;
use crate::{Command, ModelRow, SessionRow, TreeEntry, Update, app::Effect};

const WIDTHS: [u16; 2] = [80, 30];

fn user(text: &str) -> Entry {
    Entry::User(vec![Content::Text(text.to_owned())])
}

/// A response that holds `part`, read as stored: `native` holds any JSON.
fn response(part: &serde_json::Value) -> Entry {
    let response = json!({"assistant": {
        "origin": {"provider": "p", "model": "m"},
        "parts": [part],
        "native": null,
        "usage": Usage::default(),
    }});
    serde_json::from_str(&response.to_string()).unwrap()
}

fn answer(text: &str) -> Entry {
    response(&json!({ "text": text }))
}

fn read(id: &str, path: &str) -> Entry {
    response(&json!({"call": {"id": id, "name": "read", "input": {"path": path}}}))
}

fn results(id: &str) -> Entry {
    Entry::Results(vec![ToolResult {
        call: CallId::new(id),
        content: vec![Content::Text("text".to_owned())],
        failed: false,
    }])
}

fn stored(entries: Vec<(i64, Option<i64>, Entry)>) -> Vec<TreeEntry> {
    let stored = entries.into_iter();
    stored
        .map(|(id, parent, entry)| TreeEntry { id, parent, entry })
        .collect()
}

/// Two branches after the first answer, one of which forks again, and a second root.
fn entries() -> Vec<TreeEntry> {
    stored(vec![
        (1, None, user("start")),
        (2, Some(1), Entry::Effort(Effort::High)),
        (3, Some(2), answer("hello")),
        (4, Some(3), user("left")),
        (5, Some(4), read("a", "src/a.rs")),
        (6, Some(5), results("a")),
        (7, Some(6), answer("done left")),
        (8, Some(3), user("right")),
        (9, Some(8), answer("done right")),
        (10, Some(9), user("deeper")),
        (11, Some(9), user("wider")),
        (12, None, user("another start")),
        (
            13,
            Some(12),
            Entry::Compaction(Compaction::View("s".to_owned())),
        ),
    ])
}

/// A window with the tree open on `entries`, standing at `head`.
fn tree(width: u16, entries: Vec<TreeEntry>, head: Option<i64>) -> Window {
    let mut window = Window::new(width, 40);
    window.write("/tree");
    let asked = window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(asked, Some(Command::Tree));
    window.update(Update::Tree { entries, head });
    window
}

/// The rows of what is open, between what is typed and the keys.
fn rows(window: &mut Window) -> Vec<String> {
    let screen = window.screen();
    let typed = screen.iter().position(|row| row.starts_with('>'));
    let keys = screen.iter().position(|row| row.contains("↑↓ move"));
    let (Some(typed), Some(keys)) = (typed, keys) else {
        return Vec::new();
    };
    screen[typed + 1..keys].to_vec()
}

fn chosen(window: &mut Window) -> String {
    let rows = rows(window);
    let chosen = rows.into_iter().find(|row| row.contains("→ "));
    chosen.unwrap_or_default()
}

fn alt(window: &mut Window, code: KeyCode) {
    window.press(code, KeyModifiers::ALT);
}

#[test]
fn the_tree_draws_its_branches_and_opens_where_the_session_stands() {
    let mut window = tree(80, entries(), Some(7));
    assert_eq!(
        rows(&mut window),
        [
            "  • user: start",
            "  • assistant: hello",
            "  ├─ • user: left",
            "  │  • read: src/a.rs",
            "→ │  • assistant: done left",
            "  └─ user: right",
            "     assistant: done right",
            "     ├─ user: deeper",
            "     └─ user: wider",
            "  user: another start",
            "  compaction",
        ]
    );
    assert!(window.text().contains("Session tree"));
    // At 30 columns the rows are cut, and the deep ones keep their entry.
    let mut narrow = tree(30, entries(), Some(7));
    assert!(
        rows(&mut narrow)
            .iter()
            .any(|row| row.contains("user: deeper"))
    );
    assert!(
        rows(&mut narrow)
            .iter()
            .all(|row| row.chars().count() <= 30)
    );
}

#[test]
fn each_filter_shows_its_entries() {
    for width in WIDTHS {
        let mut window = tree(width, entries(), Some(7));
        // The efforts are not shown by default.
        assert!(!rows(&mut window).iter().any(|row| row.contains("effort")));
        window.control('t');
        assert!(
            !rows(&mut window)
                .iter()
                .any(|row| row.contains("read: src"))
        );
        window.control('u');
        let users = rows(&mut window);
        assert_eq!(users.len(), 6, "{users:?}");
        assert!(users.iter().all(|row| row.contains("user: ")), "{users:?}");
        window.control('a');
        assert!(
            rows(&mut window)
                .iter()
                .any(|row| row.contains("effort: high"))
        );
        window.control('d');
        assert_eq!(rows(&mut window).len(), 11);
        // Ctrl+O goes through them.
        for count in [10, 6, 13, 11] {
            window.control('o');
            assert_eq!(rows(&mut window).len(), count);
        }
    }
}

#[test]
fn what_is_typed_keeps_the_rows_with_every_word() {
    for width in WIDTHS {
        let mut window = tree(width, entries(), Some(7));
        window.write("done left");
        let found = rows(&mut window);
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("done left"));
        window.write("zz");
        assert!(rows(&mut window)[0].contains("no match"));
        // Erasing brings them back, with the chosen one.
        for _ in 0_u8..11 {
            window.key(KeyCode::Backspace);
        }
        assert_eq!(rows(&mut window).len(), 11);
    }
}

#[test]
fn alt_left_folds_the_branch_and_alt_right_opens_it() {
    let mut window = tree(80, entries(), Some(7));
    alt(&mut window, KeyCode::Left);
    assert_eq!(chosen(&mut window), "→ ├─ ⊞ • user: left");
    assert!(
        !rows(&mut window)
            .iter()
            .any(|row| row.contains("done left"))
    );
    alt(&mut window, KeyCode::Right);
    assert!(
        rows(&mut window)
            .iter()
            .any(|row| row.contains("done left"))
    );
    // Control folds too.
    window.press(KeyCode::Left, KeyModifiers::CONTROL);
    assert!(chosen(&mut window).contains('⊞'));
}

#[test]
fn a_branch_under_a_hidden_entry_folds() {
    let mut window = tree(80, entries(), Some(7));
    // Only the messages of the user: the answers that forked are hidden.
    window.control('u');
    window.write("");
    let before = rows(&mut window).len();
    // "right" has two shown ones below, under a hidden answer.
    for _ in 0..before {
        if chosen(&mut window).contains("user: right") {
            break;
        }
        window.key(KeyCode::Down);
    }
    alt(&mut window, KeyCode::Left);
    assert!(chosen(&mut window).contains("⊞ user: right"));
    assert!(!rows(&mut window).iter().any(|row| row.contains("deeper")));
    assert_eq!(rows(&mut window).len(), before - 2);
}

#[test]
fn enter_goes_back_to_before_a_message_and_to_after_anything_else() {
    for width in WIDTHS {
        let mut window = tree(width, entries(), Some(7));
        // Up from the head: the call, then the message before it.
        window.key(KeyCode::Up);
        window.key(KeyCode::Up);
        let went = window.command(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(went, Some(Command::Branch(Some(3))));
        assert_eq!(window.app.prompt.text(), "left");
        assert!(!window.text().contains("Session tree"));

        let mut window = tree(width, entries(), Some(7));
        window.key(KeyCode::Up);
        let went = window.command(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(went, Some(Command::Branch(Some(6))));
        assert!(window.app.prompt.is_empty());

        // Before the first entry of all.
        let mut window = tree(width, entries(), Some(7));
        for _ in 0_u8..4 {
            window.key(KeyCode::Up);
        }
        let went = window.command(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(went, Some(Command::Branch(None)));
        assert_eq!(window.app.prompt.text(), "start");

        // Where the session stands, nothing is done.
        let mut window = tree(width, entries(), Some(7));
        assert!(window.key(KeyCode::Enter).is_empty());
        assert!(!window.text().contains("Session tree"));
    }
}

#[test]
fn escape_leaves_the_prompt_as_it_was() {
    for width in WIDTHS {
        let mut window = Window::new(width, 24);
        window.write("half");
        for command in [Command::Sessions, Command::Models, Command::Tree] {
            window.app.picker = crate::list::Picker::of(&command);
            window.write("typed in it");
            assert!(window.key(KeyCode::Esc).is_empty());
            assert_eq!(window.app.prompt.text(), "half");
            assert!(window.app.picker.is_none());
        }
        // Ctrl+C closes it, and does not clear the prompt.
        window.control('l');
        window.control('c');
        assert_eq!(window.app.prompt.text(), "half");
        assert!(window.app.picker.is_none());
    }
}

#[test]
fn a_cycle_or_an_unknown_parent_does_not_hang() {
    let odd = stored(vec![
        (1, Some(2), user("one")),
        (2, Some(1), user("two")),
        (3, Some(3), user("self")),
        (4, Some(99), user("orphan")),
    ]);
    let mut window = tree(80, odd, Some(2));
    assert!(rows(&mut window).iter().any(|row| row.contains("orphan")));
    window.key(KeyCode::Up);
    alt(&mut window, KeyCode::Left);
    window.key(KeyCode::Enter);
}

#[test]
fn a_long_session_opens_and_moves_without_waiting() {
    let mut entries = Vec::new();
    for id in 1..=12_434_i64 {
        // A branch now and then.
        let parent = (id > 1).then(|| if id % 100 == 0 { id - 50 } else { id - 1 });
        let entry = if id % 3 == 1 {
            user(&"a long message of the user ".repeat(20))
        } else {
            answer(&"a long answer ".repeat(100))
        };
        entries.push((id, parent, entry));
    }
    let mut window = Window::new(80, 40);
    window.app.picker = crate::list::Picker::of(&Command::Tree);
    let start = Instant::now();
    window.update(Update::Tree {
        entries: stored(entries),
        head: Some(12_434),
    });
    window.draw();
    let opened = start.elapsed();
    let start = Instant::now();
    window.key(KeyCode::Up);
    let moved = start.elapsed();
    let start = Instant::now();
    window.key(KeyCode::Char('a'));
    let typed = start.elapsed();
    // Without a branch, only the first entry can be folded, which is the farthest.
    let chain = (1..=12_434_i64)
        .map(|id| (id, (id > 1).then(|| id - 1), user("u")))
        .collect();
    let mut window = tree(80, stored(chain), Some(12_434));
    let start = Instant::now();
    window.command(KeyCode::Left, KeyModifiers::CONTROL);
    let folded = start.elapsed();
    assert_eq!(rows(&mut window).len(), 1);
    println!("opened in {opened:?}, moved in {moved:?}, typed in {typed:?}, folded in {folded:?}");
    assert!(opened < Duration::from_secs(5), "{opened:?}");
    assert!(moved < Duration::from_secs(1), "{moved:?}");
    assert!(typed < Duration::from_secs(5), "{typed:?}");
    assert!(folded < Duration::from_secs(1), "{folded:?}");
}

#[test]
fn control_characters_in_what_is_listed_are_not_drawn() {
    let odd = "a\u{1b}[2J\u{7}b\nc";
    for width in WIDTHS {
        let mut window = tree(width, stored(vec![(1, None, user(odd))]), Some(1));
        assert!(!window.text().contains('\u{1b}'));
        window.key(KeyCode::Esc);
        window.app.picker = crate::list::Picker::of(&Command::Sessions);
        let mut row = session(1, "x", true);
        row.title = odd.to_owned();
        row.project = odd.to_owned();
        window.update(Update::Sessions(vec![row]));
        window.key(KeyCode::Tab);
        assert!(!window.text().contains('\u{1b}'));
        window.key(KeyCode::Esc);
        window.app.picker = crate::list::Picker::of(&Command::Models);
        let mut row = model("x", false);
        row.name = odd.to_owned();
        row.id = odd.to_owned();
        window.update(Update::Models {
            models: vec![row],
            loading: false,
        });
        assert!(!window.text().contains('\u{1b}'));
    }
}

fn session(id: i64, title: &str, here: bool) -> SessionRow {
    SessionRow {
        id,
        title: title.to_owned(),
        project: if here { "mine" } else { "theirs" }.to_owned(),
        used: std::time::UNIX_EPOCH,
        here,
        current: false,
    }
}

fn model(id: &str, current: bool) -> ModelRow {
    ModelRow {
        id: id.to_owned(),
        name: id.to_uppercase(),
        context: "200k".to_owned(),
        input: "$5".to_owned(),
        output: "$25".to_owned(),
        current,
    }
}

fn sessions(width: u16) -> Window {
    let mut window = Window::new(width, 24);
    window.write("/resume");
    let asked = window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(asked, Some(Command::Sessions));
    assert!(window.text().contains("loading"));
    let mut current = session(3, "this one", true);
    current.current = true;
    window.update(Update::Sessions(vec![
        session(1, "fix the parser", true),
        session(2, "write the docs", false),
        current,
    ]));
    window
}

#[test]
fn sessions_of_the_project_are_listed_and_tab_shows_all() {
    for width in WIDTHS {
        let mut window = sessions(width);
        assert_eq!(rows(&mut window).len(), 2);
        // The current one is chosen, and taking it only closes the list.
        assert!(chosen(&mut window).contains("✓ this one"));
        assert!(window.key(KeyCode::Enter).is_empty());
        assert!(!window.text().contains("Resume a session"));

        let mut window = sessions(width);
        window.key(KeyCode::Tab);
        assert_eq!(rows(&mut window).len(), 3);
        assert!(window.text().contains("theirs"));
        window.write("docs");
        assert_eq!(rows(&mut window).len(), 1);
        let taken = window.command(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(taken, Some(Command::Resume(2)));
    }
}

#[test]
fn a_session_is_not_resumed_while_fi_works() {
    let mut window = sessions(80);
    window.update(Update::Working(true));
    window.key(KeyCode::Up);
    assert!(window.key(KeyCode::Enter).is_empty());
    assert!(window.text().contains("press Esc to stop it first"));
    assert!(window.app.picker.is_none());
}

#[test]
fn models_are_listed_and_a_list_that_comes_later_keeps_the_choice() {
    for width in WIDTHS {
        let mut window = Window::new(width, 24);
        let asked = window.control('l');
        assert!(matches!(
            *asked.as_slice(),
            [Effect::Command(Command::Models)]
        ));
        window.update(Update::Models {
            models: vec![model("one", true), model("two", false)],
            loading: true,
        });
        assert!(chosen(&mut window).contains("✓ ONE"));
        window.key(KeyCode::Down);
        window.update(Update::Models {
            models: vec![model("new", false), model("one", true), model("two", false)],
            loading: false,
        });
        assert!(chosen(&mut window).contains("TWO"));
        if width == 80 {
            assert!(chosen(&mut window).contains("200k"));
            assert!(chosen(&mut window).contains("$25 out"));
        }
        let taken = window.command(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(taken, Some(Command::Model("two".to_owned())));

        // The model can be chosen while fi works.
        window.update(Update::Working(true));
        window.write("/model");
        let asked = window.command(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(asked, Some(Command::Models));
        window.update(Update::Models {
            models: vec![model("one", true)],
            loading: false,
        });
        window.key(KeyCode::Esc);
        assert!(window.app.picker.is_none());
    }
}

#[test]
fn escape_twice_on_an_empty_prompt_opens_the_tree() {
    let mut window = Window::new(80, 24);
    assert!(window.key(KeyCode::Esc).is_empty());
    window.now += Duration::from_millis(400);
    let asked = window.command(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(asked, Some(Command::Tree));
    window.key(KeyCode::Esc);

    // Too late, something between, or something in the prompt.
    assert!(window.key(KeyCode::Esc).is_empty());
    window.now += Duration::from_millis(600);
    assert!(window.key(KeyCode::Esc).is_empty());
    window.write("a");
    window.key(KeyCode::Backspace);
    assert!(window.key(KeyCode::Esc).is_empty());
    window.write("a");
    assert!(window.key(KeyCode::Esc).is_empty());
    assert!(window.key(KeyCode::Esc).is_empty());
    assert!(window.app.picker.is_none());
}

#[test]
fn a_paste_goes_to_what_is_typed() {
    let mut window = sessions(80);
    window
        .app
        .input(Input::Paste("docs".to_owned()), window.now);
    window.key(KeyCode::Tab);
    assert_eq!(rows(&mut window).len(), 1);
    assert!(window.app.prompt.is_empty());
}

#[test]
fn a_list_takes_half_the_window_and_the_tree_two_thirds() {
    for width in WIDTHS {
        let many = (1..=50).map(|id| session(id, "s", true)).collect();
        let mut window = Window::new(width, 24);
        window.app.picker = crate::list::Picker::of(&Command::Sessions);
        window.update(Update::Sessions(many));
        // With the borders, the title, what is typed and the keys: 12 rows of 24.
        assert_eq!(rows(&mut window).len(), 7);
        window.key(KeyCode::PageDown);
        window.key(KeyCode::PageDown);
        let taken = window.command(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(taken, Some(Command::Resume(15)));

        let chain = (1..=50)
            .map(|id| (id, (id > 1).then(|| id - 1), user("u")))
            .collect();
        let mut window = Window::new(width, 24);
        window.app.picker = crate::list::Picker::of(&Command::Tree);
        window.update(Update::Tree {
            entries: stored(chain),
            head: Some(50),
        });
        assert_eq!(rows(&mut window).len(), 11);
    }
}

#[test]
fn a_session_says_how_long_ago_it_was_used() {
    let mut window = Window::new(80, 24);
    window.wall += Duration::from_hours(13 * 24);
    window.app.picker = crate::list::Picker::of(&Command::Sessions);
    let wall = window.wall;
    let used = |id: i64, seconds: u64| {
        let mut row = session(id, "s", true);
        row.used = wall - Duration::from_secs(seconds);
        row
    };
    let listed = vec![used(1, 300), used(2, 3 * 3_600), used(3, 12 * 86_400)];
    window.update(Update::Sessions(listed));
    for ago in ["5m", "3h", "12d"] {
        assert!(window.text().contains(ago), "{ago}");
    }
}

#[test]
fn escape_twice_while_fi_works_only_stops_it() {
    let mut window = Window::new(80, 24);
    window.update(Update::Working(true));
    for _ in 0_u8..2 {
        let asked = window.command(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(asked, Some(Command::Stop));
    }
    assert!(window.app.picker.is_none());
}
