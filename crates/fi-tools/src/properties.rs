use std::{fs, num::NonZeroUsize};

use proptest::prelude::*;

use crate::{Contents, Edit, edit, read};

proptest! {
    #[test]
    fn following_the_offsets_gives_back_the_file(
        runs in prop::collection::vec(("[^\n]{0,60}\r?", 1_usize..300), 1..6),
        ended in any::<bool>(),
        limit in prop::option::of(1_usize..400),
    ) {
        let mut lines: Vec<&str> = Vec::new();
        for &(ref line, times) in &runs {
            lines.extend(std::iter::repeat_n(line.as_str(), times));
        }
        let mut text = lines.join("\n");
        if ended {
            text.push('\n');
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        fs::write(&path, &text).unwrap();
        let mut read_back = String::new();
        let mut offset: usize = 1;
        loop {
            let limit = limit.and_then(NonZeroUsize::new);
            let contents = read(&path, NonZeroUsize::new(offset), limit).unwrap();
            let Contents::Text { status, text } = contents else {
                return Err(TestCaseError::fail("not text"));
            };
            read_back.push_str(&text);
            let Some((_, next)) = status.split_once("continue at offset ") else {
                break;
            };
            offset = next.parse().unwrap();
        }
        prop_assert_eq!(read_back, text);
    }

    #[test]
    fn edits_give_what_replacing_from_the_end_gives(
        pieces in prop::collection::vec(("[a \n]{0,5}", "[a \n]{0,5}", "[b \n]{0,5}", any::<bool>()), 1..8),
        first in any::<prop::sample::Index>(),
    ) {
        // Each piece is between marks that hold its number, so it is in the text once.
        let mut text = String::new();
        let mut chosen: Vec<(usize, Edit)> = Vec::new();
        for (number, (before, body, new, taken)) in pieces.into_iter().enumerate() {
            text.push_str(&before);
            let old = format!("<{number}:{body}>");
            if taken {
                chosen.push((text.len(), Edit { old: old.clone(), new }));
            }
            text.push_str(&old);
        }
        prop_assume!(!chosen.is_empty());
        let mut expected = text.clone();
        for &(start, ref edit) in chosen.iter().rev() {
            expected.replace_range(start..start + edit.old.len(), &edit.new);
        }
        let mut edits: Vec<Edit> = chosen.into_iter().map(|(_, edit)| edit).collect();
        // The order of the edits does not matter.
        let turned = first.index(edits.len());
        edits.rotate_left(turned);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        fs::write(&path, &text).unwrap();
        edit(&path, &edits).unwrap();
        prop_assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }
}
