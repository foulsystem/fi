// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compaction views: what was said so far, rendered from the entries, without a model. One module
//! per algorithm, each with one function of the same signature.

#[cfg(test)]
mod properties;
#[cfg(test)]
mod tests;
mod vcc;

pub use vcc::view;

/// One thing that was said or done.
#[derive(Debug, Clone, Copy)]
pub struct Item<'a> {
    /// The number of its entry.
    pub id: i64,
    /// What it is.
    pub kind: Kind<'a>,
}

/// What an [`Item`] is.
#[derive(Debug, Clone, Copy)]
pub enum Kind<'a> {
    /// A message of the user.
    User(&'a str),
    /// Text the model showed.
    Assistant(&'a str),
    /// A tool call of the model.
    Call {
        /// The name of the tool.
        name: &'a str,
        /// The input, as the model wrote it.
        input: &'a str,
        /// Whether the call failed.
        failed: bool,
    },
    /// What a tool returned.
    Output(&'a str),
}
