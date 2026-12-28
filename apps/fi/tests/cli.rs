//! The binary itself: where it keeps its files, its exit code, and how it reports an error.

use std::{
    env, fs,
    io::{self, Read as _, Write as _},
    net::{Shutdown, TcpListener},
    process::{self, Command},
    thread,
};

#[test]
fn a_prompt_uses_the_xdg_directories_and_an_error_says_its_cause() {
    let scratch = env::temp_dir().join(format!("fi-cli-{}", process::id()));
    drop(fs::remove_dir_all(&scratch));
    let settings = scratch.join("config/fi/config.toml");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    // The API of this test is busy, then refuses the request, so it is sent twice.
    let api = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", api.local_addr().unwrap());
    thread::spawn(move || {
        for status in ["503 Service Unavailable", "400 Bad Request"] {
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
    // Returns the exit code and stderr.
    let ask = || {
        let output = Command::new(env!("CARGO_BIN_EXE_fi"))
            .arg("hi")
            .current_dir(&scratch)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", scratch.join("home"))
            .env("XDG_CONFIG_HOME", scratch.join("config"))
            .env("XDG_DATA_HOME", scratch.join("data"))
            .env("XDG_STATE_HOME", scratch.join("state"))
            .env("ANTHROPIC_API_KEY", "fake")
            .env("ANTHROPIC_BASE_URL", &url)
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };

    fs::write(&settings, "modle = \"m\"").unwrap();
    let (code, said) = ask();
    assert_eq!(code, Some(1_i32), "{said}");
    let expected = format!("error: cannot parse {}\ncaused by: ", settings.display());
    assert!(
        said.starts_with(&expected) && said.contains("modle"),
        "{said}"
    );
    assert!(!scratch.join("data").exists());

    fs::write(&settings, "[store]\nformat = \"jsonl\"").unwrap();
    let (code, said) = ask();
    assert_eq!(code, Some(1_i32), "{said}");
    assert!(said.starts_with("session 1, API key\n"), "{said}");
    assert!(said.contains("; trying again in "), "{said}");
    assert!(said.contains("400"), "{said}");
    assert!(scratch.join("data/fi/sessions/1/session.jsonl").is_file());
    assert_eq!(
        fs::read_dir(scratch.join("state/fi/log")).unwrap().count(),
        1
    );

    fs::remove_dir_all(&scratch).unwrap();
}
