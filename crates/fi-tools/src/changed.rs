// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a change of a file did.

use similar::{Algorithm, DiffTag, capture_diff_slices};

/// A file that was changed.
#[derive(Debug, PartialEq, Eq)]
pub struct Changed {
    /// What the model reads of it.
    pub said: String,
    /// The lines it added and removed, unless what the file held could not be read.
    pub lines: Option<LineCount>,
}

/// The lines a change added and removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LineCount {
    /// Those only the new file has.
    pub added: u64,
    /// Those only the old file had.
    pub removed: u64,
}

/// The lines between `old` and `new`. A line holds its break, so a last line that gains or loses
/// one is another line, as it is for git.
pub(crate) fn counted(old: &[u8], new: &[u8]) -> LineCount {
    let ended = |byte: &u8| *byte == b'\n';
    let old: Vec<&[u8]> = old.split_inclusive(ended).collect();
    let new: Vec<&[u8]> = new.split_inclusive(ended).collect();
    let mut count = LineCount::default();
    for op in capture_diff_slices(Algorithm::Myers, &old, &new) {
        if op.tag() != DiffTag::Equal {
            count.removed += u64::try_from(op.old_range().len()).unwrap_or(u64::MAX);
            count.added += u64::try_from(op.new_range().len()).unwrap_or(u64::MAX);
        }
    }
    count
}
