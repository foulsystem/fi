// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UI with a script in place of fi, for `just tui`. A message gets an answer of forty long
//! lines, piece by piece. Other messages are for the tests of the terminal: `caught` panics on a
//! thread that catches it, `panic` ends the program by one, `short` answers at once, `stay` works
//! without a word, `burst` says much in a short time, and after `hold` the program does not end the
//! UI when the user quits. `SIGTERM` ends the UI, as in fi.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a program of a test fails by a panic, and is asked for two"
)]

use std::{iter, thread, time::Duration};

use fi_core::Event;
use fi_tui::{Command, Update};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    task, time,
};

/// The time between two pieces of an answer.
const STEP: Duration = Duration::from_millis(80);

/// The pieces of an answer, the last first.
fn answer() -> Vec<String> {
    (1_usize..=40)
        .rev()
        .map(|number| {
            let words = iter::repeat_n("lorem ipsum dolor sit amet", number % 6 + 1);
            let words = words.collect::<Vec<_>>().join(" ");
            format!("out {number} {words} 漢字 🦀 end{number}\n\n")
        })
        .collect()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut stop = signal(SignalKind::terminate()).unwrap();
    let (updates, shown) = mpsc::unbounded_channel();
    let (asked, mut commands) = mpsc::unbounded_channel();
    let ui = task::spawn_blocking(move || fi_tui::run(shown, asked));
    let say = |update| updates.send(update).unwrap();
    let mut pieces: Vec<String> = Vec::new();
    let mut held = false;
    loop {
        tokio::select! {
            _ = stop.recv() => break,
            command = commands.recv() => match command {
                Some(Command::Send(text)) => match text.as_str() {
                    "panic" => panic!("as asked"),
                    "caught" => {
                        assert!(thread::spawn(|| panic!("caught")).join().is_err());
                        say(Update::Notice("caught it".to_owned()));
                    }
                    "short" => {
                        say(Update::Event(Event::Sent(text)));
                        say(Update::Event(Event::Text("short answer".to_owned())));
                    }
                    "stay" => say(Update::Working(true)),
                    "burst" => {
                        for number in 1_u16..=300 {
                            say(Update::Notice(format!("burst {number}")));
                            time::sleep(Duration::from_millis(1)).await;
                        }
                    }
                    "hold" => {
                        held = true;
                        say(Update::Notice("held".to_owned()));
                    }
                    _ => {
                        pieces = answer();
                        say(Update::Working(true));
                        say(Update::Event(Event::Sent(text)));
                    }
                },
                Some(Command::Quit) if held => {}
                Some(Command::Quit) | None => break,
                Some(_) => {}
            },
            () = time::sleep(STEP), if !pieces.is_empty() => {
                say(Update::Event(Event::Text(pieces.pop().unwrap())));
                if pieces.is_empty() {
                    say(Update::Working(false));
                }
            }
        }
    }
    drop(updates);
    ui.await.unwrap().unwrap();
}
