// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What is known of files, what `read` leaves out of them, and the notes.

use std::{
    fs::{self, File},
    iter,
    num::NonZeroUsize,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::PathBuf,
};

use tempfile::TempDir;

use crate::{
    Contents, Edit, Looks, Shown, edit, notes, read, read::candidates, status::Status, unseen,
    write,
};

/// A directory, and a model that reads, writes and edits its files.
struct Model {
    directory: TempDir,
    shown: Shown,
    looks: Looks,
}

impl Model {
    fn new() -> Self {
        Self {
            directory: tempfile::tempdir().unwrap(),
            shown: Shown::default(),
            looks: Looks::default(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    /// A change from outside.
    fn put(&self, name: &str, content: impl AsRef<[u8]>) {
        fs::write(self.path(name), content).unwrap();
    }

    /// The status and the text of a `read`, which the state takes.
    fn read_part(&mut self, name: &str, offset: usize, limit: usize) -> (String, String) {
        let path = self.path(name);
        let (offset, limit) = (NonZeroUsize::new(offset), NonZeroUsize::new(limit));
        let contents = read(&path, offset, limit, Some(&self.shown)).unwrap();
        let Contents::Text { status, text } = contents else {
            panic!("not text");
        };
        self.shown.saw(&path, offset, limit, &status, &text);
        (status, text)
    }

    fn read(&mut self, name: &str) -> (String, String) {
        self.read_part(name, 0, 0)
    }

    fn status(&mut self, name: &str) -> String {
        self.read(name).0
    }

    fn write(&mut self, name: &str, content: &str) {
        let path = self.path(name);
        write(&path, content).unwrap();
        self.shown.wrote(&path, content);
    }

    fn edit(&mut self, name: &str, old: &str, new: &str) {
        let path = self.path(name);
        let edits = [Edit {
            old: old.to_owned(),
            new: new.to_owned(),
        }];
        edit(&path, &edits).unwrap();
        self.shown.edited(&path, &edits);
    }

    /// The notes, before the state takes them.
    fn told(&mut self) -> Vec<String> {
        let cwd = self.directory.path();
        notes(&self.shown, &mut self.looks, cwd, true)
    }

    /// The notes, which the state takes.
    fn notes(&mut self) -> Vec<String> {
        let told = self.told();
        let texts: Vec<&str> = told.iter().map(String::as_str).collect();
        self.shown.noted(self.directory.path(), &texts);
        told
    }

    fn unseen(&self, name: &str) -> Option<Vec<String>> {
        let path = self.path(name);
        unseen(&self.shown, self.directory.path(), &path, true)
    }
}

/// `count` lines that are all different, numbered from `from`.
fn numbered(from: usize, count: usize) -> String {
    let lines: Vec<String> = (from..from + count)
        .map(|number| format!("line number {number}\n"))
        .collect();
    lines.concat()
}

#[test]
fn a_read_leaves_out_what_was_read_and_the_same_again_gives_everything() {
    let mut model = Model::new();
    let text = numbered(1, 30);
    model.put("a", &text);
    assert_eq!(
        model.read("a"),
        ("lines 1-30 of 30".to_owned(), text.clone())
    );
    let left = (
        "lines 1-30 of 30; already shown: 1-30".to_owned(),
        "[lines 1-30 already shown]\n".to_owned(),
    );
    assert_eq!(model.read("a"), left);
    assert_eq!(model.read("a"), ("lines 1-30 of 30".to_owned(), text));
    assert_eq!(model.read("a"), left);
    // Another range is another read.
    assert_eq!(
        model.read_part("a", 11, 10),
        (
            "lines 11-20 of 30; already shown: 11-20, continue at offset 21".to_owned(),
            "[lines 11-20 already shown]\n".to_owned()
        )
    );
    assert_eq!(model.read_part("a", 11, 10).1, numbered(11, 10));
    assert_eq!(
        model.read_part("a", 11, 9).0,
        "lines 11-19 of 30; already shown: 11-19, continue at offset 20"
    );
}

#[test]
fn what_happens_to_the_file_ends_the_repeat() {
    let mut model = Model::new();
    model.put("a", numbered(1, 30));
    model.read("a");
    model.read("a");
    model.edit("a", "line number 1\n", "first\n");
    assert_eq!(model.status("a"), "lines 1-30 of 30; already shown: 1-30");
}

#[test]
fn only_five_lines_or_more_are_left_out() {
    let mut model = Model::new();
    model.put("a", numbered(1, 20));
    model.read_part("a", 1, 4);
    assert_eq!(model.status("a"), "lines 1-20 of 20");
    model.shown = Shown::default();
    model.read_part("a", 1, 5);
    let (status, text) = model.read("a");
    assert_eq!(status, "lines 1-20 of 20; already shown: 1-5");
    assert_eq!(
        text,
        format!("[lines 1-5 already shown]\n{}", numbered(6, 15))
    );
}

#[test]
fn lines_of_two_reads_are_left_out_apart() {
    let mut model = Model::new();
    model.put("a", numbered(1, 21));
    model.read_part("a", 1, 8);
    model.read_part("a", 9, 4);
    model.read_part("a", 13, 8);
    let (status, text) = model.read("a");
    assert_eq!(status, "lines 1-21 of 21; already shown: 1-8, 13-20");
    assert_eq!(
        text,
        format!(
            "[lines 1-8 already shown]\n{}[lines 13-20 already shown]\n{}",
            numbered(9, 4),
            numbered(21, 1)
        )
    );
}

#[test]
fn moved_lines_are_left_out_with_their_old_numbers() {
    let mut model = Model::new();
    model.put("a", numbered(1, 20));
    model.read("a");
    model.put("a", format!("new\n{}", numbered(1, 20)));
    assert_eq!(
        model.read("a"),
        (
            "lines 1-21 of 21; already shown: 2-21 (as 1-20)".to_owned(),
            "new\n[lines 2-21 already shown]\n".to_owned()
        )
    );
    // The numbers are now those of the last reply.
    model.put("a", numbered(1, 20));
    assert_eq!(
        model.read_part("a", 1, 30).0,
        "lines 1-20 of 20; already shown: 1-20 (as 2-21)"
    );
}

#[test]
fn nothing_is_left_out_when_the_reply_would_not_be_shorter() {
    let mut model = Model::new();
    model.put("a", "\n".repeat(9));
    model.read("a");
    assert_eq!(
        model.read("a"),
        ("lines 1-9 of 9".to_owned(), "\n".repeat(9))
    );
}

#[test]
fn the_limit_counts_what_is_sent() {
    let mut model = Model::new();
    model.put("a", numbered(1, 2000));
    let mut offset = 1;
    loop {
        let status = model.read_part("a", offset, 0).0;
        let Some((_, next)) = status.split_once("continue at offset ") else {
            break;
        };
        offset = next.parse().unwrap();
    }
    assert!(offset > 1);
    model.put("a", format!("{}last\n", numbered(1, 2000)));
    assert_eq!(
        model.read("a").0.split(';').next().unwrap(),
        "lines 1-2001 of 2001"
    );
}

#[test]
fn a_line_too_long_to_send_can_be_left_out() {
    let mut model = Model::new();
    let long = format!("{}\n{}", "x".repeat(17 * 1024), numbered(1, 4));
    model.write("a", &long);
    assert_eq!(model.status("a"), "lines 1-5 of 5; already shown: 1-5");
}

#[test]
fn a_write_is_known_whole() {
    let mut model = Model::new();
    model.write("a", &numbered(1, 9));
    assert_eq!(model.status("a"), "lines 1-9 of 9; already shown: 1-9");
}

#[test]
fn an_edit_moves_the_lines_and_the_line_it_pieced_together_is_sent() {
    let mut model = Model::new();
    model.put("a", numbered(1, 20));
    model.read("a");
    model.edit("a", "number 10", "ten");
    assert_eq!(
        model.read("a"),
        (
            "lines 1-20 of 20; already shown: 1-9, 11-20".to_owned(),
            "[lines 1-9 already shown]\nline ten\n[lines 11-20 already shown]\n".to_owned()
        )
    );
    // Sent by that read, it is now in an entry.
    assert_eq!(
        model.read_part("a", 1, 30).0,
        "lines 1-20 of 20; already shown: 1-20"
    );
    // Whole lines of a `new` are in an entry.
    model.edit("a", "line number 1\n", "one\nand a half\n");
    assert_eq!(model.status("a"), "lines 1-21 of 21; already shown: 1-21");
}

#[test]
fn an_edit_of_a_crlf_file_is_followed() {
    let mut model = Model::new();
    let text = numbered(1, 20).replace('\n', "\r\n");
    model.put("a", &text);
    model.read("a");
    model.edit("a", "line number 10\n", "ten\n");
    let (status, sent) = model.read("a");
    assert_eq!(status, "lines 1-20 of 20; already shown: 1-9, 11-20");
    // The line ends are not those of `new`.
    assert_eq!(
        sent,
        "[lines 1-9 already shown]\r\nten\r\n[lines 11-20 already shown]\r\n"
            .replace("]\r\n", "]\n")
    );
    assert_eq!(model.notes(), [""; 0]);
}

#[test]
fn an_edit_that_is_not_once_in_the_known_lines_forgets_them() {
    for (reads, old) in [
        // Not read.
        (&[(1, 10)][..], "number 15"),
        // Over two results.
        (&[(1, 10), (11, 10)], "number 10\nline number 11"),
    ] {
        let mut model = Model::new();
        model.put("a", numbered(1, 21));
        for &(offset, limit) in reads {
            model.read_part("a", offset, limit);
        }
        model.edit("a", old, "x");
        assert!(model.shown.file(&model.path("a")).is_none(), "{old}");
    }
    // Twice in the known lines, though once in the file.
    let mut model = Model::new();
    model.put("a", numbered(1, 9));
    model.read("a");
    model.put("a", format!("{}{}", numbered(1, 9), numbered(1, 9)));
    model.read_part("a", 10, 9);
    model.put("a", numbered(1, 9));
    model.edit("a", "number 5", "x");
    assert!(model.unseen("a").is_some());
    assert_eq!(model.status("a"), "lines 1-9 of 9");
    assert!(model.unseen("a").is_none());
}

#[test]
fn a_file_known_whole_cannot_be_written_until_all_of_a_change_is_seen() {
    let mut model = Model::new();
    let long = format!("{}\n", "x".repeat(3000));
    // In one read, or in pieces.
    for reads in [&[(0, 0)][..], &[(1, 10), (11, 20)]] {
        model.put("a", numbered(1, 30));
        for &(offset, limit) in reads {
            model.read_part("a", offset, limit);
        }
        // The same lines again change nothing.
        model.read_part("a", 5, 6);
        assert!(model.unseen("a").is_none());
        model.put("a", numbered(1, 30) + &long);
        assert_eq!(model.unseen("a").unwrap(), ["a changed"]);
        assert_eq!(model.notes(), ["a changed"]);
        // Not the part that changed, and not named again.
        model.read_part("a", 5, 6);
        assert_eq!(model.notes(), [""; 0]);
        assert_eq!(model.unseen("a").unwrap(), ["a changed"]);
        model.read_part("a", 31, 1);
        assert!(model.unseen("a").is_none());
        model.shown.forget(&model.path("a"));
    }

    // An edit of a line that came from outside.
    model.put("b", numbered(1, 30));
    model.read("b");
    model.put("b", numbered(1, 30) + &long + "other\n");
    model.edit("b", "other", "mine");
    assert_eq!(model.notes(), ["b changed"]);
    assert_eq!(model.unseen("b").unwrap(), ["b changed"]);
    model.read_part("b", 1, 30);
    assert_eq!(model.unseen("b").unwrap(), ["b changed"]);
    model.read("b");
    assert!(model.unseen("b").is_none());
}

#[test]
fn an_edit_over_two_reads_of_a_whole_file_is_followed() {
    let mut model = Model::new();
    model.put("a", numbered(1, 20));
    model.read_part("a", 1, 10);
    model.read_part("a", 11, 10);
    model.edit("a", "number 10\nline number 11\n", "number ten\n");
    assert!(model.unseen("a").is_none());
    assert_eq!(model.notes(), [""; 0]);
}

#[test]
fn a_result_that_does_not_fit_forgets_the_file() {
    for (status, text) in [
        ("lines 1-2 of 2", "one\n"),
        ("lines 1-1 of 2", "one\ntwo\n"),
        ("lines 1-9 of 9", ""),
        (
            "lines 1-5 of 9; already shown: 1-5 (as 40-44)",
            "[lines 1-5 already shown]\n",
        ),
        (
            "lines 1-5 of 9; already shown: 1-5",
            "[lines 1-6 already shown]\n",
        ),
        ("lines 1-99 of 9", "one\n"),
        ("lines 01-1 of 1", "one\n"),
        ("lines 1-1 of 1; more", "one\n"),
        ("shown", "one\n"),
        (
            "lines 1-18446744073709551615 of 18446744073709551615",
            "one\n",
        ),
    ] {
        let mut model = Model::new();
        model.write("a", &numbered(1, 9));
        let path = model.path("a");
        model.shown.saw(&path, None, None, status, text);
        assert!(model.shown.file(&path).is_none(), "{status}");
    }
}

#[test]
fn a_file_may_hold_what_fi_writes() {
    let mut model = Model::new();
    let text = "[lines 1-9 already shown]\nlines 1-9 of 9\n".repeat(5);
    let name = "a changed: lines 1-1 of 1";
    model.put(name, &text);
    model.put("a", "one\n");
    model.read(name);
    model.read("a");
    assert_eq!(model.status(name), "lines 1-10 of 10; already shown: 1-10");
    model.put(name, format!("{text}more\n"));
    let told = model.notes();
    assert_eq!(
        told[0],
        format!("{name} changed: lines 1-11 of 11; already shown: 1-10")
    );
    assert_eq!(
        model.shown.file(&model.path("a")).unwrap().lines().count(),
        1
    );
    assert_eq!(
        model.shown.file(&model.path(name)).unwrap().lines().count(),
        11
    );
}

#[test]
fn line_ends_are_part_of_a_line() {
    let mut model = Model::new();
    let text = numbered(1, 9);
    model.put("a", &text);
    model.read("a");
    // CRLF.
    model.put("a", text.replace('\n', "\r\n"));
    assert_eq!(model.status("a"), "lines 1-9 of 9");
    // A last line without its end.
    model.put("a", text.strip_suffix('\n').unwrap());
    model.shown = Shown::default();
    model.read("a");
    let left = model.read("a");
    assert_eq!(left.1, "[lines 1-9 already shown]");
    model.put("a", &text);
    assert_eq!(
        model.read_part("a", 1, 0).1,
        "[lines 1-8 already shown]\nline number 9\n"
    );
}

#[test]
fn an_empty_file_gets_content_and_a_file_shrinks() {
    let mut model = Model::new();
    model.put("a", "");
    assert_eq!(model.status("a"), "empty file");
    model.put("a", "one\n");
    assert_eq!(model.notes(), ["a changed: lines 1-1 of 1", "one\n"]);
    model.put("a", numbered(1, 20));
    model.read("a");
    model.put("a", numbered(1, 8));
    assert_eq!(model.status("a"), "lines 1-8 of 8; already shown: 1-8");
    assert_eq!(
        model.shown.file(&model.path("a")).unwrap().lines().count(),
        8
    );
    model.put("a", "");
    assert_eq!(model.notes(), ["a changed: empty file", ""]);
    assert_eq!(model.notes(), [""; 0]);
}

#[test]
fn a_file_known_whole_must_be_equal_and_other_runs_only_there() {
    let mut model = Model::new();
    model.put("whole", numbered(1, 9));
    model.put("part", numbered(1, 20));
    model.read("whole");
    model.read_part("part", 3, 4);
    model.read_part("part", 12, 4);
    assert_eq!(model.notes(), [""; 0]);

    model.put("whole", format!("{}more\n", numbered(1, 9)));
    model.put("part", format!("x\n{}more\n", numbered(1, 20)));
    let told = model.told();
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[0].starts_with("whole changed: lines 1-10 of 10"));
    assert!(model.unseen("part").is_none());

    // Out of order.
    model.put("part", format!("{}{}", numbered(12, 4), numbered(3, 4)));
    assert_eq!(model.unseen("part").unwrap(), ["part changed"]);
    // Only the end of a line.
    let text = numbered(1, 20).replace("line number 3\n", "a line number 3\n");
    model.put("part", text);
    assert_eq!(model.unseen("part").unwrap(), ["part changed"]);
}

#[test]
fn a_file_that_cannot_be_compared_has_changed_and_one_that_is_gone_is_deleted() {
    let mut model = Model::new();
    for name in ["gone", "directory", "binary", "large", "closed"] {
        model.write(name, "text\n");
    }
    fs::remove_file(model.path("gone")).unwrap();
    fs::remove_file(model.path("directory")).unwrap();
    fs::create_dir(model.path("directory")).unwrap();
    model.put("binary", [0xff]);
    let large = File::options()
        .write(true)
        .open(model.path("large"))
        .unwrap();
    large.set_len(64 * 1024 * 1024 + 1).unwrap();
    let mode = fs::Permissions::from_mode(0o0);
    fs::set_permissions(model.path("closed"), mode).unwrap();
    assert!(model.unseen("gone").is_none());
    assert_eq!(
        model.notes(),
        [
            "binary changed",
            "closed changed",
            "directory changed",
            "gone deleted",
            "large changed"
        ]
    );
    assert!(model.shown.file(&model.path("gone")).is_none());
    assert_eq!(model.notes(), [""; 0]);
}

#[test]
fn a_marked_file_is_not_named_again_and_cannot_be_written_until_read() {
    let mut model = Model::new();
    model.put("a", numbered(1, 20));
    model.read_part("a", 1, 10);
    model.put("a", numbered(2, 20));
    assert_eq!(model.notes(), ["a changed"]);
    model.put("a", numbered(3, 20));
    assert_eq!(model.notes(), [""; 0]);
    assert_eq!(model.unseen("a").unwrap(), ["a changed"]);
    // As it was, and still not seen since it was named.
    model.put("a", numbered(1, 20));
    assert_eq!(model.unseen("a").unwrap(), ["a changed"]);
    model.read("a");
    assert!(model.unseen("a").is_none());
}

#[test]
fn a_part_read_after_a_change_lets_a_write_pass_only_when_it_holds_the_change() {
    let mut model = Model::new();
    model.put("a", numbered(1, 30));
    model.read_part("a", 1, 10);
    model.read_part("a", 21, 10);
    model.put("a", numbered(1, 30).replace("number 25", "changed"));
    assert_eq!(model.notes(), ["a changed"]);
    model.read_part("a", 1, 10);
    assert_eq!(model.unseen("a").unwrap(), ["a changed"]);
    model.read_part("a", 21, 10);
    assert!(model.unseen("a").is_none());
}

#[test]
fn a_note_holds_a_read_of_at_most_2_kib_of_a_file_known_whole() {
    // The status and the text together.
    let status = "lines 1-1 of 1".len();
    for (length, whole) in [(2048 - status - 1, true), (2048 - status, false)] {
        let mut model = Model::new();
        model.write("a", "b\n");
        let line = format!("{}\n", "a".repeat(length));
        model.put("a", &line);
        let expected: Vec<String> = if whole {
            vec!["a changed: lines 1-1 of 1".to_owned(), line]
        } else {
            vec!["a changed".to_owned()]
        };
        assert_eq!(model.told(), expected);
    }
    // What is left out does not count.
    let mut model = Model::new();
    model.write("a", &numbered(1, 900));
    model.put("a", format!("{}more\n", numbered(1, 900)));
    assert_eq!(
        model.notes(),
        [
            "a changed: lines 1-901 of 901; already shown: 1-900",
            "[lines 1-900 already shown]\nmore\n"
        ]
    );
    // Nor when the reply would not end at the end of the file.
    model.write("b", "b\n");
    model.put("b", "\n".repeat(20 * 1024));
    assert_eq!(model.told(), ["b changed"]);
}

#[test]
fn a_note_ignores_the_repeat_and_can_leave_nothing_out() {
    let mut model = Model::new();
    model.put("a", numbered(1, 9));
    model.read("a");
    model.read("a");
    model.put("a", format!("{}more\n", numbered(1, 9)));
    let cwd = model.directory.path().to_owned();
    let all = notes(&model.shown, &mut model.looks, &cwd, false);
    assert_eq!(
        all,
        [
            "a changed: lines 1-10 of 10".to_owned(),
            format!("{}more\n", numbered(1, 9))
        ]
    );
    assert_eq!(
        model.told()[0],
        "a changed: lines 1-10 of 10; already shown: 1-9"
    );
}

#[test]
fn at_most_20_files_are_named_at_once() {
    let mut model = Model::new();
    let names: Vec<String> = (0_u8..27).map(|number| format!("f{number:02}")).collect();
    for name in &names {
        model.write(name, "a\n");
        model.put(name, "b".repeat(3000));
    }
    let told = model.notes();
    let mut expected: Vec<String> = names[..20]
        .iter()
        .map(|name| format!("{name} changed"))
        .collect();
    expected.push("and 7 more files changed".to_owned());
    assert_eq!(told, expected);
    let rest: Vec<String> = names[20..]
        .iter()
        .map(|name| format!("{name} changed"))
        .collect();
    assert_eq!(model.notes(), rest);
}

#[test]
fn a_path_outside_the_directory_is_whole() {
    let mut model = Model::new();
    let other = tempfile::tempdir().unwrap();
    let path = other.path().join("a b");
    fs::write(&path, "one\n").unwrap();
    model.shown.wrote(&path, "two\n");
    assert_eq!(
        model.notes(),
        [
            format!("{} changed: lines 1-1 of 1", path.display()),
            "one\n".to_owned()
        ]
    );
    assert!(model.shown.file(&path).is_some());
}

#[test]
fn an_edit_elsewhere_does_not_make_a_marked_file_writable() {
    let mut model = Model::new();
    model.put("a", numbered(1, 30));
    model.read_part("a", 1, 10);
    model.put("a", numbered(2, 29));
    assert_eq!(model.notes(), ["a changed"]);
    model.edit("a", "number 25", "x");
    assert_eq!(model.unseen("a").unwrap(), ["a changed"]);
}

#[test]
fn a_file_that_looks_the_same_is_not_read_again() {
    let mut model = Model::new();
    model.put("a", "one\n");
    model.read("a");
    assert_eq!(model.notes(), [""; 0]);
    let path = model.path("a");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    model.put("a", "two\n");
    let file = File::options().write(true).open(&path).unwrap();
    file.set_modified(modified).unwrap();
    assert_eq!(model.notes(), [""; 0]);
    // A `write` always looks at the content.
    assert!(model.unseen("a").is_some());
}

#[test]
fn what_took_the_place_of_a_file_is_a_change() {
    let mut model = Model::new();
    let path = model.path("a");
    // The first cannot be opened, the second is no file and reads as an empty one.
    for target in [path.clone(), PathBuf::from("/dev/null")] {
        model.put("a", "");
        model.read("a");
        assert!(model.unseen("a").is_none());
        fs::remove_file(&path).unwrap();
        symlink(&target, &path).unwrap();
        assert_eq!(model.unseen("a").unwrap(), ["a changed"], "{target:?}");
        fs::remove_file(&path).unwrap();
        model.shown.forget(&path);
    }
}

#[test]
fn a_last_line_without_end_is_compared_to_its_end() {
    let mut model = Model::new();
    let text = numbered(1, 9);
    let text = text.trim_end();
    model.put("a", text);
    model.read_part("a", 5, 5);
    assert!(model.unseen("a").is_none());
    model.put("a", format!("{text}0"));
    assert_eq!(model.unseen("a").unwrap(), ["a changed"]);
}

#[test]
fn a_reply_with_lines_left_out_has_at_most_16_kib() {
    let left_out = "[lines 1-10 already shown]\n";
    let room = 16 * 1024 - left_out.len();
    for (length, expected) in [
        (room, "lines 1-11 of 11; already shown: 1-10"),
        (
            room + 1,
            "lines 1-10 of 11; already shown: 1-10, continue at offset 11",
        ),
    ] {
        let mut model = Model::new();
        model.put("a", numbered(1, 10));
        model.read("a");
        model.put(
            "a",
            format!("{}{}\n", numbered(1, 10), "y".repeat(length - 1)),
        );
        assert_eq!(model.status("a"), expected);
    }
}

#[test]
fn a_reply_that_would_be_as_long_is_sent_in_full() {
    // `; already shown: 1-5` and `[lines 1-5 already shown]` with its end take 46 bytes.
    for (last, expected) in [
        ("123456789\n", "lines 1-5 of 5"),
        ("1234567890\n", "lines 1-5 of 5; already shown: 1-5"),
    ] {
        let mut model = Model::new();
        model.put("a", "12345678\n".repeat(4) + last);
        model.read("a");
        assert_eq!(model.status("a"), expected);
    }
}

#[test]
fn no_more_lines_are_compared_than_a_reply_can_cover() {
    let mut model = Model::new();
    model.put("a", "123456789\n");
    model.read("a");
    let known = model.shown.file(&model.path("a")).unwrap();
    let many = iter::repeat_n("123456789\n", 9999);
    assert_eq!(candidates(many, known).len(), (10 + 16 * 1024) / 10);
}

#[test]
fn a_result_with_a_line_too_many_forgets_the_file() {
    let mut model = Model::new();
    model.put("a", "a\nb\n");
    model.read("a");
    let path = model.path("a");
    model
        .shown
        .saw(&path, None, None, "lines 1-2 of 2", "a\nb\nc\n");
    assert!(model.shown.file(&path).is_none());
}

#[test]
fn a_status_with_impossible_numbers_is_none() {
    for status in [
        "lines 0-3 of 5",
        "lines 1-6 of 5",
        "lines 1-9 of 9; already shown: 0-4 (as 1-5)",
        "lines 1-9 of 9; already shown: 3-7 (as 0-4)",
    ] {
        assert_eq!(Status::parse(status), None, "{status}");
    }
}
