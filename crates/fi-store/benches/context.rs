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
use fi_store::{Commit, Places, Session, Store};
use gungraun::{
    Dhat,
    prelude::{LibraryBenchmarkConfig, library_benchmark, library_benchmark_group, main},
};
use serde_json::value::RawValue;

fn user() -> Entry {
    Entry::User(vec![Content::Text("What does this file do? ".repeat(20))])
}

/// A response to a prompt of `input` tokens.
fn assistant(input: u64) -> Entry {
    let text = "It reads the entries of a session. ".repeat(50);
    let native = format!(r#"{{"content":[{{"type":"text","text":"{text}"}}]}}"#);
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("anthropic"),
            model: "model".to_owned(),
        },
        parts: vec![Part::Text(text)],
        native: RawValue::from_string(native).unwrap(),
        usage: Usage {
            input,
            output: 400,
            cache_read: 0,
            cache_write: 0,
            fast: false,
        },
    }
}

/// A session of `turns` questions and answers, in a repository.
fn session(turns: usize) -> Session {
    let directory = env::temp_dir().join(format!("fi-bench-{}", process::id()));
    drop(fs::remove_dir_all(&directory));
    let mut session = Store::open(&directory)
        .unwrap()
        .create(Path::new("/"), "system", &[], &Places::default())
        .unwrap();
    session.checkout().set(Some(Commit {
        hash: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        subject: "feat(store): keep the commit of each entry".to_owned(),
        branch: Some("main".to_owned()),
        dirty: true,
    }));
    for _ in 0..turns {
        session.append(&user()).unwrap();
        session.append(&assistant(1000)).unwrap();
    }
    session
}

/// The same, then a question that the next response counts.
fn asked(turns: usize) -> Session {
    let mut session = session(turns);
    session.append(&user()).unwrap();
    session
}

#[library_benchmark(setup = session)]
#[bench::turns_10(10)]
#[bench::turns_200(200)]
fn context(session: Session) -> (Session, Vec<Entry>) {
    let entries = black_box(&session).context().unwrap();
    (session, entries)
}

#[library_benchmark(setup = asked)]
#[bench::turns_200(200)]
fn append(mut session: Session) -> Session {
    session.append(&assistant(2000)).unwrap();
    session
}

library_benchmark_group!(name = store, benchmarks = [context, append]);
main!(
    config = LibraryBenchmarkConfig::default().tool(Dhat::default()),
    library_benchmark_groups = store
);
