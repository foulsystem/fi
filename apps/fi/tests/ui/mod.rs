// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UI of the binary, in a pseudo-terminal. What it draws is not read here: what it does shows
//! in its requests, its session and its last line.

use std::{
    fs::File,
    io::{Read as _, Write as _},
    process::{Child, Command},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{Winsize, tcsetwinsize},
};

use super::{Sandbox, done, nu, result, wait_for};

/// How long without output means that the UI waits: while it works it draws all the time.
const QUIET: Duration = Duration::from_secs(1);
/// What a program writes to leave the alternate screen.
const LEFT: &str = "\u{1b}[?1049l";

/// `fi` with a pseudo-terminal.
struct Terminal {
    child: Child,
    keys: File,
    /// What it wrote, and when it last did.
    written: Arc<Mutex<(Vec<u8>, Instant)>>,
}

impl Terminal {
    /// Starts `command` and waits until its UI has the terminal, so that keys are read as they are.
    fn start(mut command: Command) -> Self {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let size = Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let name = ptsname(&master, Vec::new()).unwrap();
        let terminal = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap();
        tcsetwinsize(&terminal, size).unwrap();
        command
            .stdin(terminal.try_clone().unwrap())
            .stdout(terminal.try_clone().unwrap())
            .stderr(terminal);
        let child = command.spawn().unwrap();
        // It holds the terminal, which would never end.
        drop(command);
        let keys = File::from(master);
        let mut screen = keys.try_clone().unwrap();
        let written = Arc::new(Mutex::new((Vec::new(), Instant::now())));
        let kept = Arc::clone(&written);
        thread::spawn(move || {
            let mut bytes = [0_u8; 4096];
            // It ends with fi: by an error on Linux, by the end of the file on macOS.
            while let Ok(length @ 1..) = screen.read(&mut bytes) {
                let mut kept = kept.lock().unwrap();
                kept.0.extend_from_slice(bytes.get(..length).unwrap());
                kept.1 = Instant::now();
            }
        });
        let terminal = Self {
            child,
            keys,
            written,
        };
        wait_for(|| terminal.said().contains("\u{1b}[?1049h"));
        terminal
    }

    fn said(&self) -> String {
        String::from_utf8_lossy(&self.written.lock().unwrap().0).into_owned()
    }

    /// Waits until the UI waits.
    fn settle(&self) {
        // What was just typed may not have been read yet.
        thread::sleep(Duration::from_millis(100));
        wait_for(|| self.written.lock().unwrap().1.elapsed() > QUIET);
    }

    fn type_in(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    /// Waits for the end. Returns the exit code and what follows the UI.
    fn end(mut self) -> (Option<i32>, String) {
        wait_for(|| self.child.try_wait().unwrap().is_some());
        let code = self.child.wait().unwrap().code();
        wait_for(|| self.written.lock().unwrap().1.elapsed() > Duration::from_millis(100));
        let said = self.said();
        // Without it, the screen was not left.
        let after = said.rsplit_once(LEFT).unwrap().1;
        (code, after.to_owned())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Of a failed test: an ended one is not there to kill.
        drop(self.child.kill());
    }
}

/// A response that fails.
fn failed() -> String {
    "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\
     \"message\":\"boom\"}}\n\n"
        .to_owned()
}

#[test]
fn prompts_share_a_shell_until_new_starts_another_session() {
    let sandbox = Sandbox::new("ui-new");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    // The request that brings the result of `command`, and the end of the prompt.
    let run = |call: &str, command: &str| {
        sandbox.api.reply(nu(call, command));
        let request = sandbox.api.request();
        sandbox.api.reply(done());
        result(&request, call).0
    };

    terminal.type_in("set it\r");
    sandbox.api.request();
    run("a", "$env.FI_UI = 'kept'");
    terminal.settle();
    terminal.type_in("read it\r");
    sandbox.api.request();
    let read = run("b", "$env.FI_UI");
    assert!(read.contains("kept"), "{read}");
    terminal.settle();

    terminal.type_in("/new\r");
    terminal.settle();
    terminal.type_in("again\r");
    let request = sandbox.api.request();
    assert!(!request.contains("set it"), "{request}");
    let read = run("c", "$env.FI_UI? | default 'gone'");
    assert!(read.contains("gone"), "{read}");
    terminal.settle();

    terminal.type_in("\u{4}");
    let (code, after) = terminal.end();
    assert_eq!(code, Some(0_i32), "{after}");
    assert!(after.contains("fi -s 2 to go on"), "{after}");
    sandbox.remove();
}

#[test]
fn an_error_keeps_the_session_an_effort_is_stored_once_and_compact_compacts() {
    let sandbox = Sandbox::new("ui-error");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    let efforts = |entries: &str| entries.matches("\"effort\"").count();
    let stored = || sandbox.ended(&["entries", "1"]).1;

    terminal.type_in("one\r");
    sandbox.api.request();
    sandbox.api.reply(done());
    terminal.settle();
    terminal.type_in("two\r");
    sandbox.api.request();
    sandbox.api.reply(failed());
    terminal.settle();
    // Twice Shift+Tab: the last effort is what the next message gets.
    terminal.type_in("\u{1b}[Z\u{1b}[Z");
    terminal.settle();
    assert_eq!(efforts(&stored()), 1, "{}", stored());
    terminal.type_in("three\r");
    let request = sandbox.api.request();
    assert!(
        request.contains("one") && request.contains("three"),
        "{request}"
    );
    assert_eq!(efforts(&stored()), 2, "{}", stored());
    sandbox.api.reply(done());
    terminal.settle();

    assert!(!stored().contains("\"compaction\""), "{}", stored());
    terminal.type_in("/compact\r");
    terminal.settle();
    assert!(stored().contains("\"compaction\""), "{}", stored());
    assert_eq!(efforts(&stored()), 3, "{}", stored());

    terminal.type_in("/quit\r");
    let (code, after) = terminal.end();
    assert_eq!(code, Some(0_i32), "{after}");
    assert!(after.contains("fi -s 1 to go on"), "{after}");
    sandbox.remove();
}

#[test]
fn a_kill_ends_the_command_and_the_session_goes_on_at_once() {
    let sandbox = Sandbox::new("ui-kill");
    let mut terminal = Terminal::start(sandbox.fi(&[]));
    terminal.type_in("wait\r");
    sandbox.api.request();
    let started = sandbox.work.join("started");
    sandbox
        .api
        .reply(nu("a", "touch started; ^sleep 30; touch ended"));
    wait_for(|| started.exists());
    let killed = Command::new("kill")
        .arg(terminal.child.id().to_string())
        .status()
        .unwrap();
    assert!(killed.success());
    let (code, after) = terminal.end();
    assert_eq!(code, Some(130_i32), "{after}");
    assert!(after.contains("fi -s 1 to go on"), "{after}");

    let mut terminal = Terminal::start(sandbox.fi(&["-c"]));
    // Without a key.
    let request = sandbox.api.request();
    let (said, failed) = result(&request, "a");
    assert!(failed, "{said}");
    sandbox.api.reply(done());
    terminal.settle();
    terminal.type_in("\u{4}");
    assert_eq!(terminal.end().0, Some(0_i32));
    assert!(!sandbox.work.join("ended").exists());
    sandbox.remove();
}

#[test]
fn without_a_terminal_fi_alone_is_an_error() {
    let sandbox = Sandbox::new("ui-none");
    let (code, stdout, stderr) = sandbox.ended(&[]);
    assert_eq!(code, Some(2_i32), "{stderr}");
    assert!(stderr.contains("a prompt is required"), "{stderr}");
    assert_eq!(stdout, "");
    assert!(!sandbox.root.join("data").exists());
    sandbox.remove();
}
