//! `read`, `edit` and `write`. Each takes an absolute path.

mod edit;
#[cfg(test)]
mod properties;
mod read;
#[cfg(test)]
mod tests;
mod write;

pub use edit::{Edit, EditError, edit};
pub use read::{Contents, ReadError, read};
pub use write::{WriteError, write};
