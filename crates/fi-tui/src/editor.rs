// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The editor of the user on the prompt, in a file that is removed with it.

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Write as _,
    time::Duration,
};

use rustix::process::{Pid, Signal, kill_process};
use tempfile::NamedTempFile;
use tokio::process::{Child, Command};

/// How long a stopped editor has to give the terminal back.
const GRACE: Duration = Duration::from_secs(1);

/// An editor that is running.
#[derive(Debug)]
pub(crate) struct Editing {
    child: Child,
    /// Readable by the user alone.
    file: NamedTempFile,
}

impl Editing {
    /// Starts `editor`, a command line of the shell, on `text`.
    pub(crate) fn start(editor: &OsStr, text: &str) -> Result<Self, String> {
        let failed = |error| format!("cannot start the editor: {error}");
        let mut file = tempfile::Builder::new()
            .prefix("fi-prompt-")
            .suffix(".md")
            .tempfile()
            .map_err(failed)?;
        file.write_all(text.as_bytes()).map_err(failed)?;
        let mut script = OsString::from("exec ");
        script.push(editor);
        script.push(" \"$1\"");
        let child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .arg("sh")
            .arg(file.path())
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        Ok(Self { child, file })
    }

    /// The text of the file, once the editor ends well.
    pub(crate) async fn wait(&mut self) -> Result<String, String> {
        let status = self
            .child
            .wait()
            .await
            .map_err(|error| format!("cannot wait for the editor: {error}"))?;
        if !status.success() {
            return Err(format!("the editor ended with {status}"));
        }
        // By its path: an editor may write by renaming.
        let mut text = fs::read_to_string(self.file.path())
            .map_err(|error| format!("cannot read what the editor wrote: {error}"))?;
        if text.ends_with('\n') {
            text.pop();
        }
        Ok(text)
    }

    /// Ends the editor, so that it gives the terminal back before fi does.
    #[expect(
        clippy::let_underscore_must_use,
        clippy::let_underscore_untyped,
        reason = "an editor that has ended, or does not end, changes nothing"
    )]
    pub(crate) async fn stop(mut self) {
        let pid = self.child.id().and_then(|id| i32::try_from(id).ok());
        if let Some(pid) = pid.and_then(Pid::from_raw) {
            // It may have ended since.
            let _ = kill_process(pid, Signal::TERM);
        }
        // Dropping it kills an editor that stays.
        let _ = tokio::time::timeout(GRACE, self.child.wait()).await;
    }
}
