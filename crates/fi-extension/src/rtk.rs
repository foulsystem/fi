//! [rtk](https://github.com/rtk-ai/rtk) shortens what many commands print. It is asked about one
//! command at a time.

use std::{
    io,
    ops::Range,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::{process::Command, time};

/// How long rtk may take to answer about one command.
const ANSWER: Duration = Duration::from_secs(2);

/// rtk, as the commands would find it.
#[derive(Debug)]
pub struct Rtk {
    cwd: PathBuf,
    env: Vec<(String, String)>,
    /// rtk is turned off, or was not found: it is not looked for again.
    off: bool,
}

impl Rtk {
    /// The rtk that commands run in `cwd` with the variables of `env` would find. It is not
    /// started unless `enabled`.
    #[must_use]
    pub fn new(cwd: &Path, env: Vec<(String, String)>, enabled: bool) -> Self {
        Self {
            cwd: cwd.to_owned(),
            env,
            off: !enabled,
        }
    }

    /// `source` with `rtk` in front of the commands it takes among `externals`, the ranges of its
    /// external commands, in order and apart.
    pub async fn rewrite(&mut self, source: &str, externals: &[Range<usize>]) -> String {
        let mut accepted: Vec<Range<usize>> = Vec::new();
        for range in externals.iter().rev() {
            if self.off {
                break;
            }
            if let Some(command) = source.get(range.clone())
                && self.takes(command).await
            {
                accepted.push(range.clone());
            }
        }
        apply(source, &accepted)
    }

    /// Whether rtk answers that `command` is run by putting `rtk` in front of it.
    async fn takes(&mut self, command: &str) -> bool {
        let mut rtk = Command::new("rtk");
        rtk.args(["rewrite", "--", command])
            .env_clear()
            .envs(self.env.iter().cloned())
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        match time::timeout(ANSWER, rtk.output()).await {
            // 3 is the code of an answer the user would be asked about.
            Ok(Ok(answer)) => {
                matches!(answer.status.code(), Some(0_i32 | 3_i32))
                    && answer.stdout.strip_prefix(b"rtk ") == Some(command.as_bytes())
            }
            Ok(Err(error)) => {
                self.off = error.kind() == io::ErrorKind::NotFound;
                false
            }
            Err(_) => false,
        }
    }
}

/// `source` with `rtk` in front of each accepted command, in place of its `^` when it has one.
/// The ranges are apart and go from the last to the first, so that a change moves none of those
/// still to do.
pub(crate) fn apply(source: &str, accepted: &[Range<usize>]) -> String {
    let mut changed = source.to_owned();
    for range in accepted {
        if let Some(before) = source.get(..range.start) {
            let start = before.strip_suffix('^').map_or(range.start, str::len);
            changed.replace_range(start..range.start, "rtk ");
        }
    }
    changed
}
