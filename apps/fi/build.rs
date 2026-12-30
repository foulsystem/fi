// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tells the program the commit it is built from.

use std::{path::Path, process::Command};

fn main() {
    // Whatever is built, so that uncommitted changes show.
    for directory in ["../../apps", "../../crates"] {
        println!("cargo::rerun-if-changed={directory}");
    }
    // Both change with a commit or a switch of branch. Cargo would run this each time for a file
    // that does not exist.
    for file in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", file])
            && Path::new(&path).exists()
        {
            println!("cargo::rerun-if-changed={path}");
        }
    }
    let describe = [
        "describe",
        "--always",
        "--dirty",
        "--abbrev=40",
        "--exclude=*",
    ];
    if let Some(commit) = git(&describe) {
        println!("cargo::rustc-env=FI_COMMIT={commit}");
    }
}

/// What git answers. `None` without git or outside a repository.
fn git(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(arguments)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    let answer = String::from_utf8(output.stdout).ok()?;
    let answer = answer.trim();
    (output.status.success() && !answer.is_empty()).then(|| answer.to_owned())
}
