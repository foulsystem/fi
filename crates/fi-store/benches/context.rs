// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What reading and extending a session costs, under gungraun: `just gungraun`.
#![expect(missing_docs, reason = "gungraun's macros generate undocumented items")]
#![expect(
    clippy::unwrap_used,
    reason = "a benchmark fails by a panic, as a test does"
)]

use std::{env, fs, hint::black_box, path::Path, process};

use fi_core::{Content, Entry, Journal as _, Origin, Part, ProviderId, Usage};
use fi_store::{Format, Session, Store};
use gungraun::{
    Dhat,
    prelude::{LibraryBenchmarkConfig, library_benchmark, library_benchmark_group, main},
};
use serde_json::value::RawValue;

fn user() -> Entry {
    Entry::User(vec![Content::Text("What does this file do? ".repeat(20))])
}

fn assistant() -> Entry {
    let text = "It reads the entries of a session. ".repeat(50);
    let native = format!(r#"{{"content":[{{"type":"text","text":"{text}"}}]}}"#);
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("anthropic"),
            model: "model".to_owned(),
        },
        parts: vec![Part::Text(text)],
        native: RawValue::from_string(native).unwrap(),
        usage: Usage::default(),
    }
}

/// A session of `turns` questions and answers, stored in `format`.
fn session(format: Format, turns: usize) -> Session {
    let directory = env::temp_dir().join(format!("fi-bench-{}", process::id()));
    drop(fs::remove_dir_all(&directory));
    let mut session = Store::open(&directory)
        .unwrap()
        .create(format, Path::new("/"), "system", &[])
        .unwrap();
    for _ in 0..turns {
        session.append(&user()).unwrap();
        session.append(&assistant()).unwrap();
    }
    session
}

#[library_benchmark(setup = session)]
#[bench::turns_10(Format::Sqlite, 10)]
#[bench::turns_200(Format::Sqlite, 200)]
#[bench::jsonl_turns_10(Format::Jsonl, 10)]
#[bench::jsonl_turns_200(Format::Jsonl, 200)]
fn context(session: Session) -> (Session, Vec<Entry>) {
    let entries = black_box(&session).context().unwrap();
    (session, entries)
}

#[library_benchmark(setup = session)]
#[bench::turns_200(Format::Sqlite, 200)]
#[bench::jsonl_turns_200(Format::Jsonl, 200)]
fn append(mut session: Session) -> Session {
    session.append(&assistant()).unwrap();
    session
}

library_benchmark_group!(name = store, benchmarks = [context, append]);
main!(
    config = LibraryBenchmarkConfig::default().tool(Dhat::default()),
    library_benchmark_groups = store
);
