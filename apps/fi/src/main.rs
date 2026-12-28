//! `fi "<prompt>"`: one prompt, answered in a new session. `fi login` and `fi logout`.

mod login;
mod screen;

use std::{
    env, error::Error, ffi::OsString, future, io, iter, path::PathBuf, process, process::ExitCode,
};

use clap::{CommandFactory as _, Parser, Subcommand, error::ErrorKind};
use fi_anthropic::{Anthropic, AnthropicError, DEFAULT_MODEL, Login, LoginError, Method};
use fi_core::{Effort, Event, Limits, LoopError, Outcome};
use fi_runtime::{NuError, Toolbox};
use fi_store::{Store, StoreError};
use mimalloc::MiMalloc;
use tokio::sync::{mpsc, watch};

use crate::screen::Screen;

/// Faster than the system's on large tables and JSON, and much faster than musl's on threads.
#[global_allocator]
static ALLOCATOR: MiMalloc = MiMalloc;

/// The effort of a session.
const EFFORT: Effort = Effort::High;
/// The turns one prompt may take.
const TURNS: u32 = 200;
/// The context size that stops the loop: none, since nothing compacts yet.
const CONTEXT: u64 = u64::MAX;
/// The exit code of a prompt stopped by a limit or a refusal.
const STOPPED: u8 = 3;
/// The exit code of a cancelled prompt.
const CANCELLED: u8 = 130;
/// The variables of fi that commands do not get.
const SECRETS: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// A minimal coding agent.
#[derive(Debug, Parser)]
#[command(args_conflicts_with_subcommands = true, disable_help_subcommand = true)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// What to ask.
    prompt: Option<String>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sign in with a Claude subscription.
    Login {
        /// Paste a code from a page of Claude, for a machine without a browser.
        #[arg(long)]
        code: bool,
    },
    /// Forget the sign-in.
    Logout,
}

/// Why `fi` failed.
#[derive(Debug, thiserror::Error)]
enum FiError {
    #[error("cannot find the home directory: set HOME or XDG_DATA_HOME")]
    Home,
    #[error("cannot read the working directory")]
    Cwd(#[source] io::Error),
    #[error("no credential: run fi login, or set ANTHROPIC_API_KEY")]
    NoCredential,
    #[error(transparent)]
    Login(#[from] LoginError),
    #[error(transparent)]
    Provider(#[from] AnthropicError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Loop(#[from] LoopError<AnthropicError, StoreError>),
    #[error("cannot describe the tools")]
    Specs(#[source] io::Error),
    #[error(transparent)]
    Nu(#[from] NuError),
    #[error("cannot write the answer")]
    Write(#[source] io::Error),
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(code) => code,
        Err(error) => {
            let first: &dyn Error = &error;
            eprintln!("error: {first}");
            for cause in iter::successors(first.source(), |cause| (*cause).source()) {
                eprintln!("caused by: {cause}");
            }
            ExitCode::FAILURE
        }
    }
}

/// Does what the arguments ask for.
async fn run(args: Args) -> Result<ExitCode, FiError> {
    match (args.command, args.prompt) {
        (Some(Command::Login { code }), _) => {
            let method = if code { Method::Code } else { Method::Browser };
            login::sign_in(&Login::at(&data_dir()?), method).await?;
        }
        (Some(Command::Logout), _) => login::sign_out(&Login::at(&data_dir()?))?,
        (None, Some(prompt)) => return ask(prompt).await.map(report),
        (None, None) => Args::command()
            .error(ErrorKind::MissingRequiredArgument, "a prompt is required")
            .exit(),
    }
    Ok(ExitCode::SUCCESS)
}

/// The provider of the stored login, else of the key in the environment, and what the session
/// line calls it.
fn provider(login: Login) -> Result<(Anthropic, &'static str), FiError> {
    if login.is_stored()? {
        let provider = Anthropic::from_login(login, DEFAULT_MODEL)?;
        return Ok((provider, "Claude subscription"));
    }
    match Anthropic::from_env(DEFAULT_MODEL) {
        Ok(provider) => Ok((provider, "API key")),
        Err(AnthropicError::MissingKey) => Err(FiError::NoCredential),
        Err(error) => Err(error.into()),
    }
}

/// Answers a prompt in a new session.
async fn ask(prompt: String) -> Result<Outcome, FiError> {
    let data = data_dir()?;
    // Before the store, so that a missing credential leaves no empty session.
    let (provider, credential) = provider(Login::at(&data))?;
    let store = Store::open(&data)?;
    let cwd: PathBuf = env::current_dir().map_err(FiError::Cwd)?;
    let specs = fi_runtime::specs()
        .map_err(io::Error::from)
        .map_err(FiError::Specs)?;
    let mut session = fi_runtime::start(store, &cwd, &specs, EFFORT)?;
    eprintln!("session {}, {credential}", session.id());
    let tools = Toolbox::new(session.directory(), &cwd, tool_env(env::vars_os()))?;

    let (cancel, cancelled) = watch::channel(false);
    tokio::spawn(interrupt(cancel));
    let (events, mut shown) = mpsc::unbounded_channel::<Event>();
    let mut limits = Limits {
        turns: TURNS,
        context: CONTEXT,
    };
    let mut screen = Screen::default();
    let answer = async {
        let outcome = fi_runtime::prompt(
            &provider,
            &tools,
            &mut session,
            prompt,
            &mut limits,
            &events,
            &cancelled,
        )
        .await;
        // Ends the display.
        drop(events);
        outcome
    };
    let display = async {
        while let Some(event) = shown.recv().await {
            screen.show(event)?;
        }
        Ok(())
    };
    let (outcome, displayed): (_, io::Result<()>) = tokio::join!(answer, display);
    let ended = screen.end();
    displayed.and(ended).map_err(FiError::Write)?;
    Ok(outcome?)
}

/// The variables commands get: those of `vars` that are UTF-8 and not in [`SECRETS`].
fn tool_env(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|variable| !SECRETS.contains(&variable.0.as_str()))
        .collect()
}

/// The first Ctrl-C cancels, the second exits at once.
async fn interrupt(cancel: watch::Sender<bool>) {
    if tokio::signal::ctrl_c().await.is_ok() {
        cancel.send_replace(true);
        if tokio::signal::ctrl_c().await.is_ok() {
            process::exit(i32::from(CANCELLED));
        }
    }
    // Dropping the sender would cancel.
    future::pending::<()>().await;
}

/// `$XDG_DATA_HOME/fi`, else `~/.local/share/fi`.
fn data_dir() -> Result<PathBuf, FiError> {
    let xdg: Option<PathBuf> = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        // The XDG specification ignores an empty or relative path.
        .filter(|path| path.is_absolute());
    let base: PathBuf = match xdg {
        Some(base) => base,
        None => env::home_dir().ok_or(FiError::Home)?.join(".local/share"),
    };
    Ok(base.join("fi"))
}

/// Says why the loop stopped, when the model was not done.
fn report(outcome: Outcome) -> ExitCode {
    let (code, why): (u8, &str) = match outcome {
        Outcome::Done => return ExitCode::SUCCESS,
        Outcome::Cancelled => (CANCELLED, "cancelled"),
        Outcome::Length => (STOPPED, "stopped: the response reached the output limit"),
        Outcome::Refusal => (STOPPED, "stopped: the model declined"),
        Outcome::ContextFull => (STOPPED, "stopped: the context is full"),
        Outcome::MaxTurns => (STOPPED, "stopped: no turns are left"),
    };
    eprintln!("{why}");
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};

    use super::tool_env;

    #[test]
    fn commands_get_no_api_credential() {
        let not_utf8 = || OsString::from_vec(vec![0xff]);
        let vars = [
            ("ANTHROPIC_API_KEY".into(), "key".into()),
            ("ANTHROPIC_AUTH_TOKEN".into(), "token".into()),
            ("PATH".into(), "/bin".into()),
            (not_utf8(), "value".into()),
            ("NAME".into(), not_utf8()),
        ];
        assert_eq!(tool_env(vars), [("PATH".to_owned(), "/bin".to_owned())]);
    }
}
