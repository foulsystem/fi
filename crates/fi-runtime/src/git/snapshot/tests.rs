// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    fmt::Write as _,
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

use git2::Repository;

use super::{Changed, Kind, Review, ReviewError, Sign, base, open, tree};
use crate::git::{Workspace, tests::Repositories};

/// A repository at `work`, and the snapshot repository of a session beside it.
struct Fixture {
    repositories: Repositories,
    workspace: Workspace,
    own: PathBuf,
}

impl Fixture {
    fn new(name: &str, files: &[&str]) -> Self {
        let repositories = Repositories::new(&format!("snapshot-{name}"));
        repositories.repository("work", files);
        Self::at(repositories, "work")
    }

    fn at(repositories: Repositories, directory: &str) -> Self {
        let workspace = repositories.workspace(directory);
        let own = repositories.0.join("own");
        Self {
            repositories,
            workspace,
            own,
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.repositories.0.join("work").join(path)
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.path(path)).unwrap();
    }

    fn mode(&self, path: &str, mode: u32) {
        fs::set_permissions(self.path(path), fs::Permissions::from_mode(mode)).unwrap();
    }

    fn git(&self, arguments: &[&str]) -> String {
        self.repositories.git("work", arguments)
    }

    async fn keep(&self) {
        self.workspace.keep(&self.own).await;
    }

    async fn review(&self) -> Review {
        self.workspace.review(&self.own).await.unwrap()
    }

    /// Each changed file as a line, and its lines under it.
    async fn changed(&self) -> Vec<String> {
        let Review::Changes(files) = self.review().await else {
            panic!("no changes");
        };
        files.iter().flat_map(written).collect()
    }
}

fn written(file: &Changed) -> Vec<String> {
    let from = file
        .from
        .as_ref()
        .map_or_else(String::new, |from| format!(" from {from}"));
    let mut lines = vec![format!("{:?} {}{from}", file.kind, file.path)];
    let Some(ref hunks) = file.hunks else {
        lines.push("  not shown".to_owned());
        return lines;
    };
    for (index, hunk) in hunks.iter().enumerate() {
        if index > 0 {
            lines.push("  ...".to_owned());
        }
        lines.extend(hunk.lines.iter().map(|line| {
            let sign = match line.sign {
                Sign::Added => '+',
                Sign::Removed => '-',
                Sign::Same => ' ',
            };
            format!("  {sign}{} {}", line.number, line.text)
        }));
    }
    lines
}

fn numbered(lines: impl IntoIterator<Item = u32>) -> String {
    let mut text = String::new();
    for line in lines {
        writeln!(text, "{line}").unwrap();
    }
    text
}

#[tokio::test]
async fn files_changed_added_deleted_and_renamed_show() {
    let fixture = Fixture::new("files", &[]);
    fixture.write("changed", numbered(1..=20));
    fixture.write("gone", "gone\n");
    fixture.write("old", "moved\nfile\n");
    fixture.keep().await;
    assert_eq!(fixture.review().await, Review::Changes(Vec::new()));

    let text = numbered(1..=20)
        .replace("\n5\n", "\nfive\n")
        .replace("\n16\n", "\n");
    fixture.write("changed", text);
    fixture.remove("gone");
    fs::rename(fixture.path("old"), fixture.path("moved")).unwrap();
    fixture.write("sub/new", "new\nwithout an end");

    assert_eq!(
        fixture.changed().await,
        [
            "Modified changed",
            "   2 2",
            "   3 3",
            "   4 4",
            "  -5 5",
            "  +5 five",
            "   6 6",
            "   7 7",
            "   8 8",
            "  ...",
            "   13 13",
            "   14 14",
            "   15 15",
            "  -16 16",
            "   16 17",
            "   17 18",
            "   18 19",
            "Deleted gone",
            "  -1 gone",
            "Renamed moved from old",
            "Added sub/new",
            "  +1 new",
            "  +2 without an end",
        ]
    );
}

#[tokio::test]
async fn what_was_there_before_the_base_is_not_shown_and_a_commit_hides_nothing() {
    let fixture = Fixture::new("before", &["a", "b"]);
    fixture.write("a", "before\n");
    fixture.write("untracked", "before\n");
    fixture.keep().await;
    fixture.write("b", "after\n");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "--quiet", "-m", "second commit"]);

    assert_eq!(
        fixture.changed().await,
        ["Modified b", "  -1 one", "  +1 after"]
    );
    // The next base takes it in.
    fixture.keep().await;
    assert_eq!(fixture.review().await, Review::Changes(Vec::new()));
}

#[tokio::test]
async fn a_mode_a_binary_file_and_a_link_show() {
    let fixture = Fixture::new("kinds", &["run", "image", "becomes"]);
    symlink("one", fixture.path("link")).unwrap();
    fixture.keep().await;
    fixture.mode("run", 0o755);
    fixture.write("image", b"\0\x01");
    fixture.remove("link");
    symlink("two", fixture.path("link")).unwrap();
    fixture.remove("becomes");
    symlink("run", fixture.path("becomes")).unwrap();

    assert_eq!(
        fixture.changed().await,
        [
            "Deleted becomes",
            "  -1 one",
            "Added becomes",
            "  +1 run",
            "Binary image",
            "Modified link",
            "  -1 one",
            "  +1 two",
            "Modified run",
        ]
    );
}

#[tokio::test]
async fn a_file_and_a_directory_take_the_place_of_each_other() {
    let files = ["file", "directory/inside", "linked/inside", "other/inside"];
    let fixture = Fixture::new("swap", &files);
    fixture.keep().await;
    fs::remove_dir_all(fixture.path("linked")).unwrap();
    symlink("other", fixture.path("linked")).unwrap();
    fixture.remove("file");
    fixture.write("file/inside", "below\n");
    fs::remove_dir_all(fixture.path("directory")).unwrap();
    fixture.write("directory", "flat\n");

    assert_eq!(
        fixture.changed().await,
        [
            "Added directory",
            "  +1 flat",
            "Deleted directory/inside",
            "  -1 one",
            "Deleted file",
            "  -1 one",
            "Added file/inside",
            "  +1 below",
            "Added linked",
            "  +1 other",
            "Deleted linked/inside",
            "  -1 one",
        ]
    );
}

#[tokio::test]
async fn a_file_too_large_is_not_added() {
    let fixture = Fixture::new("large", &["tracked"]);
    fixture.keep().await;
    fixture.write("largest", "a".repeat(5_000_000));
    fixture.write("above", "a".repeat(5_000_001));
    // It stays as it was, and does not look deleted.
    fixture.write("tracked", "a".repeat(5_000_001));

    let Review::Changes(files) = fixture.review().await else {
        panic!("no changes");
    };
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, ["largest"]);
}

#[tokio::test]
async fn ignored_files_do_not_show_unless_tracked() {
    let fixture = Fixture::new("ignored", &[]);
    fixture.write(".gitignore", "*.log\n");
    fixture.write("tracked.log", "one\n");
    fixture.git(&["add", "--force", ".gitignore", "tracked.log"]);
    fixture.git(&["commit", "--quiet", "-m", "second commit"]);
    fs::write(fixture.path(".git/info/exclude"), "secret\n").unwrap();
    fixture.keep().await;
    fixture.write("new.log", "new\n");
    fixture.write("secret", "new\n");
    fixture.write("tracked.log", "two\n");

    assert_eq!(
        fixture.changed().await,
        ["Modified tracked.log", "  -1 one", "  +1 two"]
    );
}

#[tokio::test]
async fn a_file_that_cannot_be_read_is_left_out() {
    let fixture = Fixture::new("unreadable", &["tracked", "closed/inside", "seen"]);
    fixture.keep().await;
    fixture.write("tracked", "changed\n");
    fixture.mode("tracked", 0o000);
    fixture.write("new", "new\n");
    fixture.mode("new", 0o000);
    fixture.write("seen", "changed\n");
    fixture.mode("closed", 0o000);

    let changed = fixture.changed().await;
    fixture.mode("closed", 0o755);

    assert_eq!(changed, ["Modified seen", "  -1 one", "  +1 changed"]);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_name_that_is_not_utf_8_shows_with_replacement_characters() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    let fixture = Fixture::new("latin", &[]);
    fixture.keep().await;
    let name = OsStr::from_bytes(b"caf\xe9");
    fs::write(fixture.path("").join(name), b"caf\xe9\n").unwrap();

    assert_eq!(
        fixture.changed().await,
        ["Added caf\u{fffd}", "  +1 caf\u{fffd}"]
    );
}

#[tokio::test]
async fn a_repository_inside_is_left_out() {
    let fixture = Fixture::new("inside", &["a"]);
    fixture.keep().await;
    fixture.repositories.repository("work/inner", &["b"]);

    assert_eq!(fixture.review().await, Review::Changes(Vec::new()));
}

#[tokio::test]
async fn a_submodule_with_a_new_commit_shows() {
    let repositories = Repositories::new("snapshot-gitlink");
    repositories.repository("library", &["a"]);
    repositories.repository("work", &[]);
    repositories.git(
        "work",
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            "../library",
            "library",
        ],
    );
    repositories.git("work", &["commit", "--quiet", "-m", "second commit"]);
    let fixture = Fixture::at(repositories, "work");
    fixture.keep().await;
    let before = fixture
        .repositories
        .git("work/library", &["rev-parse", "HEAD"]);
    fixture.repositories.git(
        "work/library",
        &["commit", "--quiet", "--allow-empty", "-m", "third commit"],
    );
    let after = fixture
        .repositories
        .git("work/library", &["rev-parse", "HEAD"]);

    assert_eq!(
        fixture.changed().await,
        [
            "Modified library".to_owned(),
            format!("  -1 Subproject commit {before}"),
            format!("  +1 Subproject commit {after}"),
        ]
    );
}

/// Two branches that changed `path` differently, and a merge of them that stopped there.
fn conflict(fixture: &Fixture, path: &str) {
    fixture.git(&["checkout", "--quiet", "-b", "topic"]);
    fixture.write(path, "theirs\n");
    fixture.git(&["commit", "--quiet", "-a", "-m", "theirs"]);
    fixture.git(&["checkout", "--quiet", "main"]);
    fixture.write(path, "ours\n");
    fixture.git(&["commit", "--quiet", "-a", "-m", "ours"]);
    let merge = std::process::Command::new("git")
        .args(["merge", "--quiet", "topic"])
        .env_clear()
        .envs(fixture.repositories.env())
        .current_dir(fixture.path(""))
        .output()
        .unwrap();
    assert!(!merge.status.success());
}

/// What a test does to the files.
type Change = fn(&Fixture);

#[tokio::test]
async fn a_merge_that_stopped_is_reviewed_as_the_files_are() {
    // What the conflicted file is made before the base, and what the review of its removal is.
    let cases: [(&str, Change, &[&str]); 4] = [
        ("kept", |_| {}, &["Deleted a"]),
        ("large", |f| f.write("a", "a".repeat(5_000_001)), &[]),
        ("removed", |f| f.remove("a"), &[]),
        (
            "pipe",
            |f| {
                f.remove("a");
                let made = std::process::Command::new("mkfifo")
                    .arg(f.path("a"))
                    .status();
                assert!(made.unwrap().success());
            },
            &[],
        ),
    ];
    for (name, make, removed) in cases {
        let fixture = Fixture::new(&format!("conflict-{name}"), &["a"]);
        conflict(&fixture, "a");
        make(&fixture);
        fixture.keep().await;
        assert_eq!(
            fixture.review().await,
            Review::Changes(Vec::new()),
            "{name}"
        );

        drop(fs::remove_file(fixture.path("a")));
        let changed = fixture.changed().await;
        let files: Vec<&str> = changed
            .iter()
            .filter(|line| !line.starts_with(' '))
            .map(String::as_str)
            .collect();
        assert_eq!(files, removed, "{name}");
    }
}

#[tokio::test]
async fn a_linked_worktree_has_its_own_files_and_index() {
    let repositories = Repositories::new("snapshot-linked");
    repositories.repository("work", &["a"]);
    repositories.git(
        "work",
        &["worktree", "add", "--quiet", "../linked", "-b", "topic"],
    );
    let fixture = Fixture::at(repositories, "linked");
    let linked = fixture.repositories.0.join("linked");
    fixture.keep().await;
    fs::write(linked.join("a"), "two\n").unwrap();
    fixture.write("a", "three\n");

    assert_eq!(
        fixture.changed().await,
        ["Modified a", "  -1 one", "  +1 two"]
    );
}

#[tokio::test]
async fn a_repository_without_a_commit_is_reviewed() {
    let repositories = Repositories::new("snapshot-empty");
    fs::create_dir(repositories.0.join("work")).unwrap();
    repositories.git("work", &["init", "--quiet"]);
    let fixture = Fixture::at(repositories, "work");
    fixture.keep().await;
    fixture.write("a", "one\n");

    assert_eq!(fixture.changed().await, ["Added a", "  +1 one"]);
}

#[tokio::test]
async fn a_session_below_the_root_reviews_the_repository() {
    let repositories = Repositories::new("snapshot-below");
    repositories.repository("work", &["a", "sub/b"]);
    let fixture = Fixture::at(repositories, "work/sub");
    fixture.keep().await;
    fixture.write("a", "two\n");
    fixture.write("sub/new", "new\n");

    assert_eq!(
        fixture.changed().await,
        [
            "Modified a",
            "  -1 one",
            "  +1 two",
            "Added sub/new",
            "  +1 new"
        ]
    );
}

#[tokio::test]
async fn a_bare_repository_and_a_directory_in_none_have_no_review() {
    let repositories = Repositories::new("snapshot-none");
    fs::create_dir(repositories.0.join("plain")).unwrap();
    repositories.git(".", &["init", "--quiet", "--bare", "bare"]);
    for directory in ["plain", "bare"] {
        let workspace = repositories.workspace(directory);
        let own = repositories.0.join("own");
        workspace.keep(&own).await;
        let review = workspace.review(&own).await.unwrap();
        assert_eq!(review, Review::NoRepository, "{directory}");
        assert!(!own.exists(), "{directory}");
    }
}

#[tokio::test]
async fn without_a_base_there_is_no_review_and_nothing_is_written() {
    let fixture = Fixture::new("no-base", &["a"]);
    assert_eq!(fixture.review().await, Review::NoBase);
    assert!(!fixture.own.exists());
}

#[tokio::test]
async fn a_base_that_cannot_be_taken_leaves_none() {
    let fixture = Fixture::new("broken", &["a"]);
    fixture.keep().await;
    fs::write(fixture.own.join("index"), "not an index").unwrap();
    fixture.keep().await;

    assert_eq!(fixture.review().await, Review::NoBase);
}

#[tokio::test]
async fn what_a_review_cannot_do_is_an_error() {
    let fixture = Fixture::new("error", &["a"]);
    fixture.keep().await;
    fs::write(fixture.own.join("index"), "not an index").unwrap();

    let error = fixture.workspace.review(&fixture.own).await.unwrap_err();
    assert!(matches!(error, ReviewError::Git(_)), "{error:?}");
}

/// Files and their bytes.
type Contents = Vec<(PathBuf, Vec<u8>)>;

/// What must stay the same in the user's repository: its index and when it was written, and its
/// objects.
fn untouched(fixture: &Fixture) -> (Vec<u8>, SystemTime, Contents) {
    fn files(directory: &Path, found: &mut Contents) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else {
                let content = fs::read(&path).unwrap();
                found.push((path, content));
            }
        }
    }
    let index = fixture.path(".git/index");
    let written = fs::metadata(&index).unwrap().modified().unwrap();
    let mut objects = Vec::new();
    files(&fixture.path(".git/objects"), &mut objects);
    objects.sort();
    (fs::read(index).unwrap(), written, objects)
}

#[tokio::test]
async fn the_repository_of_the_user_is_not_written() {
    let fixture = Fixture::new("untouched", &["a", "b"]);
    fixture.write("a", "staged\n");
    fixture.git(&["add", "a"]);
    fixture.write("b", "not staged\n");
    fixture.write("new", "untracked\n");
    let status = fixture.git(&["status", "--porcelain"]);
    let before = untouched(&fixture);

    fixture.keep().await;
    fixture.write("b", "changed after the base\n");
    assert_ne!(fixture.changed().await, Vec::<String>::new());
    fixture.write("b", "not staged\n");

    assert_eq!(untouched(&fixture), before);
    assert_eq!(fixture.git(&["status", "--porcelain"]), status);
}

#[tokio::test]
async fn another_process_gives_the_same_tree_and_is_not_stopped_by_a_lock() {
    let fixture = Fixture::new("again", &["a"]);
    fixture.write("new", "new\n");
    fixture.keep().await;
    let kept = fs::read_to_string(fixture.own.join("refs/fi/base")).unwrap();
    for lock in ["index.lock", "refs/fi/base.lock"] {
        fs::write(fixture.own.join(lock), "").unwrap();
    }

    let other = fixture.repositories.workspace("work");
    other.keep(&fixture.own).await;

    let again = fs::read_to_string(fixture.own.join("refs/fi/base")).unwrap();
    assert_eq!(again, kept);
}

#[tokio::test]
async fn the_snapshot_repository_among_the_files_is_not_one_of_them() {
    let fixture = Fixture::new("among", &["a"]);
    let own = fixture.path("data/snapshot");
    fixture.workspace.keep(&own).await;
    fixture.write("a", "two\n");

    let Review::Changes(files) = fixture.workspace.review(&own).await.unwrap() else {
        panic!("no changes");
    };
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, ["a"]);
}

#[tokio::test]
async fn lines_above_the_limit_are_not_shown() {
    for (lines, first_shown) in [(20_000, true), (20_001, false)] {
        let fixture = Fixture::new(&format!("limit-{lines}"), &[]);
        fixture.keep().await;
        fixture.write("a", numbered(1..=lines));
        fixture.write("b", "one\n");
        fixture.write("c", "");

        let Review::Changes(files) = fixture.review().await else {
            panic!("no changes");
        };
        let shown: Vec<Option<usize>> = files
            .iter()
            .map(|file| {
                let hunks = file.hunks.as_ref()?;
                Some(hunks.iter().map(|hunk| hunk.lines.len()).sum())
            })
            .collect();
        let first = first_shown.then_some(20_000);
        // An empty file has no line to leave out.
        assert_eq!(shown, [first, None, Some(0)], "{lines}");
        assert_eq!(files[2].kind, Kind::Added);
    }
}

#[tokio::test]
async fn once_a_repository_was_slow_there_is_no_review() {
    let fixture = Fixture::new("slow", &["a"]);
    fixture.workspace.slow.store(true, Ordering::Relaxed);
    fixture.keep().await;

    let error = fixture.workspace.review(&fixture.own).await.unwrap_err();
    assert!(matches!(error, ReviewError::Slow), "{error:?}");
    assert!(!fixture.own.exists());
}

#[tokio::test]
async fn a_snapshot_nobody_waits_for_stops_and_keeps_no_base() {
    let fixture = Fixture::new("late", &["a"]);
    let theirs = Repository::open(fixture.path("")).unwrap();
    let slow = AtomicBool::new(true);

    // Nothing changed: the tree is made, but it may be too late to be that of the prompt.
    base(&theirs, &fixture.own, &slow).unwrap();
    assert!(!fixture.own.join("refs/fi/base").exists());

    fixture.write("a", "two\n");
    let ours = open(&theirs, theirs.workdir().unwrap(), &fixture.own).unwrap();
    let error = tree(&ours, &slow).unwrap_err();
    assert!(matches!(error, ReviewError::Slow), "{error:?}");
}
