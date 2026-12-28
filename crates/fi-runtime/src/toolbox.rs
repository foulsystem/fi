//! The tools of a session, and how a call of one runs.

use std::{
    error::Error,
    fs::File,
    io, iter,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use fi_core::{Call, Cancel, Content, ToolOutput, ToolSpec, Tools};
use fi_nu::{Ended, Nu, NuError};
use serde_json::{Map, Value, json, value::to_raw_value};
use tokio::{sync::Mutex, time};

use crate::{output::limited, rtk::Rtk};

/// The name of the tool that runs Nushell.
const NU: &str = "nu";
/// How long a command may run when the call does not say.
const TIMEOUT: Duration = Duration::from_secs(600);
/// The size of the output above which a command is stopped, so that it cannot fill the disk.
const MOST_OUTPUT: u64 = 1024 * 1024 * 1024;
/// How often the size of the output is looked at.
const LOOK: Duration = Duration::from_millis(250);
/// The line that ends the output of a cancelled command.
const CANCELLED: &str = "cancelled by user";

/// Why a call gave no result of its own. The model reads it.
#[derive(Debug, thiserror::Error)]
enum ToolError {
    #[error("unknown tool {0}")]
    Unknown(String),
    #[error("the input is not a JSON object")]
    Input(#[source] serde_json::Error),
    #[error("unknown field `{0}`")]
    Field(String),
    #[error("`command` must be given, as a string")]
    Command,
    #[error("`timeout_secs` must be an integer of at least 1")]
    Timeout,
    #[error("cannot create the output file {}", path.display())]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Run(NuError),
    #[error("cannot read the output {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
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
    let input = json!({
        "type": "object",
        "properties": {
            "command": {"type": "string"},
            "timeout_secs": {"type": "integer", "minimum": 1_u64, "description": timeout},
        },
        "required": ["command"],
        "additionalProperties": false,
    });
    Ok(vec![ToolSpec {
        name: NU.to_owned(),
        description: fi_nu::GUIDE.to_owned(),
        input: to_raw_value(&input)?,
    }])
}

/// What runs a command.
#[derive(Debug)]
struct Shell {
    nu: Nu,
    rtk: Rtk,
}

/// The tools of a session.
#[derive(Debug)]
pub struct Toolbox {
    specs: Vec<ToolSpec>,
    /// One call at a time: each starts from what the last one left.
    shell: Mutex<Shell>,
    /// Where the full output of each call is saved.
    directory: PathBuf,
}

impl Toolbox {
    /// Starts a Nushell in `cwd`, an absolute path, with the variables of `env` and no other. The
    /// full output of each call is saved in `directory`, that of the session. Without `rtk`, rtk
    /// is never started.
    ///
    /// # Errors
    ///
    /// When Nushell does not start.
    pub fn new(
        directory: &Path,
        cwd: &Path,
        env: impl IntoIterator<Item = (String, String)>,
        rtk: bool,
    ) -> Result<Self, NuError> {
        let env: Vec<(String, String)> = env.into_iter().collect();
        let shell = Shell {
            nu: Nu::new(cwd, env.clone())?,
            rtk: Rtk::new(cwd, env, rtk),
        };
        Ok(Self {
            specs: specs().map_err(io::Error::from)?,
            shell: Mutex::new(shell),
            directory: directory.to_owned(),
        })
    }

    async fn call(&self, call: &Call, cancel: &Cancel) -> Result<ToolOutput, ToolError> {
        if call.name != NU {
            return Err(ToolError::Unknown(call.name.clone()));
        }
        let Input { command, timeout } = Input::parse(call.input.get())?;
        let mut shell = self.shell.lock().await;
        let Shell {
            ref mut nu,
            ref mut rtk,
        } = *shell;
        let externals = nu.externals(&command);
        let source = tokio::select! {
            biased;
            () = cancelled(cancel) => return Ok(reply(CANCELLED.to_owned(), true)),
            source = rtk.rewrite(&command, &externals) => source,
        };
        let (path, log) = create_output(&self.directory)?;
        let watched: File = log
            .try_clone()
            .map_err(|source| ToolError::Run(source.into()))?;
        let mut why: Option<String> = None;
        let stop = async { why = Some(must_stop(cancel, timeout, &watched).await) };
        let ended = nu.run(&source, log, stop).await.map_err(ToolError::Run)?;
        let mut text = limited(&path).map_err(|source| ToolError::Read { path, source })?;
        if let Some(why) = why {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&why);
        }
        Ok(reply(text, ended != Ended::Done))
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

/// The input of `nu`.
struct Input {
    command: String,
    timeout: Duration,
}

impl Input {
    fn parse(input: &str) -> Result<Self, ToolError> {
        let fields: Map<String, Value> = serde_json::from_str(input).map_err(ToolError::Input)?;
        let mut command: Option<String> = None;
        let mut timeout = TIMEOUT;
        for (name, value) in fields {
            match name.as_str() {
                "command" => {
                    command = Some(value.as_str().ok_or(ToolError::Command)?.to_owned());
                }
                "timeout_secs" => {
                    let seconds: u64 = value
                        .as_u64()
                        .filter(|seconds| *seconds > 0)
                        .ok_or(ToolError::Timeout)?;
                    timeout = Duration::from_secs(seconds);
                }
                _ => return Err(ToolError::Field(name)),
            }
        }
        Ok(Self {
            command: command.ok_or(ToolError::Command)?,
            timeout,
        })
    }
}

fn reply(text: String, failed: bool) -> ToolOutput {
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
async fn cancelled(cancel: &Cancel) {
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
