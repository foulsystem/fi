// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The list above the prompt: commands and file names.

use crossterm::event::{Event as Input, KeyCode, KeyModifiers};

use super::Window;
use crate::{Command, Footer, Update, app::Effect};

/// The rows of the list, without their left margin.
fn rows(window: &mut Window) -> Vec<String> {
    let screen = window.screen();
    let border = screen
        .iter()
        .position(|row| row.starts_with('─'))
        .unwrap_or_default();
    let list: Vec<String> = screen[..border]
        .iter()
        .rev()
        .take_while(|row| row.starts_with("→ ") || row.starts_with("  "))
        .map(|row| row.trim_start().to_owned())
        .filter(|row| !row.is_empty())
        .collect();
    list.into_iter().rev().collect()
}

/// The chosen row.
fn chosen(window: &mut Window) -> String {
    let rows = rows(window);
    let chosen = rows.into_iter().find(|row| row.starts_with("→ "));
    chosen.unwrap_or_default()
}

fn enter(window: &mut Window) -> Option<Command> {
    window.command(KeyCode::Enter, KeyModifiers::NONE)
}

#[test]
fn a_slash_lists_the_commands_with_what_they_do() {
    let mut window = Window::new(80, 24);
    window.write("/");
    assert_eq!(
        rows(&mut window),
        [
            "→ /new       start a new session",
            "/resume    carry on with another session",
            "/tree      go back to a point of the session",
            "/review    see what changed in the files",
            "/model     choose the model",
            "/thinking  choose the effort",
            "/fast      turn fast mode on or off",
            "/compact   compact the conversation now",
            "/context   see what fills the context",
            "/table     scroll and sort a result",
            "/btw       ask a question beside the work",
            "/quit      quit fi",
        ]
    );
    let mut narrow = Window::new(30, 24);
    narrow.write("/");
    assert_eq!(
        rows(&mut narrow),
        [
            "→ /new       start a new se...",
            "/resume    carry on with ...",
            "/tree      go back to a p...",
            "/review    see what chang...",
            "/model     choose the model",
            "/thinking  choose the effort",
            "/fast      turn fast mode...",
            "/compact   compact the co...",
            "/context   see what fills...",
            "/table     scroll and sor...",
            "/btw       ask a question...",
            "/quit      quit fi",
        ]
    );
}

#[test]
fn agents_are_there_only_for_a_fi_that_runs_them() {
    let mut window = Window::new(80, 24);
    window.write("/ag");
    assert_eq!(rows(&mut window), [""; 0]);
    window.control('c');
    window.write("/sto");
    assert_eq!(rows(&mut window), [""; 0]);
    let sent = Some(Command::Send("/sto".to_owned()));
    assert_eq!(enter(&mut window), sent);

    window.update(Update::Footer(Footer {
        children: Some(0),
        ..Footer::default()
    }));
    window.write("/sto");
    assert_eq!(rows(&mut window), ["→ /stop      stop the agents"]);
    assert_eq!(enter(&mut window), Some(Command::StopChildren));
    window.write("/ag");
    let listed = "→ /agents    see the agents and their logs";
    assert_eq!(rows(&mut window), [listed]);
}

#[test]
fn up_and_down_choose_and_enter_takes() {
    for width in [80, 30] {
        let mut window = Window::new(width, 24);
        window.write("/");
        for (key, name) in [
            (KeyCode::Down, "/resume"),
            (KeyCode::Up, "/new"),
            (KeyCode::Up, "/quit"),
            (KeyCode::Down, "/new"),
            (KeyCode::Up, "/quit"),
            (KeyCode::Up, "/btw"),
            (KeyCode::Up, "/table"),
            (KeyCode::Up, "/context"),
            (KeyCode::Up, "/compact"),
        ] {
            window.key(key);
            assert!(chosen(&mut window).contains(name), "{name}");
        }
        assert_eq!(enter(&mut window), Some(Command::Compact));
        assert!(window.app.prompt.is_empty());
        assert_eq!(rows(&mut window).len(), 0);

        window.write("/q");
        assert_eq!(rows(&mut window).len(), 1);
        assert_eq!(enter(&mut window), Some(Command::Quit));
    }
}

#[test]
fn tab_takes_without_doing() {
    let mut window = Window::new(80, 24);
    window.write("/n");
    assert!(window.key(KeyCode::Tab).is_empty());
    assert_eq!(window.app.prompt.text(), "/new ");
    assert_eq!(rows(&mut window).len(), 0);
    assert_eq!(enter(&mut window), Some(Command::New));
}

#[test]
fn a_command_that_waits_is_not_done_while_fi_works() {
    let mut window = Window::new(80, 24);
    window.update(Update::Working(true));
    window.write("/n");
    assert_eq!(enter(&mut window), None);
    assert!(window.text().contains("press Esc to stop it first"));
    // It is left to be sent later.
    assert_eq!(window.app.prompt.text(), "/new");
}

#[test]
fn without_a_list_enter_sends_a_message() {
    let mut window = Window::new(80, 24);
    // Escape closes it.
    window.write("/n");
    assert!(window.key(KeyCode::Esc).is_empty());
    assert_eq!(rows(&mut window).len(), 0);
    assert_eq!(enter(&mut window), Some(Command::Send("/n".to_owned())));
    // No command fits, or it is not one word.
    for message in ["/x", "/new x", "a /"] {
        window.write(message);
        assert!(rows(&mut window).is_empty(), "{message}");
        assert_eq!(enter(&mut window), Some(Command::Send(message.to_owned())));
    }
    // The cursor left the word.
    window.write("/n");
    window.key(KeyCode::Left);
    assert_eq!(rows(&mut window).len(), 0);
}

fn files(window: &mut Window, names: &[&str]) {
    let names = names.iter().map(|&name| name.to_owned()).collect();
    window.update(Update::Files(names));
}

const NAMES: [&str; 4] = ["src/main.rs", "src/menu.rs", "README.md", "my notes.md"];

#[test]
fn an_at_lists_the_files_that_fit() {
    for width in [80, 30] {
        let mut window = Window::new(width, 24);
        window.write("see ");
        let asked = window.key(KeyCode::Char('@'));
        assert!(
            matches!(*asked.as_slice(), [Effect::Command(Command::Files)]),
            "{asked:?}"
        );
        // Typed before they came: they are not asked for again.
        assert!(window.key(KeyCode::Char('m')).is_empty());
        assert_eq!(rows(&mut window).len(), 0);

        files(&mut window, &NAMES);
        assert_eq!(rows(&mut window).len(), 4);
        window.write("enu");
        assert_eq!(rows(&mut window), ["→ src/menu.rs"]);
        assert_eq!(enter(&mut window), None);
        assert_eq!(window.app.prompt.text(), "see @src/menu.rs ");
        assert_eq!(rows(&mut window).len(), 0);

        // The next one is asked for anew, and a space in its name is quoted.
        let asked = window.key(KeyCode::Char('@'));
        assert_eq!(asked.len(), 1);
        files(&mut window, &NAMES);
        window.write("notes");
        window.key(KeyCode::Tab);
        assert_eq!(
            window.app.prompt.text(),
            "see @src/menu.rs @\"my notes.md\" "
        );
    }
}

#[test]
fn an_at_in_the_middle_of_a_word_or_text_lists_no_file() {
    let mut window = Window::new(80, 24);
    for c in "a@b".chars() {
        assert!(window.key(KeyCode::Char(c)).is_empty());
    }
    assert_eq!(rows(&mut window).len(), 0);
}

#[test]
fn the_word_before_the_cursor_is_completed() {
    let mut window = Window::new(80, 24);
    window.write("x y");
    window.key(KeyCode::Left);
    window.key(KeyCode::Left);
    window.write(" @");
    files(&mut window, &NAMES);
    window.write("read");
    window.key(KeyCode::Tab);
    assert_eq!(window.app.prompt.text(), "x @README.md  y");
}

#[test]
fn at_most_ten_files_are_listed_and_fewer_in_a_small_window() {
    let names: Vec<String> = (0_u8..30).map(|n| format!("file{n:02}")).collect();
    let mut window = Window::new(30, 40);
    window.write("@");
    window.update(Update::Files(names.clone()));
    assert_eq!(rows(&mut window).len(), 10);
    for _ in 0_u8..9 {
        window.key(KeyCode::Down);
    }
    assert_eq!(chosen(&mut window), "→ file09");

    let mut window = Window::new(30, 8);
    window.write("@");
    window.update(Update::Files(names));
    let few = rows(&mut window).len();
    assert!((1..10).contains(&few), "{few}");
    for _ in 0_u8..9 {
        window.key(KeyCode::Down);
        assert_ne!(chosen(&mut window), "");
    }
}

#[test]
fn a_name_with_control_characters_is_not_listed() {
    let mut window = Window::new(80, 24);
    window.write("@");
    files(&mut window, &["a\u{1b}[2J", "b\nc", "d\te", "fine"]);
    assert_eq!(rows(&mut window), ["→ fine"]);
    assert!(!window.text().contains('\u{1b}'));
}

#[test]
fn files_that_come_too_late_are_not_listed() {
    let mut window = Window::new(80, 24);
    window.write("@");
    window.key(KeyCode::Backspace);
    files(&mut window, &NAMES);
    assert_eq!(rows(&mut window).len(), 0);
}

#[test]
fn a_paste_opens_the_list_too() {
    let mut window = Window::new(80, 24);
    let asked = window
        .app
        .input(Input::Paste("see @REA".to_owned()), window.now);
    assert_eq!(asked.len(), 1);
    files(&mut window, &NAMES);
    assert_eq!(rows(&mut window), ["→ README.md"]);
}
