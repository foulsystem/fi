// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `read`, `edit` and `write`, and which lines of which file the model has seen. Each path is
//! absolute.

mod changed;
mod edit;
mod media;
mod note;
#[cfg(test)]
mod properties;
mod read;
mod shown;
mod status;
#[cfg(test)]
mod tests;
mod write;

pub use changed::{Changed, LineCount};
pub use edit::{Edit, EditError, edit};
pub use media::{MediaError, media};
pub use note::{Looks, notes, unseen};
pub use read::{Contents, ReadError, read};
pub use shown::Shown;
pub use write::{WriteError, write};
