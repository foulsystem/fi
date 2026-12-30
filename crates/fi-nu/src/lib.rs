// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Nushell, embedded: runs a command, keeps its state, and can always be stopped.

#![expect(
    clippy::result_large_err,
    reason = "the size of ShellError is Nushell's choice"
)]

mod external;
mod print;
mod render;
mod table;

use std::{
    fs::File,
    future::Future,
    io::{self, Write as _},
    ops::Range,
    panic::{self, AssertUnwindSafe},
    path::Path,
    sync::{Arc, atomic::AtomicBool, mpsc},
    thread,
    time::Duration,
};

use nu_protocol::{
    Config, PipelineData, ShellError, Signals, Span, UseAnsiColoring, Value,
    ast::Expr,
    debugger::WithoutDebug,
    engine::{EngineState, Job, Stack, StateWorkingSet, ThreadJob},
    format_cli_error,
};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::{sync::oneshot, time};

pub use table::{Cell, TABLE_BYTES, Table, TableError, table};

/// What a model must know to write Nushell: the description of a tool that runs it.
pub const GUIDE: &str = include_str!("guide.md");

/// How long a stopped command may take to return before its thread is abandoned.
const GRACE: Duration = Duration::from_secs(2);
/// The stack of the thread of a command, that of a main thread: Nushell evaluates recursively.
const STACK: usize = 8 * 1024 * 1024;
/// Set for every command: nothing may wait for a pager or an editor.
const ENV: [(&str, &str); 3] = [
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("GIT_EDITOR", "false"),
];

/// Commands that act on the process they run in: they would replace it, write to its terminal, or
/// fail with a message that asks for a bug report.
const HIDDEN: [&[u8]; 3] = [b"clear", b"exec", b"exit"];

/// Why a command could not be run at all.
#[derive(Debug, thiserror::Error)]
pub enum NuError {
    /// Nushell did not start.
    #[error("cannot start Nushell")]
    Start(#[source] Box<ShellError>),
    /// The startup script is not Nushell.
    #[error("cannot parse the startup script of Nushell: {0}")]
    Script(String),
    /// The log or the thread failed.
    #[error("cannot run the command")]
    Io(#[from] io::Error),
}

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Without an error.
    Done,
    /// With an error, which is at the end of the log.
    Failed,
    /// Stopped by the caller.
    Stopped,
}

/// What a command leaves to the next one: variables, definitions, environment, directory.
#[derive(Clone)]
struct State {
    engine: EngineState,
    stack: Stack,
}

/// A Nushell with its own state and working directory.
pub struct Nu {
    state: State,
}

impl std::fmt::Debug for Nu {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Nu").finish_non_exhaustive()
    }
}

impl Nu {
    /// Starts in `cwd`, an absolute path, with the variables of `env` and no other, and runs
    /// `startup`: what it defines is there in every command.
    ///
    /// # Errors
    ///
    /// When Nushell refuses its own setup, or `startup` fails.
    pub fn new(
        cwd: &Path,
        env: impl IntoIterator<Item = (String, String)>,
        startup: &str,
    ) -> Result<Self, NuError> {
        let mut engine =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let delta = {
            let mut working = StateWorkingSet::new(&engine);
            for name in HIDDEN {
                working.hide_decl(name);
            }
            working.add_decl(Box::new(print::Print));
            working.add_decl(Box::new(external::RunExternal));
            working.render()
        };
        engine.merge_delta(delta).map_err(start)?;
        // Externals get no stdin and no terminal, so nothing can ask a question.
        engine.is_mcp = true;
        let mut config = Config::clone(engine.get_config());
        config.use_ansi_coloring = UseAnsiColoring::False;
        engine.set_config(config);
        let set = ENV.map(|(name, value)| (name.to_owned(), value.to_owned()));
        for (name, value) in env.into_iter().chain(set) {
            let value = if name == "PATH" {
                let directories = value.split(':').map(text).collect();
                Value::list(directories, Span::unknown())
            } else {
                text(&value)
            };
            engine.add_env_var(name, value);
        }
        engine.add_env_var("PWD".to_owned(), text(&cwd.to_string_lossy()));
        engine.generate_nu_constant();
        // `input` and its like fail at once instead of taking the terminal of the program.
        let mut state = State {
            engine,
            stack: Stack::new().suppress_stdin(),
        };
        run_startup(&mut state, startup)?;
        Ok(Self { state })
    }

    /// Runs `source`. What it prints and its last value go to `log`, which must be open for
    /// appending, as they come. When `stop` completes, every process it started is killed.
    ///
    /// # Errors
    ///
    /// When the thread cannot be started, or the log cannot be written.
    pub async fn run(
        &mut self,
        source: &str,
        log: File,
        stop: impl Future<Output = ()>,
    ) -> Result<Ended, NuError> {
        let mut state = self.state.clone();
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        // Nobody sends mail to a command.
        let (sender, _) = mpsc::channel();
        // As a job, each external gets a process group and leaves its pid here.
        let job = ThreadJob::new(signals.clone(), None, true, sender);
        state.engine.set_signals(signals.clone());
        state.engine.current_job.background_thread_job = Some(job.clone());
        state.stack = state
            .stack
            .stdout_file(log.try_clone()?)
            .stderr_file(log.try_clone()?)
            .reset_pipes();

        let (send, mut ended) = oneshot::channel();
        let source = source.to_owned();
        let thread_log = log.try_clone()?;
        thread::Builder::new()
            .name("nu".to_owned())
            .stack_size(STACK)
            .spawn(move || {
                // A panic drops `send`, and with it this state.
                let run = panic::catch_unwind(AssertUnwindSafe(move || {
                    let failed = evaluate(&mut state, &source, &thread_log)?;
                    Ok((state, failed))
                }));
                if let Ok(result) = run {
                    // Nobody waits for an abandoned command.
                    drop(send.send(result));
                }
            })?;

        let (result, stopped): (Option<io::Result<(State, bool)>>, bool) = tokio::select! {
            biased;
            result = &mut ended => (result.ok(), false),
            () = stop => {
                // Again and again: a `try` that catches the interruption clears the signal, and what
                // follows it would run.
                let stopping = async {
                    loop {
                        signals.trigger();
                        kill(&job);
                        time::sleep(Duration::from_millis(20)).await;
                    }
                };
                tokio::select! {
                    result = &mut ended => (result.ok(), true),
                    _ = time::timeout(GRACE, stopping) => (None, true),
                }
            }
        };
        let failed = match result {
            Some(result) => {
                let (state, failed) = result?;
                self.state = state;
                failed
            }
            None if stopped => true,
            None => {
                writeln!(
                    &log,
                    "Nushell crashed. Its state is that of before this command."
                )?;
                true
            }
        };
        Ok(match (stopped, failed) {
            (true, _) => Ended::Stopped,
            (false, true) => Ended::Failed,
            (false, false) => Ended::Done,
        })
    }

    /// Where `source` runs an external command whose output nothing in it reads: not piped, not
    /// redirected, not in a block. Without the `^`. Nothing when `source` cannot be parsed.
    #[must_use]
    pub fn externals(&self, source: &str) -> Vec<Range<usize>> {
        let mut working = StateWorkingSet::new(&self.state.engine);
        let block = nu_parser::parse(&mut working, None, source.as_bytes(), false);
        if !working.parse_errors.is_empty() {
            return Vec::new();
        }
        let Some(base) = working.files().last().map(|file| file.covered_span.start) else {
            return Vec::new();
        };
        block
            .pipelines
            .iter()
            .filter_map(|pipeline| match *pipeline.elements.as_slice() {
                [ref only] if only.redirection.is_none() => Some(&only.expr),
                _ => None,
            })
            .filter(|expression| matches!(expression.expr, Expr::ExternalCall(..)))
            .filter_map(|expression| {
                let start = expression.span.start.checked_sub(base)?;
                let end = expression.span.end.checked_sub(base)?;
                let found = source.get(start..end)?;
                let caret = usize::from(found.starts_with('^'));
                Some(start.saturating_add(caret)..end)
            })
            // A lone `^` parses as a call of nothing, and a form feed as the name of a command.
            .filter(|range| {
                source
                    .get(range.clone())
                    .is_some_and(|command| !command.trim().is_empty())
            })
            .collect()
    }
}

impl Drop for Nu {
    /// Kills what `job spawn` left running.
    fn drop(&mut self) {
        let Ok(jobs) = self.state.engine.jobs.lock() else {
            return;
        };
        for (_, job) in jobs.iter() {
            if let Job::Thread(ref job) = *job {
                kill(job);
            }
        }
    }
}

/// Runs the startup script. Its value is dropped.
fn run_startup(state: &mut State, source: &str) -> Result<(), NuError> {
    let (block, delta) = {
        let mut working = StateWorkingSet::new(&state.engine);
        let block = nu_parser::parse(&mut working, None, source.as_bytes(), false);
        if let Some(error) = working.parse_errors.first() {
            return Err(NuError::Script(error.to_string()));
        }
        if let Some(error) = working.compile_errors.first() {
            return Err(NuError::Script(error.to_string()));
        }
        (block, working.render())
    };
    state.engine.merge_delta(delta).map_err(start)?;
    let State {
        ref engine,
        ref mut stack,
    } = *state;
    nu_engine::eval_block::<WithoutDebug>(engine, stack, &block, PipelineData::empty())
        .and_then(|output| output.body.into_value(Span::unknown()))
        .map_err(start)?;
    Ok(())
}

fn start(error: ShellError) -> NuError {
    NuError::Start(Box::new(error))
}

fn text(value: &str) -> Value {
    Value::string(value, Span::unknown())
}

/// Kills the process groups of a job. Killing only its processes would leave their children, which
/// hold the output open.
fn kill(job: &ThreadJob) {
    for pid in job.collect_pids() {
        if let Some(group) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
            // It may have ended by itself.
            kill_process_group(group, Signal::KILL).unwrap_or_default();
        }
    }
}

/// Runs `source` and writes its value or its error to the log. Returns whether it failed.
fn evaluate(state: &mut State, source: &str, mut log: &File) -> io::Result<bool> {
    let (block, delta) = {
        let mut working = StateWorkingSet::new(&state.engine);
        let block = nu_parser::parse(&mut working, None, source.as_bytes(), false);
        if let Some(error) = working.parse_errors.first() {
            let error = format_cli_error(Some(&state.stack), &working, error, None);
            writeln!(log, "{error}")?;
            return Ok(true);
        }
        if let Some(error) = working.compile_errors.first() {
            let error = format_cli_error(Some(&state.stack), &working, error, None);
            writeln!(log, "{error}")?;
            return Ok(true);
        }
        (block, working.render())
    };
    let shown = state
        .engine
        .merge_delta(delta)
        .and_then(|()| show(state, &block, log));
    match shown {
        Ok(()) => Ok(false),
        Err(error) => {
            let working = StateWorkingSet::new(&state.engine);
            let error = format_cli_error(Some(&state.stack), &working, &error, None);
            writeln!(log, "{error}")?;
            Ok(true)
        }
    }
}

/// Runs a block and writes its value.
fn show(
    state: &mut State,
    block: &nu_protocol::ast::Block,
    mut log: &File,
) -> Result<(), ShellError> {
    let State {
        ref engine,
        ref mut stack,
    } = *state;
    let output =
        nu_engine::eval_block::<WithoutDebug>(engine, stack, block, PipelineData::empty())?.body;
    if let PipelineData::ByteStream(stream, ..) = output {
        return stream.write_to(&mut log);
    }
    let value = output.into_value(Span::unknown())?;
    render::write(engine, value, log, true)
}

#[cfg(test)]
mod tests;
