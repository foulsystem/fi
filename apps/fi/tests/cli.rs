// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The binary itself: where it keeps its files, its exit code, how it reports an error, and what
//! it takes from a project.
#![expect(
    clippy::unwrap_used,
    reason = "the helpers of a test fail by a panic, as its body does"
)]

use std::{
    env,
    fs::{self, File},
    io::{self, Read as _, Write as _},
    iter,
    net::{Shutdown, TcpListener},
    path::Path,
    process::{self, Command, Stdio},
    thread,
};

use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use tempfile::TempDir;

/// An API that answers each request with the next of `statuses`, and no body. Returns its URL.
fn api(statuses: impl IntoIterator<Item = &'static str> + Send + 'static) -> String {
    let api = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", api.local_addr().unwrap());
    thread::spawn(move || {
        for status in statuses {
            let (mut stream, _) = api.accept().unwrap();
            stream.read_exact(&mut [0]).unwrap();
            write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            )
            .unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            // Closing with the request unread would reset the connection.
            io::copy(&mut stream, &mut io::sink()).unwrap();
        }
    });
    url
}

/// An API that answers one request with `json`. Returns its URL.
fn answering(json: &'static str) -> String {
    let api = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", api.local_addr().unwrap());
    thread::spawn(move || {
        let (mut stream, _) = api.accept().unwrap();
        stream.read_exact(&mut [0]).unwrap();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{json}",
            json.len(),
        )
        .unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        // Closing with the request unread would reset the connection.
        io::copy(&mut stream, &mut io::sink()).unwrap();
    });
    url
}

/// What `fi entries` prints of session `session`, with the directories under `scratch`.
fn entries(scratch: &Path, session: u8) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fi"))
        .args(["entries", &session.to_string()])
        .env_clear()
        // Where `just cov` wants the coverage of the program.
        .envs(env::var_os("LLVM_PROFILE_FILE").map(|file| ("LLVM_PROFILE_FILE", file)))
        .env("HOME", scratch.join("home"))
        .env("XDG_DATA_HOME", scratch.join("data"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Runs fi in `cwd`, without a terminal and with its directories under `scratch`. Returns the
/// exit code and stderr.
fn fi(scratch: &Path, cwd: &Path, url: &str, argument: &str) -> (Option<i32>, String) {
    fi_with(Stdio::null(), scratch, cwd, url, argument)
}

/// The same with this input.
fn fi_with(
    input: Stdio,
    scratch: &Path,
    cwd: &Path,
    url: &str,
    argument: &str,
) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_fi"))
        .arg(argument)
        .current_dir(cwd)
        .env_clear()
        // Where `just cov` wants the coverage of the program.
        .envs(env::var_os("LLVM_PROFILE_FILE").map(|file| ("LLVM_PROFILE_FILE", file)))
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", scratch.join("home"))
        .env("XDG_CONFIG_HOME", scratch.join("config"))
        .env("XDG_DATA_HOME", scratch.join("data"))
        .env("XDG_STATE_HOME", scratch.join("state"))
        .env("ANTHROPIC_API_KEY", "fake")
        .env("ANTHROPIC_BASE_URL", url)
        .stdin(input)
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn a_prompt_uses_the_xdg_directories_and_an_error_says_its_cause() {
    let scratch = env::temp_dir().join(format!("fi-cli-{}", process::id()));
    drop(fs::remove_dir_all(&scratch));
    let settings = scratch.join("config/fi/config.toml");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    // The API of this test is busy, then refuses the request, so it is sent twice.
    let url = api(["503 Service Unavailable", "400 Bad Request"]);
    let ask = || fi(&scratch, &scratch, &url, "hi");

    fs::write(&settings, "modle = \"m\"").unwrap();
    let (code, said) = ask();
    assert_eq!(code, Some(1_i32), "{said}");
    let expected = format!("error: cannot parse {}\ncaused by: ", settings.display());
    assert!(
        said.starts_with(&expected) && said.contains("modle"),
        "{said}"
    );
    assert!(!scratch.join("data").exists());

    fs::remove_file(&settings).unwrap();
    let (code, said) = ask();
    assert_eq!(code, Some(1_i32), "{said}");
    assert!(said.starts_with("session 1, API key\n"), "{said}");
    assert!(said.contains("; trying again in "), "{said}");
    assert!(said.contains("400"), "{said}");
    assert!(entries(&scratch, 1).contains(r#""user":[{"text":"hi"}]"#));
    assert_eq!(
        fs::read_dir(scratch.join("state/fi/log")).unwrap().count(),
        1
    );

    fs::remove_dir_all(&scratch).unwrap();
}

#[test]
fn without_a_terminal_a_new_project_is_named_and_not_used() {
    let directory = TempDir::new().unwrap();
    let scratch = fs::canonicalize(directory.path()).unwrap();
    let repo = scratch.join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(repo.join("AGENTS.md"), "from the project").unwrap();
    let settings = scratch.join("config/fi");
    fs::create_dir_all(&settings).unwrap();
    let trust = settings.join("trust.json");
    let url = api(iter::repeat("400 Bad Request"));
    // What a new session says, and what it stored.
    let ask = |session: u8| {
        let (_, said) = fi(&scratch, &repo, &url, "hi");
        (said, entries(&scratch, session))
    };

    let (said, stored) = ask(1);
    let root = repo.display();
    let line = format!(
        "not used, because {root} is not trusted: AGENTS.md; to use them, add \"{root}\": true \
         to {}\n",
        trust.display()
    );
    assert!(said.starts_with(&line), "{said}");
    assert!(!said.contains("Trust it?"), "{said}");
    assert!(!stored.contains("from the project"), "{stored}");
    assert!(!trust.exists());

    // Nobody would see the question: the input is a terminal, stderr is not.
    let terminal = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&terminal).unwrap();
    unlockpt(&terminal).unwrap();
    let name = ptsname(&terminal, Vec::new()).unwrap();
    let input = File::options()
        .read(true)
        .write(true)
        .open(name.to_str().unwrap())
        .unwrap();
    // An answer, so that a question would not wait.
    File::from(terminal.try_clone().unwrap())
        .write_all(b"\n")
        .unwrap();
    let (_, said) = fi_with(input.into(), &scratch, &repo, &url, "hi");
    assert!(said.starts_with(&line), "{said}");

    for (session, trusted) in [(3, false), (4, true)] {
        fs::write(&trust, format!("{{\"{root}\": {trusted}}}")).unwrap();
        let (said, stored) = ask(session);
        assert!(!said.contains("not used"), "{said}");
        assert_eq!(stored.contains("from the project"), trusted, "{stored}");
    }

    fs::write(&trust, "[]").unwrap();
    // A stored session has its prompt: the file is not read.
    let (_, said) = fi(&scratch, &repo, &url, "-c");
    assert!(said.starts_with("session 4, API key\n"), "{said}");
    assert!(!said.contains("trust.json"), "{said}");
    let (code, said) = fi(&scratch, &repo, &url, "hi");
    assert_eq!(code, Some(1_i32), "{said}");
    let expected = format!("error: cannot parse {}\ncaused by: ", trust.display());
    assert!(said.starts_with(&expected), "{said}");
    assert!(!scratch.join("data/fi/sessions/5").exists());
}

#[test]
fn a_broken_skill_is_named_and_the_session_goes_on() {
    let directory = TempDir::new().unwrap();
    let scratch = fs::canonicalize(directory.path()).unwrap();
    let repo = scratch.join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let skill = |place: &str, head: &str| {
        let file = scratch.join(place).join("SKILL.md");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, format!("---\n{head}\n---\n")).unwrap();
        file
    };
    skill("config/fi/skills/mine", "description: from fi");
    skill("home/.agents/skills/shared", "description: from the home");
    skill(
        "repo/.agents/skills/theirs",
        "description: from the project",
    );
    let broken = skill("config/fi/skills/broken", "name: broken");
    let url = api(iter::repeat("400 Bad Request"));

    let (_, said) = fi(&scratch, &repo, &url, "hi");
    // The project has a skill only.
    let asked = format!("{} is not trusted: 1 skill; ", repo.display());
    assert!(said.contains(&asked), "{said}");
    let reason = format!(
        "\nskill not used: {}: it has no description\n",
        broken.display()
    );
    assert!(said.contains("\nsession 1, API key\n"), "{said}");
    assert!(said.contains(&reason), "{said}");
    assert!(said.contains("400"), "{said}");
    let stored = entries(&scratch, 1);
    assert!(stored.contains("- mine: from fi ("), "{stored}");
    assert!(stored.contains("- shared: from the home ("), "{stored}");
    assert!(!stored.contains("from the project"), "{stored}");
}

/// What `fi models` exits with and prints, against the API at `url`.
fn models(scratch: &Path, url: &str) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_fi"))
        .arg("models")
        .env_clear()
        // Where `just cov` wants the coverage of the program.
        .envs(env::var_os("LLVM_PROFILE_FILE").map(|file| ("LLVM_PROFILE_FILE", file)))
        .env("HOME", scratch.join("home"))
        .env("XDG_DATA_HOME", scratch.join("data"))
        .env("ANTHROPIC_API_KEY", "fake")
        .env("ANTHROPIC_BASE_URL", url)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        output.status.code(),
        text(output.stdout),
        text(output.stderr),
    )
}

#[test]
fn models_are_listed_and_without_a_network_the_stored_ones() {
    let directory = TempDir::new().unwrap();
    let scratch = directory.path();
    // Nothing listens on a port that was just given back.
    let down = {
        let api = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", api.local_addr().unwrap())
    };
    let (code, listed, said) = models(scratch, &down);
    assert_eq!((code, listed.as_str()), (Some(1_i32), ""), "{said}");
    assert!(said.starts_with("error: "), "{said}");

    let page = r#"{"data":[{"type":"model","id":"claude-opus-5-6","display_name":"Claude Opus 5.6","created_at":"2026-01-01T00:00:00Z","max_input_tokens":1000000},{"type":"model","id":"claude-new","display_name":"New","created_at":"2025-01-01T00:00:00Z","retires_at":"2027-03-04T00:00:00Z"}],"has_more":false,"first_id":null,"last_id":null}"#;
    let table = "\
name             id               context  input  output  retires
Claude Opus 5.6  claude-opus-5-6  1M       $4.00  $20.00
New              claude-new       ?        ?      ?       2027-03-04
";
    let (code, listed, said) = models(scratch, &answering(page));
    assert_eq!((code, listed.as_str()), (Some(0_i32), table), "{said}");
    assert_eq!(said, "");

    let (code, listed, said) = models(scratch, &down);
    assert_eq!((code, listed.as_str()), (Some(0_i32), table), "{said}");
    assert!(said.starts_with("warning: "), "{said}");
    assert!(
        said.ends_with("\nthis is the stored list, from 0 minutes ago\n"),
        "{said}"
    );
}
