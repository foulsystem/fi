// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `fi login` and `fi logout`. What they print is on stderr, as stdout is for answers.

use std::{io, thread};

use fi_anthropic::{Login, LoginError, Method};
use tokio::sync::oneshot;

/// What a sign-in may cost.
const BILLING: &str = "Anthropic may bill this use as extra usage, per token, not from your \
    plan's limits: https://claude.ai/settings/usage";

/// Signs in with a Claude subscription.
pub(crate) async fn sign_in(login: &Login, method: Method) -> Result<(), LoginError> {
    eprintln!("{BILLING}");
    let what_to_do = match method {
        Method::Browser => {
            "Open this URL to sign in. If the browser is on another machine, paste the URL it ends on:"
        }
        Method::Code => "Open this URL to sign in, then paste the code it shows:",
    };
    eprintln!("{what_to_do}");
    login.sign_in(method, paste).await?;
    eprintln!("logged in");
    Ok(())
}

/// Forgets the sign-in.
pub(crate) fn sign_out(login: &Login) -> Result<(), LoginError> {
    let was_logged_in = login.forget()?;
    let done = if was_logged_in {
        "logged out"
    } else {
        "not logged in"
    };
    eprintln!("{done}");
    Ok(())
}

/// Shows the URL of the sign-in and reads the line that the user pastes.
pub(crate) async fn paste(url: String) -> Option<String> {
    eprintln!("{url}");
    let (send, line) = oneshot::channel();
    // A thread of its own: the runtime would wait at its end for a task blocked on stdin.
    thread::spawn(move || {
        let mut read = String::new();
        if io::stdin().read_line(&mut read).is_ok() {
            // Nobody waits any more when the browser was first.
            drop(send.send(read));
        }
    });
    // A closed stdin reads as an empty line.
    line.await
        .ok()
        .map(|read| read.trim().to_owned())
        .filter(|read| !read.is_empty())
}
