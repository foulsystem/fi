// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    env, fs,
    fs::File,
    path::{Path, PathBuf},
    process::{self, Command},
    time::{Duration, Instant},
};

use nu_command::External;
use nu_protocol::engine::Command as _;
use tokio::time;

use crate::{Ended, Nu};

struct Shell {
    nu: Nu,
    dir: PathBuf,
}

impl Shell {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("fi-nu-{}-{name}", process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let set = ["PATH", "HOME"].map(|name| (name.to_owned(), env::var(name).unwrap()));
        let nu = Nu::new(&dir, set, "").unwrap();
        Self { nu, dir }
    }

    async fn stopped_after(&mut self, source: &str, limit: Duration) -> (Ended, String) {
        let path = self.dir.join("log");
        drop(fs::remove_file(&path));
        let log = File::options()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        let ended = self.nu.run(source, log, time::sleep(limit)).await.unwrap();
        let written = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
        fs::remove_file(&path).unwrap();
        (ended, written)
    }

    async fn run(&mut self, source: &str) -> (Ended, String) {
        self.stopped_after(source, Duration::from_secs(60)).await
    }

    /// What a command that must succeed writes.
    async fn out(&mut self, source: &str) -> String {
        let (ended, written) = self.run(source).await;
        assert_eq!(ended, Ended::Done, "{source}: {written}");
        written
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.dir));
    }
}

fn running(what: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", what])
        .output()
        .unwrap()
        .status
        .success()
}

#[tokio::test]
async fn the_output_of_every_statement_is_in_order() {
    let mut shell = Shell::new("order");
    for (source, written) in [
        (
            "^sh -c 'echo a; echo b >&2'; ^sh -c 'echo c; echo d >&2'",
            "a\nb\nc\nd\n",
        ),
        (
            "print one; print [[a b]; [1 2]]; 3",
            "one\n[[a,b];[1,2]]\n3\n",
        ),
        ("print -n a; print b", "ab\n"),
        ("'x' | print", "x\n"),
        ("try { ^false } catch { print caught }", "caught\n"),
        ("[1 2] | each {|n| print $n; $n * 2 }", "1\n2\n[2,4]\n"),
        ("let v = (^sh -c 'echo in; echo e >&2'); $v", "e\nin\n"),
        ("^sh -c 'exit 4' | complete | get exit_code", "4\n"),
        ("# nothing", ""),
        ("0x[ff 00] | length", "2\n"),
        ("def f [] { print deep }; do { f }", "deep\n"),
    ] {
        assert_eq!(shell.out(source).await, written, "{source}");
    }
}

#[tokio::test]
async fn a_search_of_rg_without_a_match_is_no_failure() {
    let mut shell = Shell::new("rg");
    // A shell with the name of `rg` ends as the test needs. For `rtk rg`, it runs the script `rg`.
    fs::create_dir(shell.dir.join("bin")).unwrap();
    fs::write(shell.dir.join("rg"), "exit $1\n").unwrap();
    shell
        .out("^ln -s /bin/sh bin/rg; ^ln -s /bin/sh bin/rtk")
        .await;
    for (source, written) in [
        ("^bin/rg -c 'exit 1'; print after", "after\n"),
        ("^bin/rtk rg 1; print after", "after\n"),
        ("^bin/rg -c 'echo a; exit 1' | lines", "[a]\n"),
        (
            "let found = (^bin/rg -c 'exit 1'); $found | is-empty",
            "true\n",
        ),
        ("^bin/rg -c 'exit 1' o> found; open --raw found", ""),
        ("^bin/rg -c 'exit 1' | complete | get exit_code", "1\n"),
        ("^bin/rg -c 'exit 2' | complete | get exit_code", "2\n"),
    ] {
        assert_eq!(shell.out(source).await, written, "{source}");
    }
    for source in [
        "^bin/rg -c 'exit 2'; print after",
        "^bin/rg -c 'exit 2' | lines; print after",
        "^bin/rtk rg 2; print after",
        "^bin/rtk -c 'exit 1'; print after",
    ] {
        let (ended, written) = shell.run(source).await;
        assert_eq!(ended, Ended::Failed, "{source}: {written}");
        assert!(!written.contains("\nafter"), "{source}: {written}");
    }
}

#[tokio::test]
async fn run_external_is_described_as_that_of_nushell() {
    let mut shell = Shell::new("described");
    let source = "scope commands | where name == run-external | get 0.description";
    let described = shell.out(source).await;
    assert_eq!(described.trim_end(), External.description());
}

#[tokio::test]
async fn print_has_a_help_page() {
    let help = Shell::new("help").out("help print").await;
    assert!(help.contains("Write values to the output."), "{help}");
}

#[tokio::test]
async fn an_error_is_shown_with_its_place() {
    let mut shell = Shell::new("error");
    for (source, shown) in [
        (
            "^sh -c 'echo out; echo err >&2; exit 3'",
            &["out\nerr\n", "3"][..],
        ),
        ("^sh -c 'exit 3'; print after", &["3"]),
        ("echo a && echo b", &["&&", "';'"]),
        ("{a: 1} | get b", &["Cannot find column"]),
        ("def r [] { r }; r", &["Recursion limit"]),
        ("exit 3", &["`exit` not found"]),
        ("exec true", &["`exec` not found"]),
        ("do { exec true }", &["`exec` not found"]),
        ("[a b] | input list", &["terminal"]),
        ("input listen", &["terminal"]),
        ("term query (ansi cursor_position)", &["Error"]),
        ("rm nope1 nope2", &["nope1"]),
        ("input", &["terminal"]),
    ] {
        let (ended, written) = shell.run(source).await;
        assert_eq!(ended, Ended::Failed, "{source}: {written}");
        assert!(!written.contains("\nafter"));
        assert!(!written.contains('\u{1b}'), "{written:?}");
        for part in shown {
            assert!(written.contains(part), "{source}: {written}");
        }
    }
}

#[tokio::test]
async fn a_command_leaves_its_state_to_the_next() {
    let mut shell = Shell::new("state");
    fs::create_dir(shell.dir.join("sub")).unwrap();
    shell
        .out("let a = 1; def twice [n] { $n * 2 }; $env.B = 'b'; cd sub")
        .await;
    assert_eq!(
        shell.out("[(twice $a) $env.B (pwd | path basename)]").await,
        "[2,b,sub]\n"
    );
    assert_eq!(
        shell.out("^sh -c 'basename $PWD; echo $B'").await,
        "sub\nb\n"
    );
    // A failed command keeps what it did before it failed.
    let (ended, _) = shell.run("$env.B = 'c'; cd ..; ^false").await;
    assert_eq!(ended, Ended::Failed);
    let directory = shell.dir.file_name().unwrap().to_str().unwrap().to_owned();
    assert_eq!(
        shell
            .out("[$env.B (pwd | path basename)] | str join \" \"")
            .await,
        format!("c {directory}")
    );
}

#[tokio::test]
async fn two_shells_have_their_own_directory() {
    let before = env::current_dir().unwrap();
    let (mut a, mut b) = (Shell::new("a"), Shell::new("b"));
    let (first, second) = tokio::join!(
        a.out("cd ..; cd -; sleep 200ms; [(pwd) (^pwd)] | uniq | first"),
        b.out("sleep 100ms; [(pwd) (^pwd)] | uniq | first")
    );
    assert_eq!(Path::new(first.trim()), a.dir);
    assert_eq!(Path::new(second.trim()), b.dir);
    assert_eq!(env::current_dir().unwrap(), before);
}

#[tokio::test]
async fn a_stopped_command_leaves_no_process() {
    let mut shell = Shell::new("stop");
    for (source, name) in [
        ("try { ^sleep 71.17 }", "sleep 71.17"),
        ("try { ^sleep 71.31 }; ^sleep 71.32", "sleep 71.31"),
        ("try { ^sleep 71.33 }; ^sleep 71.34", "sleep 71.34"),
        ("^sleep 71.35; print x", "sleep 71.35"),
        ("try { ^sleep 71.36 }; print x", "sleep 71.36"),
        ("do { ^sleep 71.37 }; print x", "sleep 71.37"),
        ("try { ^sleep 71.18 }; 1", "sleep 71.18"),
        ("try { ^sleep 71.19 | ignore }; ^sleep 71.19", "sleep 71.19"),
        ("^sleep 71.11", "sleep 71.11"),
        ("^sh -c 'echo a; sleep 71.12 & sleep 71.12'", "sleep 71.12"),
        ("^sh -c 'sleep 71.13; echo b' | lines", "sleep 71.13"),
        (
            "let r = (^sh -c 'sleep 71.14; echo b' | complete); $r",
            "sleep 71.14",
        ),
        ("[1 2] | par-each {|n| ^sleep 71.15 }", "sleep 71.15"),
        ("try { ^sleep 71.16 }; ^sleep 71.16", "sleep 71.16"),
        ("loop { }", "none 71"),
        ("1.. | each {|n| $n } | length", "none 71"),
        ("sleep 71sec", "none 71"),
    ] {
        let start = Instant::now();
        let (ended, written) = shell
            .stopped_after(source, Duration::from_millis(400))
            .await;
        assert_eq!(ended, Ended::Stopped, "{source}: {written}");
        assert!(start.elapsed() < Duration::from_millis(1500), "{source}");
        time::sleep(Duration::from_millis(50)).await;
        assert!(!running(name), "{source}");
    }
    assert_eq!(shell.out("1 + 1").await, "2\n");
}

#[tokio::test]
async fn a_stuck_command_is_abandoned() {
    let mut shell = Shell::new("stuck");
    shell.out("let kept = 5; ^mkfifo pipe").await;
    let start = Instant::now();
    // Opening a pipe that nobody writes to blocks in the system.
    let (ended, _) = shell
        .stopped_after("open --raw pipe | print", Duration::from_millis(200))
        .await;
    assert_eq!(ended, Ended::Stopped);
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(shell.out("$kept").await, "5\n");
}

#[tokio::test]
async fn jobs_live_until_the_shell_goes() {
    let mut shell = Shell::new("jobs");
    shell
        .out("job spawn { ^sh -c 'sleep 71.21; true' } | ignore")
        .await;
    time::sleep(Duration::from_millis(300)).await;
    assert!(running("sleep 71.21"));
    drop(shell);
    time::sleep(Duration::from_millis(200)).await;
    assert!(!running("sleep 71.21"));
}

#[tokio::test]
async fn values_that_nuon_refuses_are_replaced() {
    let mut shell = Shell::new("values");
    for (source, written) in [
        ("[0sec 1250ms]", "[\"0ns\",\"1.3sec\"]\n"),
        (
            "{a: 1.5sec, b: 90sec, c: -2ms, d: 3ns, e: 1hr}",
            "{a:\"1.5sec\",b:\"1.5min\",c:\"-2ms\",d:\"3ns\",e:\"1hr\"}\n",
        ),
        ("[{|x| $x + 1 }]", "[\"{|x| $x + 1 }\"]\n"),
        (
            "{size: 1500b, path: 'a\\b \"c\"'}",
            "{size:1500b,path:r#'a\\b \"c\"'#}\n",
        ),
        (
            "[[a]; [1]] | into sqlite t.db; open t.db",
            "{main:[[a];[1]]}\n",
        ),
        (
            "[[a]; [1]] | into sqlite t2.db; {db: (open t2.db)}",
            "{db:{main:[[a];[1]]}}\n",
        ),
        ("[(2026-01-02T03:04:05Z)]", "[2026-01-02T03:04:05+00:00]\n"),
        ("1..3", "1..3\n"),
        ("{|x| $x }", "\"{|x| $x }\"\n"),
    ] {
        assert_eq!(shell.out(source).await, written, "{source}");
    }
}

#[tokio::test]
async fn externals_are_found_where_nothing_reads_them() {
    let shell = Shell::new("externals");
    for (source, found) in [
        ("^git log -20", &["git log -20"][..]),
        ("cd /tmp; git status", &["git status"]),
        (
            "git status; ls; cargo build",
            &["git status", "cargo build"],
        ),
        ("print \"é\"; git diff", &["git diff"]),
        ("git commit -m \"a; b\"", &["git commit -m \"a; b\""]),
        ("ls", &[]),
        ("find foo", &[]),
        ("git log | lines", &[]),
        ("git diff o> d.txt", &[]),
        ("let r = (git status | complete); $r", &[]),
        ("if true { git status }", &[]),
        ("git status &&", &[]),
        ("\t\u{c}\u{c};git status", &["git status"]),
        ("def git [] { 1 }; git", &[]),
    ] {
        let parts: Vec<&str> = shell
            .nu
            .externals(source)
            .into_iter()
            .map(|range| source.get(range).unwrap())
            .collect();
        assert_eq!(parts, found, "{source}");
    }
}

#[tokio::test]
async fn never_waits_for_input() {
    let mut shell = Shell::new("input");
    let start = Instant::now();
    let (_, written) = shell
        .run("^cat; ^sh -c 'if (: < /dev/tty) 2>/dev/null; then echo tty; else echo none; fi'")
        .await;
    assert_eq!(written, "none\n");
    assert!(start.elapsed() < Duration::from_secs(5));
}

/// Every line of the guide, tried.
#[tokio::test]
async fn the_guide_is_right() {
    let mut shell = Shell::new("guide");
    fs::write(shell.dir.join("f.json"), r#"{"name":"n"}"#).unwrap();
    for (source, written) in [
        ("try { ^false }; print next", "next\n"),
        ("^sh -c 'echo o; exit 2' | complete | get exit_code", "2\n"),
        ("^true; ^echo b", "b\n"),
        ("try { ^false } catch { ^echo b }", "b\n"),
        ("^sh -c 'echo o; echo e >&2' o+e>| lines", "[o,e]\n"),
        ("^echo hi o> out; open --raw out", "hi\n"),
        ("^sh -c 'echo o; echo e >&2' e> /dev/null", "o\n"),
        ("^echo a o>> ap; ^echo b o>> ap; open --raw ap", "a\nb\n"),
        (
            "^sh -c 'echo o; echo e >&2' o+e> both; open --raw both | lines | length",
            "2\n",
        ),
        ("^sh -c 'echo e >&2' e>| str trim", "e\n"),
        ("with-env {A: b} { ^sh -c 'echo $A' }", "b\n"),
        ("mut a = 1; $a = 2; $a", "2\n"),
        ("if 2 > 1 { 'y' } else { 'n' }", "y\n"),
        ("for f in [a b] { print $f }", "a\nb\n"),
        ("let x = ('a b' | split row ' '); $x | length", "2\n"),
        ("(^echo sub | str trim)", "sub\n"),
        ("mkdir d2; 'd2' | path exists", "true\n"),
        ("1..3 | length", "3\n"),
        ("'text' > file; 'file' | path exists", "false\n"),
        ("$'x (^echo sub | str trim)'", "x sub\n"),
        ("$env.NOPE?", ""),
        ("$env.A = 'b'; ^sh -c 'echo $A'", "b\n"),
        ("mkdir d/e; 'd/e' | path exists", "true\n"),
        (
            r#"r#'it's "raw"'# | save -f raw; open --raw raw"#,
            "it's \"raw\"",
        ),
        (r#"let n = 3; $"n = ($n) \(x)""#, "n = 3 (x)\n"),
        ("open f.json", "{name:n}\n"),
        ("open --raw f.json", r#"{"name":"n"}"#),
        ("^echo '{\"a\": 1}' | from json", "{a:1}\n"),
        ("open f.json | get nope?", ""),
        ("glob zz*", "[]\n"),
        (
            "'q1' | save -f s; idx init . --wait --no-watch | ignore; idx search --regex 'q\\d+|zz' --limit 1000 | get line",
            "[\"q1\"]\n",
        ),
        // The new line, although it is longer, and the new file.
        (
            "'q234' | save -f s; 'q5' | save -f t; idx init . --wait --no-watch | ignore; idx search --regex 'q\\d+|zz' --limit 1000 | get line | sort",
            "[\"q234\",\"q5\"]\n",
        ),
        ("[{name: a}] | each {|f| $f.name }", "[a]\n"),
        ("'ABC' =~ '(?i)b'", "true\n"),
    ] {
        assert_eq!(shell.out(source).await, written, "{source}");
    }
    for source in [
        "^false; print next",
        "$env.NOPE",
        r#""\.""#,
        "open f.json | get nope",
        "ls zz*",
        "^true && ^echo b",
        "$(^echo a)",
        "^echo a 2>&1",
    ] {
        let (ended, written) = shell.run(source).await;
        assert_eq!(ended, Ended::Failed, "{source}: {written}");
        assert!(!written.contains("\nnext"), "{written}");
    }
}

#[tokio::test]
async fn only_the_given_variables_are_seen() {
    let mut shell = Shell::new("env");
    // Cargo sets it for the tests.
    assert!(env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert_eq!(shell.out("$env.CARGO_MANIFEST_DIR?").await, "");
    assert_eq!(
        shell
            .out("^env | lines | where $it =~ CARGO_MANIFEST_DIR | length")
            .await,
        "0\n"
    );
    assert_eq!(
        shell.out("^sh -c 'echo $PAGER $GIT_EDITOR'").await,
        "cat false\n"
    );
}

/// The loop needs both.
#[tokio::test]
async fn a_shell_and_its_runs_are_send() {
    fn send<T: Send>(value: T) -> T {
        value
    }
    let mut shell = send(Shell::new("send"));
    let log = File::create(shell.dir.join("log")).unwrap();
    drop(send(shell.nu.run("1", log, time::sleep(Duration::ZERO))));
}

mod properties {
    use proptest::prelude::*;

    use super::*;

    /// Pieces of Nushell, in any order: closer to what a model writes than random characters.
    const PIECES: [&str; 63] = [
        "^git log",
        "git",
        "ls",
        "^",
        "|",
        ";",
        "\n",
        " ",
        "(",
        ")",
        "{",
        "}",
        "[",
        "]",
        "{|x| ",
        "$x",
        "$in",
        "\"",
        "'",
        "`",
        "$\"",
        "$'",
        "r#'",
        "'#",
        "#",
        "\\",
        "é",
        "🦀",
        "let a = ",
        "mut b = ",
        "def f [] ",
        "if true ",
        "match 1 ",
        "try ",
        "o> f",
        "e>| ",
        "..",
        "...",
        "1..2",
        "0x[",
        "| complete",
        "$env.A = ",
        "A=b ",
        "alias g = git",
        "use ",
        "source ",
        "export ",
        "module m ",
        "extern ",
        "@",
        "&&",
        "%",
        "?",
        ":",
        ",",
        "-",
        "--",
        "-x",
        "=",
        "do ",
        "for i in ",
        "while ",
        "const c = ",
    ];

    fn source() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            1 => "\\PC{0,6}",
            4 => prop::sample::select(PIECES.to_vec()).prop_map(str::to_owned),
        ];
        prop::collection::vec(piece, 0..14).prop_map(|pieces| pieces.concat())
    }

    proptest! {
        #[test]
        fn externals_are_separate_pieces_of_the_source(source in source()) {
            let shell = Shell::new("properties");
            let mut end = 0;
            for range in shell.nu.externals(&source) {
                prop_assert!(range.start >= end, "{range:?}");
                let text = source.get(range.clone());
                prop_assert!(text.is_some_and(|text| !text.is_empty()), "{range:?}");
                end = range.end;
            }
        }
    }
}

#[tokio::test]
async fn the_startup_script_defines_commands_and_its_errors_are_those_of_new() {
    let mut shell = Shell::new("startup");
    let startup = "def twice [n: int] { $n * 2 }\n$env.STARTED = 'yes'";
    shell.nu = Nu::new(&shell.dir, [], startup).unwrap();
    for _ in 0..2_u8 {
        let (ended, output) = shell
            .stopped_after("$'(twice 21) ($env.STARTED)'", Duration::from_secs(60))
            .await;
        assert_eq!((ended, output.as_str()), (Ended::Done, "42 yes\n"));
    }
    for wrong in ["def", "error make {msg: 'no'}"] {
        assert!(Nu::new(&shell.dir, [], wrong).is_err(), "{wrong}");
    }
}
