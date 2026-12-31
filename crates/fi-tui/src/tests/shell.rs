// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Commands of the user in the shell of the model.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyModifiers};
use fi_core::{Event, Usage};
use serde_json::json;

use super::{Window, call, numbered, ran};
use crate::{Command, Update};

const USAGE: Usage = Usage {
    input: 10,
    output: 2,
    cache_read: 0,
    cache_write: 0,
    fast: false,
};

/// Types `line` and presses Enter.
fn enter(window: &mut Window, line: &str) -> Option<Command> {
    window.write(line);
    window.command(KeyCode::Enter, KeyModifiers::NONE)
}

fn shell(command: &str, told: bool) -> Command {
    Command::Shell {
        command: command.to_owned(),
        told,
    }
}

fn done(window: &mut Window, output: &str, failed: bool) {
    window.update(Update::ShellRan {
        output: output.to_owned(),
        failed,
    });
}

#[test]
fn a_bang_runs_a_command_that_is_shown_as_one_of_nu() {
    for width in [80, 30] {
        let mut window = Window::new(width, 30);
        assert_eq!(enter(&mut window, "! ls -a "), Some(shell("ls -a", true)));
        assert!(window.app.prompt.is_empty());
        window.now += Duration::from_secs(3);
        let text = window.text();
        assert!(text.contains("! ls -a"), "{text}");
        assert!(text.contains("Elapsed 3s"), "{text}");
        assert!(!text.contains("not sent"), "{text}");
        let pending = window.place("! ls");
        let pending = window.terminal.backend().buffer()[pending].bg;

        done(&mut window, "a.txt\n", true);
        let text = window.text();
        assert!(text.contains("a.txt"), "{text}");
        assert!(text.contains("Took 3.0s"), "{text}");
        let failed = window.place("! ls");
        assert_ne!(window.terminal.backend().buffer()[failed].bg, pending);
        // It is remembered as it was typed.
        window.key(KeyCode::Up);
        assert_eq!(window.app.prompt.text(), "! ls -a ");
    }
}

#[test]
fn two_bangs_say_that_the_model_is_not_told() {
    for width in [80, 30] {
        let mut window = Window::new(width, 30);
        assert_eq!(enter(&mut window, "!!ls"), Some(shell("ls", false)));
        let shown = window.conversation_rows().join(" ");
        let words: Vec<&str> = shown.split_whitespace().collect();
        assert!(
            words.join(" ").contains("!! ls (not sent to the model)"),
            "{shown}"
        );
    }
}

#[test]
fn a_bang_without_a_command_is_a_message() {
    let mut window = Window::new(80, 30);
    for message in ["!", "!!", "a!ls"] {
        assert_eq!(
            enter(&mut window, message),
            Some(Command::Send(message.to_owned()))
        );
    }
}

#[test]
fn a_command_waits_for_the_one_before_it() {
    let mut window = Window::new(80, 40);
    window.update(Update::Working(true));
    enter(&mut window, "!first");
    enter(&mut window, "!second");
    window.now += Duration::from_secs(5);
    // The second has no time yet.
    let text = window.text();
    assert_eq!(text.matches("Elapsed 5s").count(), 1, "{text}");

    done(&mut window, "one", false);
    window.now += Duration::from_secs(2);
    let text = window.text();
    assert!(text.contains("Took 5.0s"), "{text}");
    assert!(text.contains("Elapsed 2s"), "{text}");
    done(&mut window, "two", false);
    let text = window.text();
    let (one, two) = (text.find("one").unwrap(), text.find("two").unwrap());
    assert!(one < two, "{text}");
    assert!(text.contains("Took 2.0s"), "{text}");
}

#[test]
fn escape_stops_the_command_of_the_user_first() {
    let mut window = Window::new(80, 40);
    let esc = |window: &mut Window| window.command(KeyCode::Esc, KeyModifiers::NONE);
    window.update(Update::Working(true));
    enter(&mut window, "!sleep 9");
    assert!(window.app.busy());
    assert_eq!(esc(&mut window), Some(Command::StopShell));
    done(&mut window, "", true);
    assert_eq!(esc(&mut window), Some(Command::Stop));
    window.update(Update::Working(false));
    assert!(!window.app.busy());
    assert_eq!(esc(&mut window), None);
    // Also when fi does nothing.
    enter(&mut window, "!sleep 9");
    assert!(window.app.busy());
    assert_eq!(esc(&mut window), Some(Command::StopShell));
}

#[test]
fn a_command_does_not_cut_the_response_that_arrives() {
    let mut window = Window::new(80, 40);
    window.update(Update::Working(true));
    window.event(Event::Text("one ".to_owned()));
    enter(&mut window, "!ls");
    window.event(Event::Text("answer".to_owned()));
    let text = window.text();
    assert!(text.contains("one answer"), "{text}");
    // A try that is lost does not take the command with it.
    window.event(Event::Retry {
        reason: "overloaded".to_owned(),
        wait: Duration::from_secs(1),
    });
    let text = window.text();
    assert!(!text.contains("one answer"), "{text}");
    assert!(text.contains("! ls"), "{text}");
}

#[test]
fn a_folded_turn_keeps_the_commands_of_the_user() {
    for width in [80, 30] {
        let mut window = Window::new(width, 60);
        window.update(Update::Working(true));
        window.event(Event::Sent("do it".to_owned()));
        window.event(Event::Usage(USAGE));
        window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
        enter(&mut window, "!pwd");
        window.event(ran("a file", false));
        done(&mut window, "/here", false);
        window.event(Event::Text("done".to_owned()));
        window.event(Event::Usage(USAGE));
        window.update(Update::Finished);
        let text = window.text();
        assert!(!text.contains("$ ls"), "{text}");
        assert!(text.contains("! pwd"), "{text}");
        assert!(text.contains("/here"), "{text}");
        // A command of the user is no call.
        assert!(text.contains("1 call"), "{text}");
    }
}

#[test]
fn a_command_shows_the_end_of_its_output_without_control_characters() {
    let mut window = Window::new(80, 40);
    enter(&mut window, "!ls");
    done(&mut window, &format!("{}\u{1b}[2J", numbered(20)), false);
    let text = window.text();
    assert!(text.contains("line 20"), "{text}");
    assert!(!text.contains("line 2\n"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text}");
    window.control('o');
    window.control('o');
    let text = window.text().replace("   ", "");
    assert!(text.contains("line 2\n"), "{text}");
}
