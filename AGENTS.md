# fi

A minimal coding agent in Rust. Read [ARCHITECTURE.md](ARCHITECTURE.md) before changing code, and [docs/THINKING.md](docs/THINKING.md) before reversing a decision: it holds the measurements and the rejected options.

`plan/` is local and git-ignored. When it exists, read the folder of the step you are working on.

## Commands

- `just test-changed` tests the crates with uncommitted changes, and those that use them. Run it while you work.
- `just check` lints everything and tests what the branch changed since `origin/main`. Run it before you say a change is done. CI runs every test.
- `just clippy` prints one line per problem. For the full diagnostic, run `cargo clippy --workspace --all-targets`.
- `ast-grep run -l rust -p '<pattern>'` finds code by structure, for example `'$A.unwrap()'`. Use it when a text search matches too much.

## Rules

- Prefer deleting code to adding it. Add a type, trait, crate or option only when something in the same change uses it.
- `fi-core` names no provider, database or shell.
- Never change a stored entry. A later change is a new entry.
- Suppress a lint only with `#[expect(lint, reason = "…")]`, on the smallest item. Do not edit the lint tables to make code pass.
- State each fact once and link to it elsewhere. When a change makes ARCHITECTURE.md wrong, fix it in the same change.
- Commit subjects follow Conventional Commits: `type(scope): description`, scope optional.

## Rust rules no lint checks

- Each module has its own `thiserror` enum, one variant per failure, carrying what the reader needs, such as the path or the command. No `anyhow`. `Box<dyn Error>` only where a library's API requires it, or as the source of an error that several libraries can cause, as in `fi-store`.
- Annotate a `let` when its type is not visible on the right-hand side.
- Match on the value and borrow explicitly: `match *entry { Entry::User(ref content) => … }`.
- A type or function has at most one lifetime parameter. When that is not enough, own the data.
