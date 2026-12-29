// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Putting text in the clipboard.

use std::{
    io::{self, Write as _},
    process::{Command, Stdio},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};

/// Puts `text` in the clipboard: with `pbcopy` on macOS, and else by asking the terminal with OSC
/// 52, which also works through SSH but which not every terminal obeys.
pub(crate) fn copy(text: &str) -> io::Result<()> {
    if cfg!(target_os = "macos") && pipe(&mut Command::new("pbcopy"), text).is_ok() {
        return Ok(());
    }
    let mut out = io::stdout().lock();
    write!(out, "\u{1b}]52;c;{}\u{7}", STANDARD.encode(text))?;
    out.flush()
}

/// Writes `text` to `command`, and waits for it to end well.
fn pipe(command: &mut Command, text: &str) -> io::Result<()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Closed when written, so that the command ends.
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(text.as_bytes()),
        None => Ok(()),
    };
    let status = child.wait()?;
    written?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("the command ended with {status}")))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use super::pipe;

    #[test]
    fn the_command_gets_the_text_and_says_whether_it_took_it() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("copied");
        let shell = |script: &str| {
            let mut command = Command::new("sh");
            command.arg("-c").arg(script).arg(&file);
            command
        };
        pipe(&mut shell("cat > \"$0\""), "two\nlines 漢").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "two\nlines 漢");

        assert!(pipe(&mut shell("cat > /dev/null; exit 3"), "text").is_err());
        assert!(pipe(&mut Command::new(directory.path().join("none")), "text").is_err());
    }
}
