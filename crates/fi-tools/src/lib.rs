//! `read`, `edit` and `write`, and which lines of which file the model has seen. Each path is
//! absolute.

mod edit;
mod note;
#[cfg(test)]
mod properties;
mod read;
mod shown;
mod status;
#[cfg(test)]
mod tests;
mod write;

pub use edit::{Edit, EditError, edit};
pub use note::{Looks, notes, unseen};
pub use read::{Contents, ReadError, read};
pub use shown::Shown;
pub use write::{WriteError, write};
