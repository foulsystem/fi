// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A program in a pseudo-terminal, and what it draws there, for the tests of the UI and of `fi`.
//!
//! The UI takes the size of the terminal of whoever runs the tests, if there is one, so a test
//! expects nothing of the size of the screen.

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
    termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize},
};

/// How long a condition is waited for.
pub(crate) const LIMIT: Duration = Duration::from_secs(20);
/// What a program writes to take the alternate screen.
pub(crate) const ENTERED: &str = "\u{1b}[?1049h";
/// What it writes to leave it.
pub(crate) const LEFT: &str = "\u{1b}[?1049l";
/// What is written once the program has ended: all it wrote comes before.
const END: &str = "\u{1b}]fi-end\u{7}";
/// How much output is kept, so that a program that writes without end does not fill the memory.
const KEPT: usize = 16 << 20;

pub(crate) fn wait_for(mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < LIMIT, "waited for too long");
        thread::sleep(Duration::from_millis(10));
    }
}

/// A program with a pseudo-terminal.
pub(crate) struct Terminal {
    pub(crate) child: Child,
    /// The side of the program, held so that what it wrote stays readable after it ends.
    slave: File,
    /// The modes of the terminal before the program had it.
    modes: String,
    keys: File,
    /// What it wrote, and when it last did.
    written: Arc<Mutex<(Vec<u8>, Instant)>>,
}

impl Terminal {
    /// Starts `command` and waits until its UI has the terminal, so that keys are read as they are.
    pub(crate) fn start(command: Command) -> Self {
        let mut terminal = Self::spawn(command);
        wait_for(|| {
            terminal.said().contains(ENTERED) || terminal.child.try_wait().unwrap().is_some()
        });
        assert!(terminal.said().contains(ENTERED), "{}", terminal.said());
        terminal
    }

    /// Starts `command` with the pseudo-terminal as stdin, stdout and stderr.
    pub(crate) fn spawn(mut command: Command) -> Self {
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
        let slave = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap();
        tcsetwinsize(&slave, size).unwrap();
        let before = modes(&slave);
        command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        let child = command.spawn().unwrap();
        // It holds the terminal too.
        drop(command);
        let keys = File::from(master);
        let mut screen = keys.try_clone().unwrap();
        let written = Arc::new(Mutex::new((Vec::new(), Instant::now())));
        let kept = Arc::clone(&written);
        thread::spawn(move || {
            let mut bytes = [0_u8; 4096];
            while let Ok(length @ 1..) = screen.read(&mut bytes) {
                let mut kept = kept.lock().unwrap();
                if kept.0.len() < KEPT {
                    kept.0.extend_from_slice(bytes.get(..length).unwrap());
                }
                kept.1 = Instant::now();
            }
        });
        Self {
            child,
            slave,
            modes: before,
            keys,
            written,
        }
    }

    /// All that was written.
    pub(crate) fn said(&self) -> String {
        String::from_utf8_lossy(&self.written.lock().unwrap().0).into_owned()
    }

    /// How long nothing has been written.
    pub(crate) fn quiet(&self) -> Duration {
        self.written.lock().unwrap().1.elapsed()
    }

    /// The screen of the UI as it is now, or as it was left.
    pub(crate) fn screen(&self) -> String {
        let said = self.said();
        let shown = said.rsplit_once(ENTERED).map_or("", |(_, shown)| shown);
        drawn(shown.split_once(LEFT).map_or(shown, |(shown, _)| shown))
    }

    /// Waits until the screen has `text`.
    pub(crate) fn shows(&self, text: &str) {
        let start = Instant::now();
        while !self.screen().contains(text) {
            assert!(
                start.elapsed() < LIMIT,
                "{text:?} is not shown:\n{}",
                self.screen()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Whether the modes of the terminal are those from before the program had it.
    pub(crate) fn is_given_back(&self) -> bool {
        modes(&self.slave) == self.modes
    }

    pub(crate) fn type_in(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    /// Waits for the end, and checks that the terminal is as it was. Returns the exit code and
    /// what follows the UI.
    pub(crate) fn end(mut self) -> (Option<i32>, String) {
        wait_for(|| self.child.try_wait().unwrap().is_some());
        let code = self.child.wait().unwrap().code();
        assert!(self.is_given_back());
        self.slave.write_all(END.as_bytes()).unwrap();
        wait_for(|| self.said().ends_with(END));
        let said = self.said();
        // Without it, the screen was not left.
        let after = said.rsplit_once(LEFT).unwrap().1;
        (code, after.trim_end_matches(END).to_owned())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Of a failed test: an ended one is not there to kill.
        drop(self.child.kill());
    }
}

/// The modes of the terminal `slave`.
fn modes(slave: &File) -> String {
    let modes = tcgetattr(slave).unwrap();
    // macOS marks a terminal that gets its lines back with `PENDIN`, which is no mode anyone set.
    format!(
        "{:?} {:?} {:?} {:?} {:?}",
        modes.input_modes,
        modes.output_modes,
        modes.control_modes,
        modes.local_modes.difference(LocalModes::PENDIN),
        modes.special_codes,
    )
}

/// The rows that `output` draws. Only the moves of the cursor and the clearing of the screen say
/// where the text goes.
fn drawn(output: &str) -> String {
    let mut rows: Vec<Vec<char>> = Vec::new();
    let (mut row, mut column) = (0_usize, 0_usize);
    let mut chars = output.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    let mut parameters = String::new();
                    let end = chars.find(|&c| {
                        let ends = ('@'..='~').contains(&c);
                        if !ends {
                            parameters.push(c);
                        }
                        ends
                    });
                    if end == Some('H') {
                        let mut at = parameters.split(';').map(|number| {
                            let number: usize = number.parse().unwrap_or(1);
                            number.saturating_sub(1)
                        });
                        row = at.next().unwrap_or(0);
                        column = at.next().unwrap_or(0);
                    } else if end == Some('J') {
                        rows.clear();
                    }
                }
                Some(']') => {
                    chars.find(|&c| c == '\u{7}');
                }
                _ => {}
            }
        } else if !c.is_control() {
            if rows.len() <= row {
                rows.resize(row.saturating_add(1), Vec::new());
            }
            let line = rows.get_mut(row).unwrap();
            if line.len() <= column {
                line.resize(column.saturating_add(1), ' ');
            }
            *line.get_mut(column).unwrap() = c;
            column = column.saturating_add(1);
        }
    }
    let rows: Vec<String> = rows.iter().map(|row| row.iter().collect()).collect();
    rows.join("\n")
}
