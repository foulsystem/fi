// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `run-external`, for which a search of `rg` without a match is no failure.

use std::{
    io, mem,
    path::Path,
    process::ExitStatus,
    sync::{PoisonError, mpsc},
    thread,
};

use nu_command::External;
use nu_engine::CallExt as _;
use nu_protocol::{
    ByteStreamSource, OutDest, PipelineData, ShellError, Signature, Value,
    engine::{Call, Command, EngineState, Stack},
    process::{ChildProcess, ExitStatusFuture},
    shell_error::generic::GenericError,
};

/// Runs every external command, as Nushell calls the last command of this name.
#[derive(Clone)]
pub(crate) struct RunExternal;

impl Command for RunExternal {
    fn name(&self) -> &str {
        External.name()
    }

    fn description(&self) -> &str {
        External.description()
    }

    fn signature(&self) -> Signature {
        External.signature()
    }

    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let words: Vec<Value> = call.rest(engine, stack, 0)?;
        // `complete` asks for separate pipes, and reports the exit code, which stays the real one.
        // `save` and `tee` ask for the same, so a search without a match still fails into them.
        let forgiven = is_rg(&words) && !matches!(*stack.stdout(), OutDest::PipeSeparate);
        let output = External.run(engine, stack, call, input)?;
        if forgiven
            && let PipelineData::ByteStream(ref stream, _) = output
            && let ByteStreamSource::Child(ref child) = *stream.source()
        {
            forgive_no_match(child).map_err(|error| {
                ShellError::Generic(GenericError::new(
                    "cannot wait for rg",
                    error.to_string(),
                    call.head,
                ))
            })?;
        }
        Ok(output)
    }
}

/// Whether `words` run `rg`, itself or through rtk, which ends with the exit code of `rg`.
fn is_rg(words: &[Value]) -> bool {
    let is = |word: Option<&Value>, name: &str| {
        word.and_then(|word| word.coerce_str().ok())
            .is_some_and(|word| {
                Path::new(&*word)
                    .file_name()
                    .is_some_and(|file| file == name)
            })
    };
    is(words.first(), "rg") || (is(words.first(), "rtk") && is(words.get(1), "rg"))
}

/// Makes the exit code 1 of `child` a success. A real error of `rg` is a 2.
fn forgive_no_match(child: &ChildProcess) -> io::Result<()> {
    let future = child.clone_exit_status_future();
    let mut future = future.lock().unwrap_or_else(PoisonError::into_inner);
    if let ExitStatusFuture::Running(ref mut status) = *future {
        let (sender, receiver) = mpsc::channel();
        let status = mem::replace(status, receiver);
        thread::Builder::new()
            .name("rg exit code".to_owned())
            .spawn(move || {
                // Without a status, the dropped sender says so.
                if let Ok(ended) = status.recv() {
                    let ended = ended.map(|ended| match ended.code() {
                        1_i32 => ExitStatus::default().into(),
                        _ => ended,
                    });
                    // Nobody may wait for it any more.
                    drop(sender.send(ended));
                }
            })?;
    }
    Ok(())
}
