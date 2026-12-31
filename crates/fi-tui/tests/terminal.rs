// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The terminal of the UI: the example `scripted` in a pseudo-terminal.
#![expect(
    clippy::unwrap_used,
    reason = "the helpers of a test fail by a panic, as its body does"
)]

mod pty;

use std::{
    env, fs,
    os::unix::{fs::PermissionsExt as _, process::CommandExt as _},
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use pty::{ENTERED, LEFT, Terminal, wait_for};
use rustix::process::{Pid, Signal, WaitOptions, kill_process, waitpid};
use tempfile::TempDir;

/// What each drawing writes, to hide the cursor.
const DRAWING: &str = "\u{1b}[?25l";
/// The clipboard command of macOS, which the tests never run: this one is found first.
const PBCOPY: &str = "#!/bin/sh\ncat > \"$CLIPBOARD\"\n";
/// The editor. What it does is said by the text it gets.
const EDITOR: &str = r#"
case $(cat "$1") in
fail) exit 3 ;;
wait)
    trap 'echo > stopped; exit 0' TERM
    echo > started
    # It ends by itself if the test fails.
    i=0
    while [ $i -lt 600 ]; do sleep 0.05; i=$((i + 1)); done
    ;;
*)
    stty -echo
    echo "edited $(cat "$1")" > "$1"
    ;;
esac
"#;

/// The directory of one test.
struct Sandbox(TempDir);

impl Sandbox {
    fn new() -> Self {
        let directory = TempDir::new().unwrap();
        let pbcopy = directory.path().join("pbcopy");
        fs::write(&pbcopy, PBCOPY).unwrap();
        fs::set_permissions(&pbcopy, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(directory.path().join("editor"), EDITOR).unwrap();
        Self(directory)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// `program` with nothing of the user: the only clipboard it finds is the one of the test.
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut path = self.0.path().as_os_str().to_owned();
        path.push(":/bin");
        let mut command = Command::new(program);
        command
            .current_dir(self.0.path())
            .env_clear()
            // Where `just cov` wants the coverage of the program.
            .envs(env::var_os("LLVM_PROFILE_FILE").map(|file| ("LLVM_PROFILE_FILE", file)))
            .env("PATH", path)
            .env("HOME", self.0.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("CLIPBOARD", self.path("clipboard"))
            .env("VISUAL", "")
            .env("EDITOR", "sh editor");
        command
    }

    fn scripted(&self) -> Command {
        self.command(scripted())
    }
}

/// The example, which cargo builds before the tests.
fn scripted() -> PathBuf {
    let test = env::current_exe().unwrap();
    // The test is somewhere in the directory that has the examples.
    test.ancestors()
        .map(|directory| directory.join("examples/scripted"))
        .find(|example| example.is_file())
        .unwrap()
}

#[test]
fn the_terminal_is_given_back_with_the_conversation() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    terminal.type_in("short\r");
    terminal.shows("short answer");
    // Nothing is written while nothing happens: one that draws all the time is never quiet.
    wait_for(|| terminal.quiet() > Duration::from_secs(1));
    terminal.type_in("\u{4}");
    wait_for(|| terminal.said().contains(LEFT));
    let said = terminal.said();
    // Bracketed paste, the mouse, and keys that are told apart.
    for (on, off) in [("?2004h", "?2004l"), ("?1000h", "?1000l"), (">1u", "<1u")] {
        for mode in [on, off] {
            assert!(said.contains(&format!("\u{1b}[{mode}")), "{mode}");
        }
    }
    let (code, after) = terminal.end();
    assert_eq!(code, Some(0_i32), "{after}");
    assert!(after.contains("short answer"), "{after}");
}

#[test]
fn a_panic_of_the_program_gives_the_terminal_back_and_is_said() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    terminal.type_in("panic\r");
    let (code, after) = terminal.end();
    assert_eq!(code, Some(101_i32), "{after}");
    assert!(after.contains("as asked"), "{after}");
}

#[test]
fn a_panic_that_is_caught_leaves_the_ui_as_it_is() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    terminal.type_in("caught\r");
    terminal.shows("caught it");
    let said = terminal.said();
    assert!(
        !said.contains(LEFT) && !said.contains("panicked"),
        "{said:?}"
    );
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
}

#[test]
fn the_ui_ends_by_itself_once_the_user_quits() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    terminal.type_in("hold\r");
    terminal.shows("held");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
}

#[test]
fn the_time_of_the_cache_does_not_keep_the_ui_drawing() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    terminal.type_in("cached\r");
    terminal.shows("cache 53m");
    // The next drawing is at the next minute.
    wait_for(|| terminal.quiet() > Duration::from_secs(1));
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
}

/// How many drawings `terminal` has had.
fn drawings(terminal: &Terminal) -> u128 {
    u128::try_from(terminal.said().matches(DRAWING).count()).unwrap()
}

#[test]
fn many_updates_are_drawn_together() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    let (before, start) = (drawings(&terminal), Instant::now());
    terminal.type_in("burst\r");
    terminal.shows("burst 300");
    let (drawn, elapsed) = (drawings(&terminal) - before, start.elapsed());
    // One for each 33 ms, and a few for the keys.
    assert!(
        drawn <= elapsed.as_millis() / 33 + 12,
        "{drawn} {elapsed:?}"
    );
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
}

#[test]
fn work_is_drawn_as_often_as_its_spinner_turns() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    terminal.type_in("stay\r");
    terminal.shows("Working");
    let (before, start) = (drawings(&terminal), Instant::now());
    wait_for(|| drawings(&terminal) >= before + 12);
    let (drawn, elapsed) = (drawings(&terminal) - before, start.elapsed());
    // One for each 80 ms.
    assert!(drawn <= elapsed.as_millis() / 80 + 8, "{drawn} {elapsed:?}");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
}

#[test]
fn the_editor_has_the_terminal_and_gives_the_prompt_back() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    terminal.type_in("draft\u{7}");
    wait_for(|| terminal.said().matches(ENTERED).count() == 2);
    terminal.shows("edited draft");
    terminal.type_in("x");
    terminal.shows("edited draftx");

    terminal.type_in("\u{3}fail\u{7}");
    terminal.shows("the editor ended with exit status: 3");
    terminal.shows("fail");

    terminal.type_in("\u{3}\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
}

#[test]
fn without_an_editor_the_ui_says_how_to_set_one() {
    let sandbox = Sandbox::new();
    let mut command = sandbox.scripted();
    command.env_remove("VISUAL").env_remove("EDITOR");
    let mut terminal = Terminal::start(command);
    terminal.type_in("\u{7}");
    terminal.shows("set VISUAL or EDITOR");
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
}

#[test]
fn an_editor_is_stopped_before_the_ui_ends() {
    let sandbox = Sandbox::new();
    let mut terminal = Terminal::start(sandbox.scripted());
    terminal.type_in("wait\u{7}");
    let started = sandbox.path("started");
    wait_for(|| started.exists());
    let pid = Pid::from_raw(i32::try_from(terminal.child.id()).unwrap()).unwrap();
    kill_process(pid, Signal::TERM).unwrap();
    assert_eq!(terminal.end().0, Some(0_i32));
    // Written by the editor on the signal that asks it to end.
    assert!(sandbox.path("stopped").exists());
}

#[test]
fn the_last_answer_is_copied() {
    // As base64, which is what OSC 52 takes.
    let asked = "\u{1b}]52;c;c2hvcnQgYW5zd2Vy\u{7}";
    for works in [true, false] {
        let sandbox = Sandbox::new();
        let mut command = sandbox.scripted();
        let clipboard = if works {
            sandbox.path("clipboard")
        } else {
            sandbox.path("none/clipboard")
        };
        command.env("CLIPBOARD", &clipboard);
        let mut terminal = Terminal::start(command);
        terminal.type_in("short\r");
        terminal.shows("short answer");
        terminal.type_in("\u{18}");
        terminal.shows("copied the last answer");
        if works && cfg!(target_os = "macos") {
            wait_for(|| fs::read_to_string(&clipboard).is_ok_and(|text| text == "short answer"));
        } else {
            wait_for(|| terminal.said().contains(asked));
            assert!(!clipboard.exists());
        }
        wait_for(|| terminal.quiet() > Duration::from_millis(100));
        terminal.type_in("\u{4}");
        assert_eq!(terminal.end().0, Some(0_i32));
    }
}

#[test]
fn a_suspended_ui_gives_the_terminal_back_until_it_is_continued() {
    let sandbox = Sandbox::new();
    let mut command = sandbox.scripted();
    // As a shell starts it, so that the signal does not stop the test.
    command.process_group(0);
    let mut terminal = Terminal::start(command);
    let pid = Pid::from_raw(i32::try_from(terminal.child.id()).unwrap()).unwrap();
    for times in 1..=2_usize {
        terminal.type_in("x\u{1a}");
        let options = WaitOptions::UNTRACED | WaitOptions::NOHANG;
        wait_for(|| {
            let changed = waitpid(Some(pid), options).unwrap();
            changed.is_some_and(|(_, status)| status.stopped())
        });
        assert_eq!(terminal.said().matches(LEFT).count(), times);
        assert!(terminal.is_given_back());

        kill_process(pid, Signal::CONT).unwrap();
        wait_for(|| terminal.said().matches(ENTERED).count() == times + 1);
        terminal.shows(&"x".repeat(times));
    }
    terminal.type_in("\u{3}\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
}
