//! The tools of a session, and how a call of one runs.

use std::{
    error::Error,
    fs::File,
    io, iter,
    ops::Range,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use fi_core::{Call, Cancel, Content, ToolOutput, ToolSpec, Tools};
use fi_extension::Extensions;
use fi_nu::{Ended, Nu, NuError};
use fi_tools::{Contents, EditError, ReadError, WriteError};
use serde_json::{Value, json, value::to_raw_value};
use tokio::{sync::Mutex, time};

use crate::{
    input::{EDIT, Input, InputError, NU, READ, TIMEOUT, WRITE},
    output::limited,
};

/// The size of the output above which a command is stopped, so that it cannot fill the disk.
const MOST_OUTPUT: u64 = 1024 * 1024 * 1024;
/// How often the size of the output is looked at.
const LOOK: Duration = Duration::from_millis(250);
/// The line that ends the output of a cancelled command.
pub(crate) const CANCELLED: &str = "cancelled by user";

/// Why a call gave no result of its own. The model reads it.
#[derive(Debug, thiserror::Error)]
enum ToolError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("cannot create the output file {}", path.display())]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Run(NuError),
    #[error("cannot read the output {}", path.display())]
    Output {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Edit(#[from] EditError),
    #[error(transparent)]
    Write(#[from] WriteError),
}

/// The tools fi has, as a new session stores them.
///
/// # Errors
///
/// When a schema cannot be written as JSON.
pub fn specs() -> Result<Vec<ToolSpec>, serde_json::Error> {
    let timeout = format!(
        "Stop the command after this many seconds. Default: {}.",
        TIMEOUT.as_secs()
    );
    let text = json!({"type": "string"});
    let number = json!({"type": "integer", "minimum": 1_u64});
    let edit = json!({
        "type": "object",
        "properties": {"old": text, "new": text},
        "required": ["old", "new"],
        "additionalProperties": false,
    });
    Ok(vec![
        spec(
            NU,
            fi_nu::GUIDE,
            &json!({
                "command": text,
                "timeout_secs": {"type": "integer", "minimum": 1_u64, "description": timeout},
            }),
            &["command"],
        )?,
        spec(
            READ,
            "Reads a file: whole lines of text, up to 16 KiB a call, or an image or a PDF. \
             `offset` is the first line, `limit` the number of lines. A relative path starts at \
             the working directory given in the system prompt.",
            &json!({"path": text, "offset": number, "limit": number}),
            &["path"],
        )?,
        spec(
            EDIT,
            "Replaces pieces of a file. Each `old` is the exact text, there once in the file as \
             it is before the call; edits do not overlap. If one is wrong, nothing changes. A \
             relative path starts at the working directory given in the system prompt.",
            &json!({"path": text, "edits": {"type": "array", "items": edit, "minItems": 1_u64}}),
            &["path", "edits"],
        )?,
        spec(
            WRITE,
            "Creates or replaces a file, and creates its directories. A relative path starts at \
             the working directory given in the system prompt.",
            &json!({"path": text, "content": text}),
            &["path", "content"],
        )?,
    ])
}

/// A tool that takes an object of `properties`, of which `required` must be given.
fn spec(
    name: &str,
    description: &str,
    properties: &Value,
    required: &[&str],
) -> Result<ToolSpec, serde_json::Error> {
    let input = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    });
    Ok(ToolSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        input: to_raw_value(&input)?,
    })
}

/// The tools of a session.
#[derive(Debug)]
pub struct Toolbox {
    specs: Vec<ToolSpec>,
    /// One call at a time: each starts from what the last one left.
    shell: Mutex<Nu>,
    extensions: Arc<Extensions>,
    /// Where the full output of each call is saved.
    directory: PathBuf,
    /// Where a relative path starts.
    cwd: PathBuf,
    /// Whether the next command that runs has to say that the shell is new.
    new_shell: AtomicBool,
}

impl Toolbox {
    /// Starts a Nushell in `cwd`, an absolute path, with the variables of `env` and no other. The
    /// full output of each call is saved in `directory`, that of the session. The external
    /// commands go through `extensions`. In a `resumed` session, the first command that runs says
    /// that what earlier ones left in the shell is gone.
    ///
    /// # Errors
    ///
    /// When Nushell does not start.
    pub fn new(
        directory: &Path,
        cwd: &Path,
        env: impl IntoIterator<Item = (String, String)>,
        extensions: Arc<Extensions>,
        resumed: bool,
    ) -> Result<Self, NuError> {
        let shell = Nu::new(cwd, env)?;
        Ok(Self {
            specs: specs().map_err(io::Error::from)?,
            shell: Mutex::new(shell),
            extensions,
            directory: directory.to_owned(),
            cwd: cwd.to_owned(),
            new_shell: AtomicBool::new(resumed),
        })
    }

    async fn call(&self, call: &Call, cancel: &Cancel) -> Result<ToolOutput, ToolError> {
        match Input::parse(&call.name, call.input.get())? {
            Input::Nu { command, timeout } => self.nu(&command, timeout, cancel).await,
            Input::Read {
                path,
                offset,
                limit,
            } => {
                let content = match fi_tools::read(&self.cwd.join(path), offset, limit)? {
                    Contents::Text { status, text } => {
                        vec![Content::Text(status), Content::Text(text)]
                    }
                    Contents::Media { mime, data } => vec![Content::Media {
                        mime: mime.to_owned(),
                        data,
                    }],
                };
                Ok(ToolOutput {
                    content,
                    failed: false,
                })
            }
            Input::Edit { path, edits } => {
                let said = fi_tools::edit(&self.cwd.join(path), &edits)?;
                Ok(reply(said, false))
            }
            Input::Write { path, content } => {
                let said = fi_tools::write(&self.cwd.join(path), &content)?;
                Ok(reply(said, false))
            }
        }
    }

    async fn nu(
        &self,
        command: &str,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<ToolOutput, ToolError> {
        let mut nu = self.shell.lock().await;
        let externals = nu.externals(command);
        let source = tokio::select! {
            biased;
            () = cancelled(cancel) => return Ok(reply(CANCELLED.to_owned(), true)),
            source = self.changed(command, &externals) => source,
        };
        let (path, log) = create_output(&self.directory)?;
        let watched: File = log
            .try_clone()
            .map_err(|source| ToolError::Run(source.into()))?;
        let mut why: Option<String> = None;
        let stop = async { why = Some(must_stop(cancel, timeout, &watched).await) };
        let ended = nu.run(&source, log, stop).await.map_err(ToolError::Run)?;
        let mut text = limited(&path).map_err(|source| ToolError::Output { path, source })?;
        if self.new_shell.swap(false, Ordering::Relaxed) {
            let cwd = self.cwd.display();
            text = format!(
                "new shell in {cwd}: earlier variables, definitions and cd are gone\n{text}"
            );
        }
        if let Some(why) = why {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&why);
        }
        Ok(reply(text, ended != Ended::Done))
    }

    /// `source` with what the extensions make of its external commands, at `externals`.
    async fn changed(&self, source: &str, externals: &[Range<usize>]) -> String {
        let mut changed = source.to_owned();
        // From the last, so that a change moves none of those still to do.
        for range in externals.iter().rev() {
            if let Some(command) = source.get(range.clone()) {
                let new = self.extensions.command(command.to_owned()).await;
                if new != command {
                    put(&mut changed, range, &new);
                }
            }
        }
        changed
    }
}

/// Puts `command` in place of the external command at `range`. It gets a `^` if that had none, so
/// that it cannot name a command of Nushell.
pub(crate) fn put(source: &mut String, range: &Range<usize>, command: &str) {
    if let Some(before) = source.get(..range.start) {
        let caret = if before.ends_with('^') { "" } else { "^" };
        source.replace_range(range.clone(), &format!("{caret}{command}"));
    }
}

impl Tools for Toolbox {
    fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    async fn run(&self, call: &Call, cancel: &Cancel) -> ToolOutput {
        self.call(call, cancel)
            .await
            .unwrap_or_else(|error| reply(explain(&error), true))
    }
}

pub(crate) fn reply(text: String, failed: bool) -> ToolOutput {
    ToolOutput {
        content: vec![Content::Text(text)],
        failed,
    }
}

/// An error and its causes, in one line.
fn explain(error: &dyn Error) -> String {
    let chain: Vec<String> = iter::successors(Some(error), |cause| (*cause).source())
        .map(ToString::to_string)
        .collect();
    chain.join(": ")
}

/// Creates the first free `<n>.txt` of `directory`, for appending.
fn create_output(directory: &Path) -> Result<(PathBuf, File), ToolError> {
    let mut number: u64 = 0;
    loop {
        number = number.saturating_add(1);
        let path = directory.join(format!("{number}.txt"));
        let new = File::options()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        match new {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => return Err(ToolError::Create { path, source }),
        }
    }
}

/// Completes when the user cancels.
pub(crate) async fn cancelled(cancel: &Cancel) {
    // A dropped sender cancels too, so its error is the same answer.
    drop(cancel.clone().wait_for(|stop| *stop).await);
}

/// Completes when a command must stop, with the line that says why.
async fn must_stop(cancel: &Cancel, timeout: Duration, log: &File) -> String {
    tokio::select! {
        biased;
        () = cancelled(cancel) => CANCELLED.to_owned(),
        () = time::sleep(timeout) => format!("timed out after {} s", timeout.as_secs()),
        () = overflows(log) => "stopped: more than 1 GiB of output".to_owned(),
    }
}

/// Completes when `log` passes [`MOST_OUTPUT`].
async fn overflows(log: &File) {
    let mut look = time::interval(LOOK);
    while !log.metadata().is_ok_and(|log| log.len() > MOST_OUTPUT) {
        look.tick().await;
    }
}

#[cfg(test)]
mod tests;
