// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What reading a file the model has seen costs, under gungraun: `just gungraun`.
#![expect(missing_docs, reason = "gungraun's macros generate undocumented items")]
#![expect(
    clippy::unwrap_used,
    reason = "a benchmark fails by a panic, as a test does"
)]

use std::{env, fs, hint::black_box, path::PathBuf, process};

use fi_tools::{Contents, Shown, read};
use gungraun::{
    Dhat,
    prelude::{LibraryBenchmarkConfig, library_benchmark, library_benchmark_group, main},
};

/// A file of `lines` lines that the model has seen whole, then `changes` of them spread over it
/// changed.
fn seen(lines: usize, changes: usize) -> (PathBuf, Shown) {
    let path = env::temp_dir().join(format!("fi-bench-read-{}", process::id()));
    let mut text: Vec<String> = (0..lines)
        .map(|number| format!("    let value_{number} = {number};\n"))
        .collect();
    let mut shown = Shown::default();
    shown.wrote(&path, &text.concat());
    for line in text.iter_mut().step_by(lines / changes).take(changes) {
        line.insert_str(0, "//");
    }
    fs::write(&path, text.concat()).unwrap();
    (path, shown)
}

#[library_benchmark(setup = seen)]
#[bench::lines_3000_changes_3(3000, 3)]
fn known((path, shown): (PathBuf, Shown)) -> (Contents, Shown) {
    let contents = read(black_box(&path), None, None, Some(&shown)).unwrap();
    (contents, shown)
}

library_benchmark_group!(name = tools, benchmarks = [known]);
main!(
    config = LibraryBenchmarkConfig::default().tool(Dhat::default()),
    library_benchmark_groups = tools
);
