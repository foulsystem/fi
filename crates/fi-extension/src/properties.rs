use proptest::prelude::*;

use crate::rtk::apply;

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
}
