// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    error::Error as _,
    fs::{self, File, Permissions},
    io,
    num::NonZeroUsize,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    process::Command,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use tempfile::TempDir;

use crate::{
    Contents, Edit, EditError, LineCount, MediaError, ReadError, WriteError, edit, media, read,
    write,
};

mod shown;

fn file(directory: &TempDir, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = directory.path().join(name);
    fs::write(&path, content).unwrap();
    path
}

/// The bytes that `images` adds after the size: a GIF has 3 more in its header.
const AFTER_SIZE: usize = 3;

/// The start of an image of each format, with its size.
fn images(width: u16, height: u16) -> [(&'static str, Vec<u8>); 6] {
    let (wide, high) = (u32::from(width), u32::from(height));
    let webp = |rest: &[&[u8]]| [b"RIFF\0\0\0\0WEBP", rest.concat().as_slice()].concat();
    let [w0, w1, w2, _] = (wide.saturating_sub(1)).to_le_bytes();
    let [h0, h1, h2, _] = (high.saturating_sub(1)).to_le_bytes();
    let packed = wide.saturating_sub(1) | (high.saturating_sub(1) << 14_u32);
    [
        (
            "image/png",
            [
                b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".as_slice(),
                &wide.to_be_bytes(),
                &high.to_be_bytes(),
            ]
            .concat(),
        ),
        (
            "image/gif",
            [
                b"GIF89a".as_slice(),
                &width.to_le_bytes(),
                &height.to_le_bytes(),
            ]
            .concat(),
        ),
        (
            "image/jpeg",
            [
                b"\xff\xd8\xff\xe0\0\x04\0\0\xff\xc0\0\x11\x08".as_slice(),
                &height.to_be_bytes(),
                &width.to_be_bytes(),
            ]
            .concat(),
        ),
        (
            "image/webp",
            webp(&[
                b"VP8 \0\0\0\0\0\0\0\x9d\x01\x2a",
                &width.to_le_bytes(),
                &height.to_le_bytes(),
            ]),
        ),
        (
            "image/webp",
            webp(&[b"VP8L\0\0\0\0\x2f", &packed.to_le_bytes()]),
        ),
        (
            "image/webp",
            webp(&[b"VP8X\0\0\0\0\0\0\0\0", &[w0, w1, w2, h0, h1, h2]]),
        ),
    ]
    .map(|(mime, mut bytes)| {
        bytes.extend([0; AFTER_SIZE]);
        (mime, bytes)
    })
}

/// The status and the text of lines of `path`.
fn lines(path: &Path, offset: Option<usize>, limit: Option<usize>) -> (String, String) {
    let number = |number: usize| NonZeroUsize::new(number).unwrap();
    match read(path, offset.map(number), limit.map(number), None).unwrap() {
        Contents::Text { status, text } => (status, text),
        Contents::Media { mime, .. } => panic!("{mime}"),
    }
}

fn shown(status: &str, text: &str) -> (String, String) {
    (status.to_owned(), text.to_owned())
}

/// Why `read` does not take the image or the PDF at `path`.
fn unfit(path: &Path) -> MediaError {
    let error = refused(path, None);
    let ReadError::Media { source, .. } = error else {
        panic!("{error}");
    };
    source
}

fn refused(path: &Path, offset: Option<usize>) -> ReadError {
    read(path, offset.and_then(NonZeroUsize::new), None, None).unwrap_err()
}

#[test]
fn read_gives_whole_lines_and_says_which() {
    let directory = tempfile::tempdir().unwrap();
    let path = file(&directory, "a", "one\ntwo\nthree\n");
    assert_eq!(
        lines(&path, None, None),
        shown("lines 1-3 of 3", "one\ntwo\nthree\n")
    );
    assert_eq!(
        lines(&path, Some(2), Some(1)),
        shown("lines 2-2 of 3, continue at offset 3", "two\n")
    );
    assert_eq!(
        lines(&path, Some(2), Some(9)),
        shown("lines 2-3 of 3", "two\nthree\n")
    );
    let unfinished = file(&directory, "b", "one\r\ntwo");
    assert_eq!(
        lines(&unfinished, None, None),
        shown("lines 1-2 of 2", "one\r\ntwo")
    );
    let empty = file(&directory, "c", "");
    assert_eq!(lines(&empty, None, None), shown("empty file", ""));
}

#[test]
fn read_stops_at_16_kib() {
    let directory = tempfile::tempdir().unwrap();
    let full = format!("{}\n", "a".repeat(16 * 1024 - 1));
    let exact = file(&directory, "exact", &full);
    assert_eq!(lines(&exact, None, None), shown("lines 1-1 of 1", &full));
    let more = file(&directory, "more", format!("{full}b"));
    assert_eq!(
        lines(&more, None, None),
        shown("lines 1-1 of 2, continue at offset 2", &full)
    );
    assert_eq!(lines(&more, Some(2), None), shown("lines 2-2 of 2", "b"));
    // `é` is two bytes: the second line starts inside the limit and ends past it.
    let start = format!("{}\n", "a".repeat(16 * 1024 - 3));
    let multibyte = file(&directory, "multibyte", format!("{start}éé\n"));
    assert_eq!(
        lines(&multibyte, None, None),
        shown("lines 1-1 of 2, continue at offset 2", &start)
    );
}

#[test]
fn read_says_what_to_do_instead() {
    let directory = tempfile::tempdir().unwrap();
    let said = |path: &Path, offset| refused(path, offset).to_string();
    let two = file(&directory, "two", "a\nb\n");
    assert_eq!(
        said(&two, Some(3)),
        "offset 3 is past the end: the file has 2 lines"
    );
    let empty = file(&directory, "empty", "");
    assert!(said(&empty, Some(2)).ends_with("has 0 lines"));
    let long = file(&directory, "long", "a".repeat(16 * 1024 + 1));
    assert_eq!(said(&long, None), "line 1 is over 16 KiB: read it with nu");
    let binary = file(&directory, "binary", [b'a', 0xff]);
    assert!(said(&binary, None).ends_with("is not UTF-8 text: read it with nu"));
    assert!(said(directory.path(), None).ends_with("is a directory: list it with nu"));
    assert!(matches!(
        refused(&directory.path().join("none"), None),
        ReadError::Io { .. }
    ));
    for (name, head, size, end) in [
        (
            "text",
            "a",
            64 * 1024 * 1024,
            "over 64 MiB: read it with nu",
        ),
        (
            "image",
            "GIF89a\x01\0\x01\0\0\0\0",
            7_500_000,
            "over the limit of 7.5 MB",
        ),
        ("pdf", "%PDF-", 20_000_000, "over the limit of 20 MB"),
    ] {
        let large = file(&directory, name, head);
        let resized = File::options().write(true).open(&large).unwrap();
        resized.set_len(size + 1).unwrap();
        let error = refused(&large, None);
        let why = error
            .source()
            .map_or_else(|| error.to_string(), ToString::to_string);
        assert!(why.ends_with(end), "{name}: {why}");
        resized.set_len(size).unwrap();
        // The text is one long line.
        match read(&large, None, None, None) {
            Ok(Contents::Media { .. }) => assert_ne!(name, "text"),
            Err(ReadError::LongLine { .. }) => assert_eq!(name, "text"),
            other => panic!("{name}: {}", other.is_ok()),
        }
    }
}

#[test]
fn read_knows_images_and_pdfs_by_their_first_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let others = [
        ("image/gif", b"GIF87a\x01\0\x01\0\0\0\0".to_vec()),
        ("application/pdf", b"%PDF-1.7\n".to_vec()),
    ];
    for (mime, bytes) in images(1, 1).into_iter().chain(others) {
        let path = file(&directory, "wrong.txt", bytes);
        let Contents::Media { mime: found, data } = read(&path, None, None, None).unwrap() else {
            panic!("{mime} read as text");
        };
        assert_eq!(found, mime);
        assert_ne!(data, "");
        assert!(matches!(refused(&path, Some(1)), ReadError::Range { .. }));
        assert!(matches!(
            read(&path, None, NonZeroUsize::new(1), None).unwrap_err(),
            ReadError::Range { .. }
        ));
    }
    // A sound has the same first bytes as an image.
    let sound = file(&directory, "sound", "RIFF1234WAVE");
    assert_eq!(lines(&sound, None, None).1, "RIFF1234WAVE");
    let path = file(&directory, "a", "%PDF-");
    assert_eq!(
        read(&path, None, None, None).unwrap(),
        Contents::Media {
            mime: "application/pdf",
            data: "JVBERi0=".to_owned()
        }
    );
}

#[test]
fn an_image_over_3000_px_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    for (mime, bytes) in images(3000, 3000) {
        let path = file(&directory, "a", bytes);
        assert!(
            matches!(read(&path, None, None, None), Ok(Contents::Media { mime: found, .. }) if found == mime),
            "{mime}"
        );
    }
    for (width, height) in [(3001, 10), (10, 3001)] {
        for (mime, bytes) in images(width, height) {
            let path = file(&directory, "a", bytes);
            let said = unfit(&path).to_string();
            assert!(
                said.contains(&format!("{width} x {height} px")),
                "{mime}: {said}"
            );
            assert!(said.contains("2576 px"), "{mime}: {said}");
        }
    }
}

#[test]
fn an_image_without_a_size_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let mut broken: Vec<Vec<u8>> = Vec::new();
    for (_, mut bytes) in images(10, 10) {
        bytes.truncate(bytes.len() - AFTER_SIZE - 1);
        broken.push(bytes);
    }
    // Neither of the others can say 0.
    for (mime, bytes) in images(0, 10).into_iter().chain(images(10, 0)) {
        if mime != "image/webp" {
            broken.push(bytes);
        }
    }
    broken.push(b"\xff\xd8\xff\xe0\0\0\0\0".to_vec());
    for bytes in broken {
        let path = file(&directory, "a", &bytes);
        assert!(matches!(unfit(&path), MediaError::Header(_)), "{bytes:?}");
    }
}

#[test]
fn media_in_base64_has_its_type_checked() {
    for (mime, bytes) in images(10, 10) {
        assert_eq!(media(&STANDARD.encode(&bytes)).unwrap(), mime);
    }
    assert!(matches!(media("*"), Err(MediaError::Base64(_))));
    for data in ["", "PHN2Zz4="] {
        assert!(matches!(media(data), Err(MediaError::Type)), "{data}");
    }
    for (mime, bytes) in images(3001, 10) {
        let fits = media(&STANDARD.encode(&bytes));
        assert!(matches!(fits, Err(MediaError::Pixels { .. })), "{mime}");
    }
}

#[test]
fn a_fifo_is_refused_at_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    assert!(matches!(refused(&path, None), ReadError::Special { .. }));
    assert!(matches!(
        edit(&path, &[replacing("a", "b")]).unwrap_err(),
        EditError::NotFile { .. }
    ));
    assert!(write(&path, "a").is_err());
}

fn replacing(old: &str, new: &str) -> Edit {
    Edit {
        old: old.to_owned(),
        new: new.to_owned(),
    }
}

/// Edits a file that holds `before`. Returns what was said and what the file holds then.
fn edited(before: &str, edits: &[(&str, &str)]) -> (Result<String, String>, String) {
    let directory = tempfile::tempdir().unwrap();
    let path = file(&directory, "a", before);
    let edits: Vec<Edit> = edits
        .iter()
        .map(|&(old, new)| replacing(old, new))
        .collect();
    let said = edit(&path, &edits)
        .map(|done| done.said)
        .map_err(|error| error.to_string());
    (said, fs::read_to_string(&path).unwrap())
}

#[test]
fn edit_replaces_each_old_and_numbers_the_new_lines() {
    let (said, after) = edited("a\nb\nc\nd\n", &[("d\n", "D\n"), ("a\n", "A\nA2\n")]);
    assert_eq!(after, "A\nA2\nb\nc\nD\n");
    assert_eq!(said.unwrap(), "edited lines 1-2, 5-5");
    // The lines are those of the new file, whatever the edits before added and removed.
    let edits = [("a\nb\n", "x\n"), ("c", "y\ny"), ("e", "z")];
    let (said, after) = edited("a\nb\nc\nd\ne\n", &edits);
    assert_eq!(after, "x\ny\ny\nd\nz\n");
    assert_eq!(said.unwrap(), "edited lines 1-1, 2-3, 5-5");
    // Edits that touch do not overlap.
    let (said, after) = edited("abcd\n", &[("ab", "1"), ("cd", "2")]);
    assert_eq!(after, "12\n");
    assert_eq!(said.unwrap(), "edited lines 1-1, 1-1");
    let (said, after) = edited("a\nb\n", &[("b\n", "")]);
    assert_eq!(after, "a\n");
    assert_eq!(said.unwrap(), "edited lines 1-1");
}

#[test]
fn a_wrong_edit_changes_nothing_and_says_why() {
    let text = "x\ny\nx\n\nx\naaa\n";
    for (edits, expected) in [
        (&[][..], "`edits` is empty"),
        (&[("y", "z"), ("", "z")], "edit 2: `old` is empty"),
        (&[("y", "y")], "edit 1: `old` and `new` are the same"),
        (&[("y", "z"), ("w", "z")], "edit 2: `old` was not found"),
        (
            &[("x", "z")],
            "edit 1: `old` was found at lines 1, 3 and 5: it must be there once",
        ),
        // Found twice, though the two overlap.
        (
            &[("aa", "z")],
            "edit 1: `old` was found at lines 6 and 6: it must be there once",
        ),
        (&[("y\nx", "z"), ("x\n\n", "z")], "edits 1 and 2 overlap"),
    ] {
        let (said, after) = edited(text, edits);
        assert_eq!(said.unwrap_err(), expected);
        assert_eq!(after, text);
    }
    let (said, _) = edited(&"x\n".repeat(10), &[("x", "z")]);
    assert!(
        said.unwrap_err()
            .contains("lines 1, 2, 3, 4, 5, 6, 7, 8, 9 and 10:")
    );
    let many = "x\n".repeat(12);
    let (said, after) = edited(&many, &[("x", "z")]);
    assert!(
        said.unwrap_err()
            .contains("lines 1, 2, 3, 4, 5, 6, 7, 8, 9, 10 and more:")
    );
    assert_eq!(after, many);
}

#[test]
fn a_missing_old_shows_the_closest_lines() {
    let text = "fn a() {\n    one();\n}\nfn b() {\n    two();\n    three();\n}\n";
    let (said, after) = edited(text, &[("fn b() {\ntwo();\nfour();", "")]);
    assert_eq!(
        said.unwrap_err(),
        "edit 1: `old` was not found. The closest lines are 4-6:\nfn b() {\n    two();\n    three();"
    );
    assert_eq!(after, text);
    // Less than half of the lines are equal.
    let (said, _) = edited(text, &[("fn b() {\nnine();\nfour();", "")]);
    assert_eq!(said.unwrap_err(), "edit 1: `old` was not found");
    // Half of the lines are equal, and they are shown up to 16 KiB.
    for (length, shown) in [(16 * 1024 - 2, true), (16 * 1024 - 1, false)] {
        let line = "a".repeat(length);
        let (said, _) = edited(&format!("{line}\nb"), &[(&format!("{line}\nc"), "")]);
        let lines = if shown {
            format!(":\n{line}\nb")
        } else {
            String::new()
        };
        let expected = format!("edit 1: `old` was not found. The closest lines are 1-2{lines}");
        assert!(said.unwrap_err() == expected, "{length}");
    }
}

#[test]
fn edit_takes_newlines_for_those_of_a_crlf_file() {
    let (said, after) = edited("a\r\nb\r\nc\r\n", &[("a\nb\n", "1\n2\n")]);
    assert_eq!(after, "1\r\n2\r\nc\r\n");
    assert_eq!(said.unwrap(), "edited lines 1-2");
    // Also when `old` is one line, which is found as it is.
    let (_, after) = edited("a\r\nb\r\n", &[("a", "1\n2")]);
    assert_eq!(after, "1\r\n2\r\nb\r\n");
    // Lines found with their own line ends keep them.
    let (_, after) = edited("a\nb\r\n", &[("a\nb", "1\n2")]);
    assert_eq!(after, "1\n2\r\n");
    let (_, after) = edited("a\nb\n", &[("a", "1\n2")]);
    assert_eq!(after, "1\n2\nb\n");
}

#[test]
fn write_creates_the_directories_and_counts_the_lines() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("a/b/c");
    assert_eq!(write(&path, "one\ntwo").unwrap().said, "wrote 2 lines");
    assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo");
    // As `fs::write` would have made it.
    let plain = file(&directory, "plain", "");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode(&path), mode(&plain));

    // Below a file.
    let error = write(&plain.join("a"), "").unwrap_err();
    let WriteError::Io { ref source, .. } = error else {
        panic!("{error:?}");
    };
    assert_eq!(source.kind(), io::ErrorKind::NotADirectory);
}

#[test]
fn edit_and_write_count_the_lines_that_differ() {
    let directory = tempfile::tempdir().unwrap();
    let count = |added, removed| Some(LineCount { added, removed });
    let new = directory.path().join("new");
    assert_eq!(write(&new, "a\nb\nc\n").unwrap().lines, count(3, 0));
    assert_eq!(write(&new, "a\nb\nc\n").unwrap().lines, count(0, 0));
    assert_eq!(write(&new, "a\nB\nB2\nc\n").unwrap().lines, count(2, 1));
    // A last line without its break is another line.
    assert_eq!(write(&new, "a\nB\nB2\nc").unwrap().lines, count(1, 1));
    assert_eq!(write(&new, "").unwrap().lines, count(0, 4));
    let edited = |text: &str, old: &str, new: &str| {
        let path = file(&directory, "edited", text);
        edit(&path, &[replacing(old, new)]).unwrap().lines
    };
    assert_eq!(edited("a\nb\nc\n", "b\n", ""), count(0, 1));
    assert_eq!(edited("a\nb\nc\n", "b", "B\nB2"), count(2, 1));
    assert_eq!(edited("a\nb", "b", "b\n"), count(1, 1));
    // What cannot be read is not counted.
    let binary = file(&directory, "binary", "a\n");
    fs::set_permissions(&binary, Permissions::from_mode(0o200)).unwrap();
    assert_eq!(write(&binary, "b\n").unwrap().lines, None);
}

#[test]
fn edit_and_write_keep_the_mode_and_the_links() {
    let directory = tempfile::tempdir().unwrap();
    let target = file(&directory, "target", "a");
    fs::set_permissions(&target, Permissions::from_mode(0o750)).unwrap();
    let link = directory.path().join("link");
    symlink("target", &link).unwrap();
    edit(&link, &[replacing("a", "b")]).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "b");
    write(&link, "c").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "c");
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    let mode = fs::metadata(&target).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o750);

    let dangling = directory.path().join("dangling");
    symlink("new/file", &dangling).unwrap();
    write(&dangling, "d").unwrap();
    assert!(fs::symlink_metadata(&dangling).unwrap().is_symlink());
    assert_eq!(
        fs::read_to_string(directory.path().join("new/file")).unwrap(),
        "d"
    );
    let around = directory.path().join("around");
    symlink("around", &around).unwrap();
    assert!(write(&around, "e").is_err());
}

#[test]
fn a_read_only_directory_leaves_the_file_and_nothing_else() {
    let directory = tempfile::tempdir().unwrap();
    let path = file(&directory, "a", "a");
    let mode = |mode| fs::set_permissions(directory.path(), Permissions::from_mode(mode)).unwrap();
    mode(0o500);
    let edited = edit(&path, &[replacing("a", "b")]);
    let written = write(&path, "b");
    let left = fs::read_dir(directory.path()).unwrap().count();
    mode(0o700);
    assert!(edited.is_err());
    assert!(written.is_err());
    assert_eq!(left, 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), "a");
}
