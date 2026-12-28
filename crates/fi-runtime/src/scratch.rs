// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A directory for a test.

use std::{
    env, fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process,
};

use crate::trust::Trust;

/// A directory that holds `user`, the user's directory, removed when dropped.
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("fi-{name}-{}", process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(path.join("user")).unwrap();
        // The real path, as trust compares them.
        Self(fs::canonicalize(path).unwrap())
    }

    pub(crate) fn root(&self) -> &Path {
        &self.0
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub(crate) fn directory(&self, name: &str) {
        fs::create_dir_all(self.path(name)).unwrap();
    }

    /// Writes `text` to the file `name`, with its directories.
    pub(crate) fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Makes `name` a link to `target`, both in this directory.
    pub(crate) fn link(&self, name: &str, target: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(self.path(target), path).unwrap();
    }

    /// The trust of these entries, each a name in this directory. `""` is the directory itself.
    pub(crate) fn trust(&self, entries: &[(&str, bool)]) -> Trust {
        let entries = entries.iter().map(|&(name, trusted)| {
            let path = self.path(name).to_str().unwrap().to_owned();
            (path, trusted)
        });
        Trust::new(entries, None).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}
