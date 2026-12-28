// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! [rtk](https://github.com/rtk-ai/rtk) shortens what many commands print.

use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{process::Command, time};

use crate::{Extension, hook};

/// How long rtk may take to answer about one command.
const ANSWER: Duration = Duration::from_secs(2);

/// Puts `rtk` in front of the commands it takes. It is the rtk that commands run in `cwd` with the
/// variables of `env` would find.
#[must_use]
pub fn extension(cwd: &Path, env: Vec<(String, String)>) -> Extension {
    within(ANSWER, cwd, env)
}

/// [`extension`], with how long rtk may take to answer.
fn within(limit: Duration, cwd: &Path, env: Vec<(String, String)>) -> Extension {
    let rtk = Arc::new(Rtk {
        limit,
        cwd: cwd.to_owned(),
        env,
        missing: AtomicBool::new(false),
    });
    Extension {
        command: hook(move |command| Arc::clone(&rtk).rewrite(command)),
        ..Extension::default()
    }
}

struct Rtk {
    limit: Duration,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    /// rtk was not found: it is not looked for again.
    missing: AtomicBool,
}

impl Rtk {
    async fn rewrite(self: Arc<Self>, command: String) -> String {
        if !self.missing.load(Ordering::Relaxed) && self.takes(&command).await {
            format!("rtk {command}")
        } else {
            command
        }
    }

    /// Whether rtk answers that `command` is run by putting `rtk` in front of it.
    async fn takes(&self, command: &str) -> bool {
        let mut rtk = Command::new("rtk");
        rtk.args(["rewrite", "--", command])
            .env_clear()
            .envs(self.env.iter().cloned())
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        match time::timeout(self.limit, rtk.output()).await {
            // 3 is the code of an answer the user would be asked about.
            Ok(Ok(answer)) => {
                matches!(answer.status.code(), Some(0_i32 | 3_i32))
                    && answer.stdout.strip_prefix(b"rtk ") == Some(command.as_bytes())
            }
            Ok(Err(error)) => {
                let missing = error.kind() == io::ErrorKind::NotFound;
                self.missing.store(missing, Ordering::Relaxed);
                false
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        path::{Path, PathBuf},
        process::{self, Command},
        time::{Duration, Instant},
    };

    use super::{extension, within};
    use crate::{Extension, Hook};

    /// A `rtk` that answers `rewrite` as a test needs.
    const RTK: &str = r#"#!/bin/sh
[ "$1 $2" = "rewrite --" ] || exit 1
case "$3" in
    asked) printf "rtk $3"; exit 3 ;;
    allowed) printf "rtk $3"; exit 0 ;;
    other) printf "rtk ls"; exit 0 ;;
    refused) printf "rtk $3"; exit 1 ;;
    slow) exec sleep 10 ;;
esac
exit 1
"#;

    /// A directory of programs, removed when dropped.
    struct Bin(PathBuf);

    impl Bin {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("fi-extension-{}-{name}", process::id()));
            drop(fs::remove_dir_all(&path));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn install_rtk(&self) {
            let script = self.0.join("rtk.sh");
            fs::write(&script, RTK).unwrap();
            // Another process writes the program: a test that forks while it is open for writing
            // here would make running it fail.
            let installed = Command::new("install")
                .args(["-m", "755"])
                .args([script, self.0.join("rtk")])
                .status()
                .unwrap();
            assert!(installed.success());
        }

        /// The hook, with time for an answer even on a busy machine.
        fn hook(&self) -> Hook<String, String> {
            self.hook_of(|cwd, env| within(Duration::from_secs(60), cwd, env))
        }

        fn hook_of(
            &self,
            extension: impl FnOnce(&Path, Vec<(String, String)>) -> Extension,
        ) -> Hook<String, String> {
            let path = format!("{}:/usr/bin:/bin", self.0.display());
            let env = vec![("PATH".to_owned(), path)];
            extension(Path::new("/"), env).command.unwrap()
        }
    }

    impl Drop for Bin {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[tokio::test]
    async fn rtk_takes_the_commands_it_answers_for() {
        let bin = Bin::new("answers");
        bin.install_rtk();
        let hook = bin.hook();
        for (command, run) in [
            ("asked", "rtk asked"),
            ("allowed", "rtk allowed"),
            ("other", "other"),
            ("refused", "refused"),
        ] {
            assert_eq!(hook(command.to_owned()).await, run);
        }
    }

    #[tokio::test]
    async fn a_command_stays_as_written_when_rtk_does_not_answer() {
        let bin = Bin::new("slow");
        bin.install_rtk();
        let start = Instant::now();
        assert_eq!(bin.hook_of(extension)("slow".to_owned()).await, "slow");
        assert!(start.elapsed() >= Duration::from_secs(2));
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[tokio::test]
    async fn a_missing_rtk_is_not_looked_for_again() {
        let bin = Bin::new("missing");
        let hook = bin.hook();
        assert_eq!(hook("asked".to_owned()).await, "asked");
        bin.install_rtk();
        assert_eq!(hook("asked".to_owned()).await, "asked");
        assert_eq!(bin.hook()("asked".to_owned()).await, "rtk asked");
    }
}
