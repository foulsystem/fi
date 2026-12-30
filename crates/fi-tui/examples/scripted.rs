// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UI with a script in place of fi, for `just tui`. A message gets an answer of forty long
//! lines, piece by piece. Other messages are for the tests of the terminal: `caught` panics on a
//! thread that catches it, `panic` ends the program by one, `short` answers at once, `stay` works
//! without a word, `call` makes a call that never ends, `burst` says much in a short time, and
//! after `hold` the program does not end the UI when the user quits. A command of the user ends at
//! once, there is one file for `@`, the tree has two messages and the review one file, whose
//! comments get a short answer. A side question gets a short answer, the context has two rows and
//! there is one table. `SIGTERM` ends the UI, as in fi.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a program of a test fails by a panic, and is asked for two"
)]

use std::{
    iter, thread,
    time::{Duration, SystemTime},
};

use fi_core::{Call, CallId, Content, Entry, Event};
use fi_tui::{
    Command, ContextRow, Footer, ReviewFile, ReviewKind, ReviewLine, ReviewSign, SideNews,
    TableCell, TableData, TreeEntry, Update,
};
use serde_json::value::RawValue;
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

/// A tree of two messages, the session standing at the second.
fn tree() -> Update {
    let message = |id: i64, parent: Option<i64>, text: &str| TreeEntry {
        id,
        parent,
        entry: Entry::User(vec![Content::Text(text.to_owned())]),
    };
    Update::Tree {
        entries: vec![
            message(1, None, "first message"),
            message(2, Some(1), "second message"),
        ],
        head: Some(2),
    }
}

/// One file, of which one line changed.
fn review() -> Update {
    let line = |sign, text: &str| ReviewLine {
        sign,
        number: 1,
        text: text.to_owned(),
    };
    Update::Review(vec![ReviewFile {
        path: "scripted.txt".to_owned(),
        from: None,
        kind: ReviewKind::Modified,
        hunks: Some(vec![vec![
            line(ReviewSign::Removed, "the old line"),
            line(ReviewSign::Added, "the new line"),
        ]]),
    }])
}

/// Two rows, of which the second is the smaller.
fn context() -> Update {
    let row = |name: &str, tokens| ContextRow {
        name: name.to_owned(),
        tokens,
        entries: 1,
    };
    Update::Context {
        rows: vec![row("nu: scripted call", 3000), row("system prompt", 1000)],
        compaction: Some(500),
    }
}

/// A table of one column, the larger number first.
fn table() -> Update {
    let cell = |text: &str, order| {
        Some(TableCell {
            text: text.to_owned(),
            order,
        })
    };
    Update::Tables(vec![TableData {
        command: "scripted table".to_owned(),
        columns: vec!["size".to_owned()],
        rows: vec![vec![cell("20 kB", 1)], vec![cell("3 kB", 0)]],
    }])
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
                    "cached" => say(Update::Footer(Footer {
                        cache: Some(SystemTime::now() + Duration::from_secs(52 * 60 + 30)),
                        ..Footer::default()
                    })),
                    "call" => {
                        say(Update::Working(true));
                        say(Update::Event(Event::Sent(text)));
                        say(Update::Event(Event::Call(Call {
                            id: CallId::new("1"),
                            name: "nu".to_owned(),
                            input: RawValue::from_string(
                                "{\"command\":\"scripted call\"}".to_owned(),
                            )
                            .unwrap(),
                        })));
                    }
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
                    _ if text.starts_with("Review of the changes:") => {
                        say(Update::Event(Event::Sent(text)));
                        say(Update::Event(Event::Text("got the review".to_owned())));
                    }
                    _ => {
                        pieces = answer();
                        say(Update::Working(true));
                        say(Update::Event(Event::Sent(text)));
                    }
                },
                Some(Command::Quit) if held => {}
                Some(Command::Quit) | None => break,
                Some(Command::Shell { command, .. }) => say(Update::ShellRan {
                    output: format!("the output of {command}"),
                    failed: false,
                }),
                Some(Command::Files) => say(Update::Files(vec!["scripted.txt".to_owned()])),
                Some(Command::Tree) => say(tree()),
                Some(Command::Review) => say(review()),
                Some(Command::Side { id, question }) => say(Update::Side {
                    id,
                    news: SideNews::Answer(format!("beside {question}")),
                }),
                Some(Command::Context) => say(context()),
                Some(Command::Tables) => say(table()),
                Some(Command::Branch(to)) => say(Update::Notice(format!("went to {to:?}"))),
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
