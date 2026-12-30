// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The machine fi runs on.

use std::env::consts::{ARCH, OS};

use uuid::Uuid;

/// A machine, as its system names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Machine {
    /// The id its system gave it at its installation, as other programs read it.
    pub(crate) uid: String,
    /// Its host name.
    pub(crate) name: String,
    pub(crate) os: &'static str,
    pub(crate) arch: &'static str,
}

impl Machine {
    /// This one. `None` when it has no id, as most containers.
    pub(crate) fn this() -> Option<Self> {
        let uid = machine_uid::get().ok().filter(|uid| is_id(uid))?;
        let name = rustix::system::uname();
        Some(Self {
            uid,
            name: name.nodename().to_string_lossy().into_owned(),
            os: OS,
            arch: ARCH,
        })
    }
}

/// Whether `uid` tells a machine from another. The file that holds it is empty in the images of
/// some systems, and says `uninitialized` during the first start of systemd.
fn is_id(uid: &str) -> bool {
    Uuid::parse_str(uid).is_ok_and(|uid| !uid.is_nil())
}

#[cfg(test)]
mod tests {
    use super::is_id;

    #[test]
    fn only_an_id_names_a_machine() {
        for (uid, is) in [
            ("8C3F1A52-6E0B-4D7A-9B41-2F5C8D1E7A90", true),
            ("8c3f1a526e0b4d7a9b412f5c8d1e7a90", true),
            ("", false),
            ("uninitialized", false),
            ("00000000000000000000000000000000", false),
        ] {
            assert_eq!(is_id(uid), is, "{uid}");
        }
    }
}
