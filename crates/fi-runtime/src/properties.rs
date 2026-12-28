use std::{env, fs, process};

use proptest::prelude::*;

use crate::{output::limited, rtk::apply};

/// Any bytes, and any text, of up to 40 KiB.
fn saved() -> impl Strategy<Value = Vec<u8>> {
    let character = prop_oneof![any::<char>(), Just('a'), Just('\n')];
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..=40 * 1024),
        prop::collection::vec(character, 0..=10 * 1024)
            .prop_map(|text| text.into_iter().collect::<String>().into_bytes()),
    ]
}

/// Code around the commands that rtk takes. It does not end with `^`, which would belong to the
/// command after it.
const OUTSIDE: &str = "((.|\n){0,6}[^^])?";
/// A command that rtk takes. It is never empty.
const COMMAND: &str = "(.|\n){0,6}[^^]";

proptest! {
    #[test]
    fn rtk_changes_only_the_commands_it_takes(
        pieces in prop::collection::vec((OUTSIDE, any::<bool>(), COMMAND), 0..6),
        tail in OUTSIDE,
    ) {
        let (mut source, mut expected) = (String::new(), String::new());
        let mut accepted = Vec::new();
        for (outside, caret, command) in pieces {
            source.push_str(&outside);
            if caret {
                source.push('^');
            }
            let start = source.len();
            source.push_str(&command);
            accepted.push(start..source.len());
            expected = expected + &outside + "rtk " + &command;
        }
        accepted.reverse();
        prop_assert_eq!(apply(&(source + &tail), &accepted), expected + &tail);
    }

    #[test]
    fn the_output_limit_keeps_both_ends(bytes in saved()) {
        let path = env::temp_dir().join(format!("fi-properties-{}", process::id()));
        fs::write(&path, &bytes).unwrap();
        let sent = limited(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let whole = String::from_utf8_lossy(&bytes);
        if bytes.is_empty() {
            prop_assert_eq!(sent, "(no output)");
        } else if bytes.len() <= 16 * 1024 {
            prop_assert_eq!(sent, whole);
        } else {
            let line = format!(" bytes left out, all of it is in {} …]\n", path.display());
            let (before, tail) = sent.split_once(&line).unwrap();
            let (head, left_out) = before.rsplit_once("[… ").unwrap();
            let left_out: usize = left_out.parse().unwrap();
            // At most one character goes at each cut.
            let least = bytes.len() - 16 * 1024;
            prop_assert!((least..=least + 6).contains(&left_out), "{left_out}");
            prop_assert!(whole.ends_with(tail));
            // The line that names the file starts a line.
            let start = head.strip_suffix('\n').unwrap();
            prop_assert!(whole.starts_with(start));
            if str::from_utf8(&bytes).is_ok() {
                let kept = whole.get(..bytes.len() - left_out - tail.len()).unwrap();
                let ended = if kept.ends_with('\n') { "" } else { "\n" };
                prop_assert_eq!(head, format!("{kept}{ended}"));
                prop_assert!(sent.len() < 17 * 1024);
            }
        }
    }
}
