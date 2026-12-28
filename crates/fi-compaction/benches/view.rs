// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the view of a long session costs, under gungraun: `just gungraun`.
#![expect(missing_docs, reason = "gungraun's macros generate undocumented items")]

use std::hint::black_box;

use fi_compaction::{Item, Kind, view};
use gungraun::{
    Dhat,
    prelude::{LibraryBenchmarkConfig, library_benchmark, library_benchmark_group, main},
};

/// What a session says, over and over.
const SAID: [Kind<'static>; 4] = [
    Kind::User("Fix the failing test of the parser, then run the whole suite again."),
    Kind::Assistant("The test expects an error for an empty input. I look at the parser first."),
    Kind::Call {
        name: "read",
        input: r#"{"path":"crates/parser/src/lib.rs","offset":120,"limit":80}"#,
        failed: false,
    },
    Kind::Call {
        name: "nu",
        input: r#"{"command":"^cargo test -p parser o+e>| lines | last 20","timeout_secs":600}"#,
        failed: true,
    },
];

/// `count` items, one per entry, and the limit of their view.
fn said(count: usize, max_bytes: usize) -> (Vec<Item<'static>>, usize) {
    let items = (1_i64..)
        .zip(SAID.into_iter().cycle())
        .map(|(id, kind)| Item { id, kind })
        .take(count)
        .collect();
    (items, max_bytes)
}

#[library_benchmark(setup = said)]
#[bench::items_5000_room_for_all(5000, 1 << 20_u32)]
#[bench::items_5000_160_kib(5000, 160 * 1024)]
fn rendered((items, max_bytes): (Vec<Item<'static>>, usize)) -> (String, Vec<Item<'static>>) {
    let text = view(black_box(&items), max_bytes);
    (text, items)
}

library_benchmark_group!(name = compaction, benchmarks = [rendered]);
main!(
    config = LibraryBenchmarkConfig::default().tool(Dhat::default()),
    library_benchmark_groups = compaction
);
