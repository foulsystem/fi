// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the fuzz targets check.
#![expect(
    clippy::expect_used,
    reason = "a panic is how a target reports a failure"
)]

use std::{env, path::Path};

use fi_core::Entry;
use fi_nu::Nu;

thread_local! {
    /// One engine for every input: creating it costs more than parsing.
    static NU: Nu = Nu::new(
        Path::new("/"),
        [("PATH".to_owned(), env::var("PATH").unwrap_or_default())],
        "",
    )
    .expect("an engine");
}

/// The externals of any source are parts of it: in order, apart from each other, and never empty.
///
/// # Panics
///
/// When they are not.
pub fn externals(data: &[u8]) {
    let Ok(source) = str::from_utf8(data) else {
        return;
    };
    // Each unclosed parenthesis doubles what Nushell 0.118 needs to parse: 20 of them take over 2 GB.
    if source.matches('(').count() > 12 {
        return;
    }
    let ranges = NU.with(|nu| nu.externals(source));
    let mut end = 0;
    for range in ranges {
        assert!(range.start >= end, "{range:?} overlaps what is before it");
        end = range.end;
        let command = source.get(range).expect("a range of whole characters");
        assert!(!command.trim().is_empty(), "an empty command");
    }
}

/// An entry that can be read is written back as JSON that reads as the same entry.
///
/// # Panics
///
/// When it is not.
pub fn entry(data: &[u8]) {
    let Ok(entry) = serde_json::from_slice::<Entry>(data) else {
        return;
    };
    let written = serde_json::to_string(&entry).expect("an entry that was read can be written");
    let again: Entry = serde_json::from_str(&written).expect("what was written can be read");
    let twice = serde_json::to_string(&again).expect("an entry that was read can be written");
    assert_eq!(written, twice);
}
