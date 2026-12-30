// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process,
    time::{Duration, Instant},
};

use fi_store::{Commit, Places};

use super::{Workspace, languages, main_directory, remote, remote_of};

/// A directory with its symbolic links resolved, as git gives paths, removed when dropped.
pub(crate) struct Repositories(pub(crate) PathBuf);

impl Repositories {
    pub(crate) fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("fi-git-{}-{name}", process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }

    /// Variables with which git reads no configuration of the user's.
    pub(crate) fn env(&self) -> Vec<(String, String)> {
        let home = self.0.to_str().unwrap();
        [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", home),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_AUTHOR_NAME", "fi"),
            ("GIT_AUTHOR_EMAIL", "fi@example.com"),
            ("GIT_COMMITTER_NAME", "fi"),
            ("GIT_COMMITTER_EMAIL", "fi@example.com"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec()
    }

    /// The workspace of `directory`, a path in it.
    pub(crate) fn workspace(&self, directory: &str) -> Workspace {
        Workspace::new(&self.0.join(directory), self.env())
    }

    /// Runs git in `directory`, a path in it, and returns what it prints without the last line end.
    pub(crate) fn git(&self, directory: &str, arguments: &[&str]) -> String {
        let output = process::Command::new("git")
            .args(arguments)
            .env_clear()
            .envs(self.env())
            .current_dir(self.0.join(directory))
            .output()
            .unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    /// A repository at `directory` with one commit of `files`.
    pub(crate) fn repository(&self, directory: &str, files: &[&str]) {
        fs::create_dir_all(self.0.join(directory)).unwrap();
        self.git(directory, &["init", "--quiet", "--initial-branch=main"]);
        for file in files {
            let path = self.0.join(directory).join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "one\n").unwrap();
        }
        self.git(directory, &["add", "."]);
        self.git(
            directory,
            &["commit", "--quiet", "--allow-empty", "-m", "first commit"],
        );
    }

    /// The places of a repository whose main directory is `directory` and that has no remote.
    fn local(&self, directory: &str) -> Places {
        let directory = self.0.join(directory).to_str().unwrap().to_owned();
        Places {
            directory: Some(directory),
            remote: None,
        }
    }

    /// What `directory` has checked out, on `branch`.
    fn checked_out(&self, directory: &str, branch: Option<&str>, dirty: bool) -> Commit {
        Commit {
            hash: self.git(directory, &["rev-parse", "HEAD"]),
            subject: "first commit".to_owned(),
            branch: branch.map(str::to_owned),
            dirty,
        }
    }
}

impl Drop for Repositories {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

#[tokio::test]
async fn a_repository_and_its_worktrees_have_one_directory() {
    let scratch = Repositories::new("worktree");
    scratch.repository("app", &["src/lib.rs"]);
    scratch.git(
        "app",
        &["worktree", "add", "--quiet", "../tree", "-b", "topic"],
    );

    for directory in ["app", "app/src", "tree"] {
        let places = scratch.workspace(directory).places().await;
        assert_eq!(places, scratch.local("app"), "{directory}");
    }
    let tree = scratch.workspace("tree");
    let checked_out = scratch.checked_out("tree", Some("topic"), false);
    assert_eq!(tree.commit().await, Some(checked_out.clone()));
    // A file git does not track changes nothing.
    fs::write(scratch.0.join("tree/new"), "new\n").unwrap();
    assert_eq!(tree.commit().await, Some(checked_out));
    fs::write(scratch.0.join("tree/src/lib.rs"), "two\n").unwrap();
    assert_eq!(
        tree.commit().await,
        Some(scratch.checked_out("tree", Some("topic"), true))
    );
    // Nothing was staged.
    scratch.git("tree", &["diff", "--cached", "--quiet"]);

    scratch.git("app", &["checkout", "--quiet", "--detach"]);
    assert_eq!(
        scratch.workspace("app").commit().await,
        Some(scratch.checked_out("app", None, false))
    );
}

#[tokio::test]
async fn a_submodule_and_its_worktrees_have_their_own_directory() {
    let scratch = Repositories::new("submodule");
    scratch.repository("library", &["a"]);
    scratch.repository("app", &["b"]);
    let add = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "--quiet",
    ];
    scratch.git("app", &[&add[..], &["../library", "library"]].concat());
    scratch.git("app", &["commit", "--quiet", "-m", "second commit"]);
    scratch.git(
        "app/library",
        &["worktree", "add", "--quiet", "../../tree", "-b", "topic"],
    );

    for directory in ["app/library", "tree"] {
        let places = scratch.workspace(directory).places().await;
        assert_eq!(
            places,
            scratch.local("app/.git/modules/library"),
            "{directory}"
        );
    }
    // Only a tracked file of the submodule makes the one that holds it dirty.
    let app = scratch.workspace("app");
    fs::write(scratch.0.join("app/library/new"), "new\n").unwrap();
    assert!(!app.commit().await.unwrap().dirty);
    fs::write(scratch.0.join("app/library/a"), "two\n").unwrap();
    assert!(app.commit().await.unwrap().dirty);
}

#[tokio::test]
async fn a_separate_git_directory_is_that_of_every_worktree() {
    let scratch = Repositories::new("separate");
    scratch.repository("app", &["a"]);
    // Moves the git directory of an existing repository.
    scratch.git("app", &["init", "--quiet", "--separate-git-dir=../store"]);
    scratch.git(
        "app",
        &["worktree", "add", "--quiet", "../tree", "-b", "topic"],
    );

    for directory in ["app", "tree"] {
        let places = scratch.workspace(directory).places().await;
        assert_eq!(places, scratch.local("store"), "{directory}");
    }
}

#[tokio::test]
async fn a_bare_repository_is_its_own_directory() {
    let scratch = Repositories::new("bare");
    scratch.repository("source", &["a"]);
    scratch.git("", &["clone", "--quiet", "--bare", "source", "app.git"]);
    scratch.git(
        "",
        &["clone", "--quiet", "--bare", "source", "layout/.bare"],
    );
    scratch.git(
        "layout/.bare",
        &["worktree", "add", "--quiet", "../main", "main"],
    );

    let bare = scratch.workspace("app.git");
    assert_eq!(bare.places().await, scratch.local("app.git"));
    // There is no work tree to be clean or dirty.
    assert_eq!(bare.commit().await, None);
    assert_eq!(
        scratch.workspace("layout/main").places().await,
        scratch.local("layout/.bare")
    );
}

#[tokio::test]
async fn without_a_repository_or_a_commit_there_is_less_to_say() {
    let scratch = Repositories::new("none");
    fs::create_dir(scratch.0.join("plain")).unwrap();
    let plain = scratch.workspace("plain");
    assert_eq!(plain.places().await, Places::default());
    assert_eq!(plain.commit().await, None);
    assert_eq!(plain.languages().await, [""; 0]);

    scratch.git("", &["init", "--quiet", "new"]);
    let new = scratch.workspace("new");
    assert_eq!(new.places().await, scratch.local("new"));
    assert_eq!(new.commit().await, None);

    // No git at all.
    let path = [("PATH".to_owned(), "/nonexistent".to_owned())];
    let without = Workspace::new(&scratch.0.join("new"), path);
    assert_eq!(without.places().await, Places::default());
}

#[tokio::test]
async fn the_remote_is_that_of_origin_without_its_password() {
    let scratch = Repositories::new("remote");
    scratch.repository("app", &[]);
    let url = "https://someone:secret@Example.com/owner/app.git";
    scratch.git(
        "app",
        &["remote", "add", "other", "git@example.com:no/no.git"],
    );
    let app = scratch.workspace("app");
    assert_eq!(app.places().await, scratch.local("app"));
    scratch.git("app", &["remote", "add", "origin", url]);
    let places = app.places().await;
    assert_eq!(places.remote.as_deref(), Some("example.com/owner/app"));
}

#[tokio::test]
async fn the_languages_are_those_of_all_the_tracked_files() {
    let scratch = Repositories::new("languages");
    scratch.repository("app", &["src/a.rs", "src/b.rs", "c.py", "d.md"]);
    fs::write(scratch.0.join("app/e.go"), "").unwrap();
    // From a directory of it, too.
    let src = scratch.workspace("app/src");
    assert_eq!(src.languages().await, ["rust", "python"]);
}

#[test]
fn a_workspace_shows_its_directory_and_no_variable() {
    let env = [("TOKEN".to_owned(), "secret".to_owned())];
    let shown = format!("{:?}", Workspace::new(Path::new("/work"), env));
    assert_eq!(shown, r#"Workspace { directory: "/work", .. }"#);
}

#[test]
fn every_form_of_a_remote_gives_host_and_path() {
    for url in [
        "git@host:a/b.git",
        "host:a/b",
        "host:/a/b/",
        "ssh://git@host:22/a/b.git",
        "ssh://host/a/b",
        "git+ssh://git@HOST/a/b.git/",
        "https://user@host/a/b",
        "https://user:se@cret@host:8443/a/b.git",
        "https://host/a/b?token=secret",
        "https://host/a/b#secret",
    ] {
        assert_eq!(remote(url).as_deref(), Some("host/a/b"), "{url}");
    }
    assert_eq!(remote("ssh://git@[::1]:22/a").as_deref(), Some("[::1]/a"));
    assert_eq!(remote("http://[::1]/a").as_deref(), Some("[::1]/a"));
}

#[test]
fn a_written_remote_is_a_url_or_host_and_path() {
    for written in [
        "host/a/b",
        "host/a/b.git",
        "git@host:a/b.git",
        "https://host/a/b",
    ] {
        assert_eq!(remote_of(written).as_deref(), Some("host/a/b"), "{written}");
    }
    for written in ["", "/srv/a/b", "./a/b", "../a/b", "host", "file:///srv/a"] {
        assert_eq!(remote_of(written), None, "{written}");
    }
}

#[test]
fn what_is_no_remote_is_left_out() {
    for url in [
        "",
        "/srv/app.git",
        "../app",
        "./a:b",
        "file:///srv/app.git",
        "file://host/srv/app.git",
        "ext::sh -c 'echo secret'",
        "odd scheme://host/a",
        "https://host",
        "https://host/",
        "https://:22/a",
        "https://host:secret/a",
        "https://user:pa/ss@host/a",
        "user:pa/ss@host/a",
        "host:",
    ] {
        assert_eq!(remote(url), None, "{url}");
    }
}

#[test]
fn the_main_directory_is_the_one_that_holds_dot_git() {
    for (common, main) in [
        ("/a/.git", "/a"),
        ("/a/b.git", "/a/b.git"),
        ("/a/.git/modules/b", "/a/.git/modules/b"),
        ("/a/.bare", "/a/.bare"),
    ] {
        assert_eq!(main_directory(common).as_deref(), Some(main), "{common}");
    }
    // What a git that does not know `--path-format` prints.
    assert_eq!(main_directory("--path-format=absolute\n.git"), None);
}

#[test]
fn a_project_has_the_three_languages_of_most_files() {
    let files = b"a.sh\0b.bash\0c.rs\0d.ts\0e.tsx\0f.c\0g.h\0.rs\0Makefile\0h.txt\0\xff.c\0";
    assert_eq!(languages(files), ["c", "shell", "typescript"]);
    assert_eq!(languages(b"z.zig\0a.cs\0"), ["csharp", "zig"]);
    let all = [
        "c", "h", "cc", "cpp", "cxx", "hh", "hpp", "cs", "go", "java", "cjs", "js", "jsx", "mjs",
        "kt", "kts", "lua", "nu", "php", "py", "rb", "rs", "bash", "sh", "swift", "ts", "tsx",
        "zig",
    ];
    let names: Vec<&str> = all
        .iter()
        .flat_map(|extension| languages(format!("a.{extension}\0").as_bytes()))
        .collect();
    assert_eq!(
        names,
        [
            "c",
            "c",
            "cpp",
            "cpp",
            "cpp",
            "cpp",
            "cpp",
            "csharp",
            "go",
            "java",
            "javascript",
            "javascript",
            "javascript",
            "javascript",
            "kotlin",
            "kotlin",
            "lua",
            "nushell",
            "php",
            "python",
            "ruby",
            "rust",
            "shell",
            "shell",
            "swift",
            "typescript",
            "typescript",
            "zig",
        ]
    );
}

#[tokio::test]
async fn a_git_that_hangs_is_asked_once() {
    let scratch = Repositories::new("hangs");
    let workspace = hanging(&scratch.0);
    let shared = workspace.clone();
    let started = Instant::now();
    assert_eq!(workspace.places().await, Places::default());
    assert!(started.elapsed() >= super::PATIENCE);
    assert_eq!(shared.languages().await, [""; 0]);
    assert_eq!(shared.commit().await, None);
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(asked(&scratch.0), 1);
}

/// A workspace in `directory` whose git answers only after half a minute.
pub(crate) fn hanging(directory: &Path) -> Workspace {
    let git = directory.join("git");
    let script = "#!/bin/sh\necho asked >> asked\nexec /bin/sleep 30\n";
    fs::write(directory.join("git.new"), script).unwrap();
    // Written by another program, so that no test that starts one holds it open for writing.
    let installed = process::Command::new("install")
        .args(["-m", "755"])
        .arg(directory.join("git.new"))
        .arg(&git)
        .status()
        .unwrap();
    assert!(installed.success());
    let path = directory.to_str().unwrap().to_owned();
    Workspace::new(directory, [("PATH".to_owned(), path)])
}

/// How often the git of [`hanging`] was started.
pub(crate) fn asked(directory: &Path) -> usize {
    let asked = fs::read_to_string(directory.join("asked")).unwrap();
    asked.lines().count()
}
