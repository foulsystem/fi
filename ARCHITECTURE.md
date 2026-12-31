# fi

A minimal coding agent: a loop, four tools, Nushell built in as the shell, SQLite as the default memory, Claude as the first provider.

Status: steps 1 to 9 of the build order are in place, and the six parts of step 10: messages while fi works with the thinking of the model, the UI, what makes it better every day (the user's commands in the shell, folded turns, the cache in the footer, the menu of commands and file names), the tree of a session with the lists of sessions and models, the review of what changed in the files, and the side question, what fills the context and the tables. All of [Storage](#storage) is in place, with `fi import` for pi's sessions and `fi search`. The live checks of steps 2 and 3 passed on 2026-12-27, those of steps 4 to 8 on 2026-12-28. Read [docs/THINKING.md](docs/THINKING.md) before reversing a decision here: it holds the measurements and the options already rejected.

## Shape

One binary, no required runtime dependency, built from a workspace of small crates. Libraries are in `crates/`, programs in `apps/`, and each folder has the name of its package: `crates/fi-core`, `apps/fi`.

| Crate | Owns | Uses from fi | Main external dependencies |
|---|---|---|---|
| `fi-core` | entries, the loop, the `Provider`, `Tools` and `Journal` traits | nothing | `serde`, `serde_json`, `tokio` (`sync`, `macros`) |
| `fi-anthropic` | the Messages API, `fi login`, everything specific to Claude | `fi-core` | `anthropic` |
| `fi-store` | projects, sessions, entries, and what they cost, in SQLite | `fi-core` | `diesel` |
| `fi-nu` | the embedded Nushell engine: run, cancel, NUON | nothing | `nu-*` |
| `fi-tools` | `read`, `edit`, `write`, and which lines of a file the model has seen | nothing | `similar`, `tempfile`, `base64`, `imagesize` |
| `fi-extension` | the [hooks and tools](#extensions) of an extension, and fi's own extensions, one module each; the first is `rtk` | `fi-core` | `tokio` (`process`) |
| `fi-compaction` | the compacted view, one module per algorithm | nothing | none |
| `fi-runtime` | a working session: system prompt, built-in tools, `recall`, when to compact | all above except `fi-anthropic` | `git2`, `globset`, `ignore`, `serde-saphyr` |
| `fi-subagents` | [sessions that work for another one](#subagents): the tool `delegate`, and what runs them | `fi-core`, `fi-extension`, `fi-runtime`, `fi-store` | none |
| `fi-pi` | pi's session files, read as fi's entries and requests | `fi-core` | `serde`, `serde_json` |
| `fi-tui` | the [terminal UI](#terminal-ui): drawing, keys, scrolling, selection | `fi-core` | `ratatui`, `ratatui-textarea`, `pulldown-cmark` |
| `fi` | the binary: arguments, paths, choice of provider, printing | `fi-core`, `fi-store`, `fi-extension`, `fi-runtime`, `fi-anthropic`, `fi-pi`, `fi-tui`, and `fi-subagents` with the feature `subagents` | `clap`, `toml`, `tempfile` |

Later: `fi-mcp` (MCP servers), `fi-acp` (editors, through the Agent Client Protocol) and `fi-piext` (pi extensions).

```text
fi ─┬─ fi-tui ──────────────────┐
    ├─ fi-anthropic ────────────┤
    ├─ fi-pi ───────────────────┤
    └─ fi-runtime ─┬─ fi-store ─┴─ fi-core
                   ├─ fi-nu
                   ├─ fi-tools
                   ├─ fi-extension
                   └─ fi-compaction
```

Rules:

- `fi-core` names no provider, database or shell.
- Crates below `fi-runtime` do not depend on each other, only on `fi-core`. `fi-runtime` joins them. `fi-subagents` is above `fi-runtime`, and only `fi` uses it.
- `fi-runtime` is generic over `Provider`, so it works without Claude. Extra tools (web, MCP, pi) come from [extensions](#extensions), so it does not know their source either.
- Only `fi`, `fi-acp` and `fi-tui` write to stdout or stderr. Only `fi` reads arguments, environment variables and configuration, or chooses paths.
- A session has its own working directory, passed in. No crate reads or changes the directory of the process, because `fi acp` runs several sessions at once.
- Every crate may emit `tracing` and `metrics`. Only `fi` decides where they go.
- `deny.toml` allows `anthropic` only under `fi-anthropic`, `nu-command` only under `fi-nu`, `rmcp` only under `fi-mcp`, `agent-client-protocol` only under `fi-acp`, and `ratatui` only under `fi-tui`.
- A new crate needs a use on its own, or a heavy dependency to contain. Otherwise it is a module.
- `fi-extension` takes what fi works without and a setting turns off. `fi-runtime` calls the hooks and names no extension; only `fi` knows which ones there are. Extensions written by others are for `fi-piext` and `fi-mcp`.

Dependencies:

- `anthropic`: official SDK ([source](https://github.com/anthropics/anthropic-sdk-rust)), pinned to `=0.5.0` because pre-1.0 minors can break. `default-features = false` with `rustls`, which leaves out Managed Agents.
- `nu-cmd-lang`, `nu-command`, `nu-engine`, `nu-parser`, `nu-protocol`, `nuon`: all pinned to the same `=0.118.0`, without default features. Turn `os` on again in every crate that has it, or the build fails; add `sqlite` to `nu-command`.
- `diesel` 2.4 for the store, because [PostgreSQL will come](docs/THINKING.md#diesel). It shares SQLite, `libsqlite3-sys` 0.40, bundled, with the `rusqlite` of `nu-command`: Cargo refuses two versions that link SQLite, so an update of Nushell may have to wait for Diesel.
- `tokio`, `serde`, `serde_json`, `thiserror`, `rustix` (`kill_process_group`).
- `sha2`, `base64`, `url`, `hyper`: for the login, all already in the tree. `getrandom`: the only new one, small.
- `rmcp`: the official MCP SDK ([source](https://github.com/modelcontextprotocol/rust-sdk)), pinned to `=3.17.0`, client features only. It shares `reqwest` with `anthropic`.
- `agent-client-protocol`: the official ACP SDK ([source](https://github.com/agentclientprotocol/rust-sdk)), pinned to `=5.10.0`, with the `stdio` feature.
- `tracing`, `tracing-subscriber`, `tracing-appender`, `metrics` 0.25, `metrics-util` 0.21 (`debugging`): see [Observability](#observability).
- `clap` (`derive`) and `toml`, in `fi` only.

Targets: `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `aarch64-apple-darwin`. Linux binaries are static and position-independent, and [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) links them with zig, from any host. All use mimalloc. In CI each target builds on a runner of its own architecture, which can start the binary. No Windows.

## Rust rules

The lints below are errors. Suppress one only with `#[expect(lint, reason = "…")]` on the smallest item.

| Rule | Enforced by |
|---|---|
| No wildcard imports | `wildcard_imports`, `enum_glob_use` |
| No implicit dereference in patterns: `match *entry { Entry::User(ref text) => … }` | `pattern_type_mismatch` |
| No `Deref` on our own types: give a newtype a named accessor | `disallowed_types` |
| No panics | `unwrap_used`, `expect_used`, `panic`, `unreachable`, `indexing_slicing`, `string_slice` |
| Errors are typed and never dropped | `map_err_ignore`, `unused_result_ok`, `let_underscore_must_use` |
| Types are explicit | `let_underscore_untyped`, `default_numeric_fallback`, `as_conversions`, `wildcard_enum_match_arm` |
| Simple lifetimes only | `single_use_lifetimes`, `redundant_lifetimes`, `unused_lifetimes`, `mem_forget`, `disallowed_methods` on `leak`, and `just lifetimes` |
| No `unsafe` | `unsafe_code = "forbid"` |
| No unused dependency | Cargo's own `unused_dependencies` and `unused_workspace_dependencies` |

`clippy::pedantic` is on as well. Tests may use `unwrap`, `expect` and `panic!`.

The rules that no lint can check are in [AGENTS.md](AGENTS.md).

`just lifetimes` is a `grep` that rejects `'b: 'a` and `for<'a>`, which no lint covers.

## Commands and CI

The `justfile` is the only entry point, for people, agents and CI:

```just
check: fmt-check clippy lifetimes test-branch deny
ci: fmt-check clippy lifetimes test deny vet
```

Options live in the file of the tool that reads them, not in the recipes: `cargo lint` and `cargo tests`, the aliases that `just clippy` and `just test` run, and the flags for musl in `.cargo/config.toml`; build profiles in `Cargo.toml`; those of the tests in `.config/nextest.toml`, and of the mutants in `.cargo/mutants.toml`.

**Tests** run under [nextest](https://nexte.st), and by default only those a change can break:

| Recipe | Tests of |
|---|---|
| `just test-changed` | the crates with uncommitted changes |
| `just test-branch`, so `just check` | the crates changed since the branch left `origin/main`, uncommitted changes included |
| `just test`, so `just ci` | every crate |

The first two add the crates that use the changed ones, directly or not. A change of `Cargo.toml`, `Cargo.lock`, the toolchain or the settings of Cargo and nextest counts for every crate. A folder has the name of its package, so the path of a file is enough. CI tests every crate: on `main` nothing differs from `origin/main`.

`just clippy` prints one line per problem, without notes or suggestions. When a line is not enough, run `cargo clippy --workspace --all-targets`.

CI calls the reusable workflows of `foulsystem/.github`, as foulwaf does, and follows its hardening rules: `permissions: {}` by default, actions pinned by SHA, blocked egress, no persisted credentials, a timeout on every job.

| Workflow | When it is added |
|---|---|
| `ci.yml`: `rust-ci.yml` with `just ci`, `just cov`, `just msrv`, plus `just test` on macOS; one `required` job | first crate |
| `just musl` in `ci.yml` | first binary, in step 2 |
| `commit-check`, `lint-workflows`, `betterleaks`, `renovate-config`, `dependency-review` | first crate |
| `advisories.yml`: `cargo deny check advisories`, daily and when `Cargo.lock` changes | first crate |
| `release.yml`: `release-rust.yml` on a `v*` tag, all three targets | first release |
| `mutants`, `careful`, `deep`, `fuzz`, `gungraun`, `rapx`: see [Slow checks](#slow-checks) | step 4 |
| `scorecard`, `security-insights`, `trivy-fs`, `betterleaks-github`, `alert` | step 4 |

macOS needs its own test job because process groups and signals differ there, and `rust-ci.yml` runs only on Linux.

A pull request that changes only documentation builds and tests nothing: `.github/changes-rust.sh` reads the changed paths, and `ci.yml` and `careful.yml` skip their jobs. Everything under `apps/` and `crates/` counts as code, since fi compiles its prompt and its guide, which are Markdown.

### Slow checks

Ported from foulwaf. They need tools that `just check` does not, so CI runs them.

| Recipe | Finds | When |
|---|---|---|
| `just mutants-diff` | code that no test would miss | pull requests; the whole tree every week |
| `just careful` | memory errors, under AddressSanitizer, in Nushell and SQLite too | pull requests that change Rust |
| `just properties` | rare inputs, with more cases | pull requests and every night |
| `just fuzz` | inputs nobody wrote, for the entries and for the commands rtk may see | every night |
| `just valgrind` | memory errors in SQLite, through the tests of `fi-store` | every night |
| `just gungraun-diff` | slower code | pushes to `main` that change what it measures |
| `just rapx` | double frees, by static analysis; mostly false alarms on async code | every week |

After a change of `Cargo.lock`, `just vet-exempt` records the crates that nobody has audited.

### Tests and benchmarks

**Property tests** use `proptest`, for functions whose rule holds for any input: which commands rtk may see, the output limit, `edit`, the lines already shown. They run in `just check`.

**Benchmarks** use `gungraun`, which counts instructions and allocations, so results do not depend on the machine's load. It needs Valgrind, which this Mac lacks, so `just gungraun` runs it in a container, as foulwaf does. It covers only what fi computes itself: the compaction view, building the context from SQLite, NUON output, and a `read` of a file already shown.

## Configuration

`~/.config/fi/config.toml`, or under `$XDG_CONFIG_HOME`. The path is the same on macOS. Every key is optional; these are the defaults:

```toml
model = "claude-opus-5-6"
effort = "medium"
max_turns = 200              # per prompt; `fi -c` continues

[web]
model = "claude-haiku-5-5"   # runs web_search and web_fetch

[compaction]
method = "vcc"               # or "provider"
limit = 150000               # tokens
idle_limit = 75000           # tokens, for a model whose cache is cold

[read]
skip_shown = true            # leave out the lines the model has already seen

[anthropic]
cache = "5m"                 # or "1h". Without it, 5m in the UI and 1h with one prompt per process

[log]
level = "info"
```

An unknown key is an error that names it, so a typo cannot pass silently. A key exists from the step that uses it: until then it is unknown too. MCP servers have their own file, [`mcp.toml`](#mcp), and so does each extension: `extensions/<name>.toml`, where `enabled = false` turns it off. [Subagents](#subagents) are off until `enabled = true`.

**Trust.** From a project, fi takes `AGENTS.md` or `CLAUDE.md`, skills, `.fi/SYSTEM.md` and `.fi/APPEND_SYSTEM.md`, and only if the user trusts it. From any other project it takes nothing. The user's own files need no trust.

The decisions are in `~/.config/fi/trust.json`, in the format of pi's file, which can be copied as it is:

```json
{
  "~/src/github.com/spnngl": true,
  "~/src/github.com/spnngl/untrusted-fork": false,
  "~/worktrees/*/fi": true
}
```

- An entry covers everything below it, and the nearest one wins. At the same directory, a plain path wins over wildcards, and `false` over `true`.
- An entry is absolute or starts with `~/`. It may hold wildcards: `*` and `?` within one name, `**` for any number of directories, `{a,b}` and `[ab]`; `\` makes the next one plain. Entries are not regular expressions: `.` is in most paths, and a missing `^` would trust more than was meant.
- Real paths are compared, so a link cannot get around the file.

When a new session starts in a project that has something to take and no decision, fi asks: always, always for the parent directory too, this time, or never. All but "this time" are saved. Without a terminal it does not ask: it takes nothing, and says on stderr what it left out. After a `false`, it says nothing.

fi never reads `config.toml`, `mcp.toml`, `trust.json` or extensions from a project, trusted or not, because they could start commands or change where requests go. Text can still mislead the model, and only isolation protects from that.

### System prompt

Built once, when a session starts, then [stored](#append-only):

1. The first of these that exists and is not blank: the nearest `.fi/SYSTEM.md` from the working directory up to the root of the repository, if [trusted](#configuration); `~/.config/fi/SYSTEM.md`; fi's own prompt. A `SYSTEM.md` replaces all of fi's prompt, but nothing below.
2. `APPEND_SYSTEM.md`, looked for in the same places. Only the nearest is taken, as in pi.
3. The instructions: those of `~/.config/fi/`, then, if trusted, those of each directory from the root of the repository down to the working directory. In each, `AGENTS.md`, or `CLAUDE.md` when there is none.
4. In a trusted repository, the paths of those below the working directory, without what git ignores: the 100 nearest. The model reads them before it works there.
5. The [skills](#skills), when there are any.
6. The working directory.

### Skills

A skill is a directory with a `SKILL.md`, in the [Agent Skills format](https://agentskills.io/specification). The prompt lists the name, the description and the path of each. The model opens the file with `read` when a task matches, so a skill costs one line until then.

The places, in order:

1. `~/.config/fi/skills/`
2. `~/.agents/skills/`
3. `.agents/skills/` in each directory from the root of the repository down to the working directory, if trusted

- The first skill of a name wins, so a project cannot replace one of the user's.
- They are found up to 8 levels down, through links too, so a whole collection can be linked. Nothing is looked for below a skill, in `node_modules`, or in names that start with `.`.
- `disable-model-invocation: true` hides a skill from the model.
- A link of a project that leads to what is not trusted is not followed: it could lead to a whole disk.
- A broken `SKILL.md` is left out and reported on stderr. It never stops a session.

## Files

| Path | Holds |
|---|---|
| `~/.config/fi/` | `config.toml`, `trust.json`, `mcp.toml`, `SYSTEM.md`, `APPEND_SYSTEM.md`, `AGENTS.md`, `skills/`, and `extensions/<name>.toml` |
| `~/.local/share/fi/` | `fi.db`, `auth.json`, MCP tokens |
| `~/.local/share/fi/sessions/<id>/` | `lock`, `snapshot/` for the review, and one file per tool call with its full output |
| `~/.local/state/fi/log/` | logs |

The `XDG_*` variables move them. fi creates its data and state directories with mode 0700, because the database and the saved outputs hold whatever the commands printed. It warns when other users can read an `mcp.toml` that has an `env` table.

**One process per session.** A prompt holds an exclusive lock on `lock` (`std::fs::File::try_lock`) from before it reads the context until its last append. A second process fails at once with `session 42 is in use`. The system releases the lock when a process dies, so `kill -9` leaves nothing to clean up. Reading with `fi entries` takes no lock, so that `recall` can run inside a prompt.

**Deletion.** `fi rm <id>` takes the lock, and those of its children, then deletes each child, directory first, so that its row is there to find it again, and the session itself, directory last. An interrupted deletion can therefore be run again. Nothing else deletes outputs, since stored entries name those files.

**API keys stay out of commands.** `fi` removes `ANTHROPIC_API_KEY` and `ANTHROPIC_AUTH_TOKEN` from the environment it gives to Nushell, MCP servers and extensions. This prevents accidents, such as a command that prints its environment. It does not stop a hostile command, which runs as the user and can read `auth.json`.

## Observability

Everything goes to one JSON Lines file per day (UTC), `~/.local/state/fi/log/`, kept for 14 days. Several fi processes share it. Nushell reads it as a table with `open --raw <file> | from json --objects`.

**Spans**, through `tracing`: `prompt` > `turn` or `tool`, plus `compaction`, `mcp_connect` and `login_refresh`. Each is written once, when it ends, with its duration and fields, and names the spans around it. A `prompt` has the number of its session. A `turn` has the model, stop reason and token counts; a `tool` has its name, whether it failed, and its output size. `fi-anthropic` adds a line with Anthropic's request id, inside the `turn`.

**Metrics**, through `metrics`:

| Metric | Labels |
|---|---|
| `fi_tokens_total` | `model`, `kind` (`input`, `output`, `cache_read`, `cache_write`), `purpose` (`turn`, `btw`, `refresh`, `web`, `compaction`) |
| `fi_turn_seconds`, `fi_first_token_seconds` | `model` |
| `fi_tool_seconds`, `fi_tool_output_bytes` | `tool` |
| `fi_tool_calls_total` | `tool`, `failed` |
| `fi_compactions_total` | `method` |

Label values come from a fixed set, never from a message or from the model: a call to a tool that does not exist counts as `tool = "unknown"`.

After each prompt, `fi` writes the metrics that changed to the same file, one line each, and resets them. A line is therefore the change since the previous one, and they can be summed across processes.

**Never logged, at any level:** prompts, responses, tool input and output, headers, credentials. `fi-store` logs the number and kind of each entry it stores instead, and the text is in the session.

`FI_LOG` overrides `log.level` for one run. Both are a level, for fi's own crates only. Other crates always log from `warn`: at `trace`, Nushell's parser logs the commands it reads.

## Loop

`fi-core` holds the loop and the three traits it needs:

```rust
pub trait Provider {
    type Error: std::error::Error + Send + Sync + 'static;
    /// Names the format of `native`. Only the same id gets it back.
    fn id(&self) -> ProviderId;
    fn model(&self) -> &str;
    fn turn(&self, request: Request<'_>, events: &Events)
        -> impl Future<Output = Result<Turn, Self::Error>> + Send;
}

pub trait Tools {
    fn specs(&self) -> &[ToolSpec];
    fn run(&self, call: &Call, cancel: &Cancel) -> impl Future<Output = ToolOutput> + Send;
    /// Learns what is stored for a call. Does nothing by default.
    fn seen(&self, call: &Call, output: &ToolOutput) {}
}

pub trait Journal {
    type Error: std::error::Error + Send + Sync + 'static;
    fn context(&self) -> Result<Vec<Entry>, Self::Error>;
    fn append(&mut self, entry: &Entry) -> Result<(), Self::Error>;
}

pub enum Outcome { Done, Length, Refusal, Cancelled, ContextFull, MaxTurns, Waiting }
```

```text
loop:
  turn = provider.turn(journal.context())      # text goes out as events
  append Assistant(turn)
  match turn.stop:
    Tools -> run the calls in order, append Results;
             a message waits: return Waiting;
             no turns left: return MaxTurns; context over the limit: return ContextFull
    Pause -> continue the loop
    Done | Length | Refusal -> return it
```

`fi-runtime` appends the `User` entry and starts the loop. On `ContextFull` it appends a `Compaction` and starts the loop again, so the core knows nothing about compaction methods. The turns left carry over, so compaction does not reset `max_turns`.

**Messages while it works.** The user can send a message at any time, for now or for the end:

- **Now:** after the results of the current response. The loop returns `Waiting`, and `fi-runtime` starts it again with the message. A call that runs is not stopped.
- **For the end:** once the model is done.

Each message is its own `User` entry, since a compaction keeps the first text of an entry only. A context over the limit is compacted before them, and `max_turns` starts again. After a cancel, an error or any other outcome, the messages that still wait go back to the user.

The [reports](#subagents) of children wait in a list of their own, so they never go back to the user as if they had written them. Those that wait together go in one request, each as its own entry. They do not start `max_turns` again: else a session that only delegates would never end.

Every append is one transaction, made before the next side effect.

- **Cancelled while streaming:** drop the partial turn. Nothing was stored.
- **Cancelled during tools:** store results for every call, with `cancelled by user` for those that did not finish.
- **Cut off by the output limit:** its calls are not run, and get `not run: the response was cut off`.
- **Killed during tools:** on resume, an `Assistant` entry with unanswered calls gets `interrupted, outcome unknown` results. The API rejects a call without a result.

## Append-only

This is the invariant the rest depends on. On Opus 5.6, Sonnet 5.6 and Fable 5.2, a thinking block is bound to `system`, `tools` and every earlier message. Changing any of them returns a 400, and it always loses the prompt cache.

- Send assistant turns back exactly as received.
- Build `system` and `tools` once, store them in the session row, and replay the stored text even after fi is upgraded. A provider may add to them, but always the same way for the same `ProviderId`.
- Put every later change in a new entry at the end. An effort change is an entry.
- Limit tool output before it is stored. Stored output never changes.

## Entries

```rust
pub enum Entry {
    User(Vec<Content>),
    Assistant { origin: Origin, parts: Vec<Part>, native: Box<RawValue>, usage: Usage },
    Results(Vec<ToolResult>),
    Effort(Effort),
    Compaction(Compaction),
    /// What became of a session that a call of this one started.
    Report(Report),
}

/// `entry` is the last one of the child that this covers, and `text` what it said last.
pub struct Report { pub session: i64, pub entry: i64, pub task: String, pub ended: Ended, pub text: String }

pub enum Ended { Done, Stopped, Failed(String), Interrupted }

pub enum Compaction {
    /// Text built by fi. Any provider can read it.
    View(String),
    /// A block written by the provider's own compaction.
    Native { origin: Origin, native: Box<RawValue> },
}

/// What a message or a tool result holds. `Media` is an image or a PDF, in base64.
pub enum Content { Text(String), Media { mime: String, data: String } }

pub enum Part { Text(String), Call(Call) }

pub struct Origin { pub provider: ProviderId, pub model: String }
```

Later steps add three kinds: `Tools` (tools added or removed during a session), `System` (an instruction added during a session) and `Custom` (extension data the model never sees). Entries are stored under the name of their kind, so adding one needs no migration.

`native` is the provider's own JSON, verbatim. `parts` is the same turn in neutral form, without reasoning. The provider produces both from one response and neither changes afterwards. Storing `parts` lets `recall`, `fi-compaction` and any other provider read a turn without the crate that produced it.

### Storage

All sessions are in `fi.db`, a SQLite database. No type of `diesel` is public. The rule for what it holds: store now what would be lost otherwise, and compute the rest when it is needed.

- **Numbers:** creating the directory `sessions/<id>/` reserves the number of a session.
- **UUID:** each session also has a random one. It is the session id the provider gets, so a session keeps it when it is resumed. People use the number.
- **Entries never change.** `body` is written once. Only `message_tokens` is filled in later, when the next response tells it.
- **Times** are in milliseconds since 1970, UTC.
- **Reading from outside:** `fi entries <id>` prints a session as JSON lines: one for the session, one per entry with every branch, then `{"head": 12}`. `fi entries --entry <n>` prints the session that holds entry `n`. `recall` uses both. `body` is plain JSON, so `open fi.db | query db` works from Nushell too.

```sql
create table project (
  id         integer primary key,
  name       text    not null,
  created_at integer not null
) strict;

-- Where a project is or was. A place belongs to one project.
create table project_location (
  kind       text    not null check (kind in ('path', 'remote')),
  value      text    not null,
  project    integer not null references project(id) on delete cascade,
  first_seen integer not null,
  last_seen  integer not null,
  primary key (kind, value)
) strict, without rowid;

create table project_tag (
  project integer not null references project(id) on delete cascade,
  kind    text    not null check (kind in ('language', 'domain', 'technology')),
  value   text    not null,
  primary key (project, kind, value)
) strict, without rowid;

create table git_commit (
  id      integer primary key,
  project integer not null references project(id) on delete cascade,
  hash    text    not null,
  subject text    not null,
  unique (project, hash)
) strict;

create table machine (
  id         integer primary key,
  uid        text    not null unique,  -- as the system names it
  name       text    not null,         -- its host name
  os         text    not null,
  arch       text    not null,
  first_seen integer not null,
  last_seen  integer not null
) strict;

create table session (
  id             integer primary key,
  uuid           text    not null unique,
  project        integer not null references project(id),
  parent         integer references session(id) on delete set null,  -- the session it is a fork of
  origin         text    not null default 'fi',  -- or 'pi'
  imported_id    text,                           -- its id where it comes from
  fi_version     text,                           -- the fi that created it, or first continued it
  cwd            text    not null,
  title          text,                           -- from the first message of the user
  created_at     integer not null,
  last_active_at integer not null,
  system         text    not null,
  tools          text    not null,
  head           integer references entry(id),
  machine        integer references machine(id),  -- where it was stored first
  called_by      integer references entry(id) on delete set null,  -- the entry with the call that started it
  unique (origin, imported_id)
) strict;

create table entry (
  id                       integer primary key,
  session                  integer not null references session(id),
  parent                   integer references entry(id),
  created_at               integer not null,
  kind                     text    not null,
  body                     text    not null,
  message_tokens           integer,  -- counted by the provider, null when it cannot be known
  estimated_message_tokens integer,  -- from its bytes, null for an image or a PDF
  estimator                integer,  -- which way of estimating
  git_commit               integer references git_commit(id) on delete set null,
  git_branch               text,
  git_dirty                integer   -- 1 when tracked files had changes that were not committed
) strict;

-- One row per try, so a request sent three times has three. A model that declined before another
-- one went on has its own, with the same request_id. A refusal that is not billed has no tokens.
create table request (
  id                integer primary key,
  session           integer not null references session(id),
  entry             integer references entry(id),  -- the response, null when there is none; for a
                                                   -- refresh, that of the request it repeats
  purpose           text    not null,              -- as the label of the metric
  provider          text    not null,
  subscription      integer not null,              -- 1 when sent with a login
  model             text    not null,              -- the one asked for
  answered_by       text,                          -- the one that answered
  effort            text,
  started_at        integer not null,
  first_token_ms    integer,
  duration_ms       integer,
  stop              text,                          -- 'done', 'tools', 'pause', 'length' or 'refusal'
  error             text,                          -- a code or kind such as 'overloaded_error', never a text
  request_id        text,
  input             integer,
  output            integer,                       -- thinking included
  thinking          integer,
  cache_read        integer,
  cache_write_5m    integer,
  cache_write_1h    integer,
  cache_miss        text,
  cache_miss_tokens integer,
  reported_cost     integer,                       -- millionths of a dollar, from an import
  fi_version        text,                          -- the fi that sent it, null for an import
  fi_commit         text,                          -- ends in -dirty with uncommitted changes
  quota_5h          integer,                       -- used of the subscription after it, in thousandths
  quota_7d          integer,
  fast              integer not null default 0     -- 1 when it ran in fast mode
) strict;

create table tool_call (
  id            integer primary key,
  session       integer not null references session(id),
  entry         integer not null references entry(id),  -- the results
  call          text    not null,
  tool          text    not null,
  started_at    integer not null,
  duration_ms   integer,
  failed        integer not null,
  output_bytes  integer not null,
  lines_added   integer,  -- by `edit` and `write`
  lines_removed integer
) strict;

create table model (
  provider       text    not null,
  id             text    not null,
  name           text    not null,
  context_window integer,
  max_output     integer,
  released_at    integer,
  retires_at     integer,
  details        text    not null,  -- the provider's own JSON
  fetched_at     integer not null,
  primary key (provider, id)
) strict, without rowid;

-- Millionths of a dollar for a million tokens: $4 is 4000000.
create table model_price (
  provider            text    not null,
  model               text    not null,
  valid_from          integer not null,
  above_prompt_tokens integer not null,  -- 0, or the size above which the row applies
  input               integer not null,
  output              integer not null,
  cache_read          integer not null,
  cache_write_5m      integer not null,
  cache_write_1h      integer not null,
  fast_times          integer,           -- how many times all that in fast mode, null without it
  primary key (provider, model, valid_from, above_prompt_tokens)
) strict, without rowid;

-- What the user and the model wrote, without tool output. The row is that of the entry.
create virtual table search using fts5(
  text, content = '', contentless_delete = 1, tokenize = 'unicode61 remove_diacritics 2'
);

create index session_project on session(project);
create index session_cwd on session(cwd, last_active_at);
create index session_head on session(head);
create index session_machine on session(machine);
create index session_parent on session(parent);
create index session_called_by on session(called_by);
create index entry_session on entry(session);
create index entry_parent on entry(parent);
create index entry_git_commit on entry(git_commit);
create index request_session on request(session);
create index request_entry on request(entry);
create index tool_call_session on tool_call(session);
create index tool_call_entry on tool_call(entry);

-- In millionths of a dollar. Null when the price is not known, never 0.
create view request_cost as
select r.id as request, r.session as session, coalesce(r.reported_cost, (
  select ((coalesce(r.input, 0) * p.input + coalesce(r.output, 0) * p.output
    + coalesce(r.cache_read, 0) * p.cache_read
    + coalesce(r.cache_write_5m, 0) * p.cache_write_5m
    + coalesce(r.cache_write_1h, 0) * p.cache_write_1h) * iif(r.fast, p.fast_times, 1)
    + 500000) / 1000000
  from model_price p
  where p.provider = r.provider and p.model = coalesce(r.answered_by, r.model)
    and p.valid_from <= r.started_at
    and (p.above_prompt_tokens = 0 or p.above_prompt_tokens < coalesce(r.input, 0)
      + coalesce(r.cache_read, 0) + coalesce(r.cache_write_5m, 0) + coalesce(r.cache_write_1h, 0))
  order by p.valid_from desc, p.above_prompt_tokens desc limit 1
)) as cost
from request r
where r.input is not null or r.reported_cost is not null;
```

**Tree.** `head` is the active leaf, and branching means pointing `head` at an older entry. If that entry holds calls, they are answered as after a kill. Context is a recursive query from `head` through `parent`, stopping at the first `Compaction`. It collects ids, and the bodies are read afterwards, which [halves the time](docs/THINKING.md#speed-of-the-database). Compacted entries stay in the database.

**Children.** A call can start another session, its child: `called_by` names the entry with that call. `parent` could not, since it also means a fork and does not say which branch made the call. Lists of sessions and `fi -c` leave children out, the cost of a session includes all those below it, and `fi rm` deletes them too.

A parent is owed a `Report` for each child that is not in use and has entries after the last report about it. Both the call and that report count only when they are on the way from the head to the first entry, so each branch hears once of each end of its own children. All of it is computed from the store, so a crash neither loses a report nor repeats one. A child is `Done` when its model had nothing left to do and it is itself owed nothing. The store knows no other ending than `Interrupted`: only the process that ran the child can say that it was stopped or why it failed. [Subagents](#subagents) are what starts them.

**Projects.** A project is known by its places: the main directory of its repository, which all worktrees share, and its remote `origin` as `host/owner/repo`. The main directory is the parent of git's common directory when that is named `.git`, else the common directory itself, as for a submodule or a bare repository. Without git, the place is the working directory. When a session starts:

| Remote | Path | |
|---|---|---|
| known | any | that project; the path becomes one of its places, so a moved clone is recognised |
| new, or none | known | that project; a new remote becomes one of its places, so a renamed one is recognised |
| new, or none | new | a new project |

What this cannot tell, such as a directory without a remote that moved, is joined by hand with `fi project merge`. A directory reused for another repository is wrongly taken for a renamed remote.

**Machines.** Each session says which machine it was stored on, so that several databases can be read together. The id is the one the system got at its installation: `/etc/machine-id` on Linux, the hardware's UUID on macOS. It is stored as it is, to match what other programs say. `machine-id(5)` calls it confidential, so it is not sent to a provider or logged. Most containers have none: their sessions have no machine, or all of them would seem to be one.

**Builds.** Each request says the version and the commit of the fi that sent it, so that two builds can be compared. The build script of `apps/fi` asks git for the commit, so a commit rebuilds the binary and no library.

**Commits.** Each entry says which commit was checked out when it was stored. The subject is kept because a rebase makes commits disappear. fi reads the repository before a message of the user and after each call of `nu`, `edit` or `write`, with `git2`: no program is started and nothing is written. After one answer that takes more than 2 s, fi stops asking for that session. A repository that libgit2 cannot read, such as one in the reftable or SHA-256 format, counts as none.

**Tokens of a message.** A provider counts requests, not messages. But the prompt of a request, less the prompt and the output of the one before, is the size of what was added. fi stores it when one entry was added and both requests went to the same model, with no compaction between them. The estimate is one token for 2.24 bytes, see [the measurements](docs/THINKING.md#database).

**Costs** are computed from `model_price`, so correcting a price corrects every total. The provider's crate holds the prices, since its API does not give them. With a subscription, a cost is what the request would have cost with a key.

**Deletion.** `fi rm` deletes all that belongs to the session, its requests included, and rewrites the files so that no text is left in them. `VACUUM` does it: overwriting the rows would miss the copies that SQLite leaves in its pages. The search is optimised first, since FTS5 keeps deleted words until then. If another process prevents that, `fi rm` fails and says that the text may remain until the next one. An interrupted `fi rm` is finished by running it again. See [the measurements](docs/THINKING.md#deleting-a-session).

**Versions.** `user_version` holds the version of the schema, and each version has its module, `sqlite/v1.rs`, `sqlite/v2.rs`. A module changes what the one before it left, and never changes once released. An empty database goes through all of them, so old and new ones end up with the same schema. Before it changes a database that has sessions, fi copies it to `fi.db.v2`, named after the old version. The next `fi rm` deletes that copy, which would keep the text.

fi refuses to upgrade while a session is locked: the older fi that holds it would go on writing in its own way. The error names the session.

WAL mode, foreign keys on.

**PostgreSQL**, if it comes, can hold all of this but `search`, which would use its own full-text search.

## Provider

```rust
pub struct Turn { pub parts: Vec<Part>, pub native: Box<RawValue>, pub stop: Stop, pub usage: Usage }

/// `Pause`: the provider stopped partway through its own tools. Send the turn back to continue.
pub enum Stop { Done, Tools, Pause, Length, Refusal }
```

A provider is a crate that implements `fi_core::Provider`. `fi` lists the ones it ships in an enum that implements the trait by `match`, so choosing one at run time needs no `dyn`.

Replay rule, in `fi-core`: an entry with the same `ProviderId` is sent as `native`, any other as `parts`. Switching between Claude models needs nothing, since the API drops thinking the new model cannot read. After a `Native` compaction, switching provider needs a `View` first.

### Claude

All of this section lives in `fi-anthropic`. No other crate knows a Claude header, model name or prompt block.

- Beta Messages API through the SDK, streamed. The modules follow the endpoints of the API reference: `messages`, `models`.
- API version `2026-10-21`, the only one the SDK has types for. A test fails when an update of the SDK changes it.
- Retries are done by `fi-anthropic`, with those of the SDK turned off: the SDK does not show its waits, and does not retry a reply that broke while streaming. An error the SDK calls retryable is tried again up to 8 times, after 1 s, doubled each time up to 30 s, or after the delay the API asks for. Each wait is up to half as long again, at random, so that sessions refused together do not come back together. When the API asks for more than 60 s, fi stops and says how long. At a spend limit it stops at once. A stream silent for 90 s counts as broken. Each wait is shown. Nothing of a broken reply is stored, and the next try prints its text from the start.
- Default model `claude-opus-5-6`, adaptive thinking. It is asked for in readable form, `display: "summarized"`, which the newest models leave out otherwise. It goes out as events and stays in `native`; `parts` never holds it.
- Effort: the first `Effort` entry of the context is the top-level value. A later one is a `system` message with empty `content` and `output_config.effort`, beta `mid-conversation-output-config-2026-07-01`. Older models, those of `ONE_EFFORT`, refuse that: they get the last `Effort` as the top-level value, and Opus 4.6 and Sonnet 4.6, which do not know `xhigh`, get `high` for it.
- Fast mode: `/fast` in the UI asks for it with `speed: "fast"`, on the models whose price has `fast_times`. It is off when a session is started or opened, and nothing stores the choice, so no session costs more unnoticed. When the API answers 400, 402, 403, 429 or 529, the request is sent again at once at standard speed, `Event::Slowed` says why, and fast mode stays off. A refresh is not sent again, as it would write the other cache. A request is stored with the speed the API says it had, which is what it is priced at.
- [Refusals](docs/THINKING.md#another-model-after-a-refusal): every request has `fallbacks: "default"`, beta `server-side-fallback-2026-07-01`. When a model declines, the API asks another one within the same request, and `Event::Fallback` says so. The text already shown stays. The calls of the model that declined are not run, and its calls and thinking are not sent back. When no other model takes over, the turn ends as a refusal, and fi says how to go on: the prompt stays in the context, and with it the API may decline every later one.
- Web: `web_search` and `web_fetch` are ordinary tools of fi. `fi-anthropic` implements them with a side request to `web.model`, which calls Anthropic's own web tool. See [Tools](#tools).
- Tool input is streamed as it is written (`eager_input_streaming`), as pi does. The API then no longer checks that it is valid JSON; the SDK hands over broken input as `{"INVALID_JSON": "…"}`, which the tool refuses like any wrong argument.
- Many tools: when some tools are marked `deferred`, `fi-anthropic` sends them with `defer_loading` and adds Anthropic's tool search tool. Claude then sees a definition only after searching for it.

### Prompt cache

Reading a token from the cache costs 5% of its price on Opus and Sonnet 5.6, so nearly all of a long session's input should be read from it. A request can only read what an earlier one sent, byte for byte, from the start.

- **Three breakpoints.** The top-level `cache_control` moves forward with the conversation. One after the tools is shared by all sessions of a model, and one after the system prompt by those with the same prompt, so a new or a compacted session does not write them again.
- **Kept for 5 minutes in the UI, and refreshed.** Writing for 5 minutes costs 1.25x instead of 2x for 1 hour. 15 seconds before the cache is lost, while a command runs or the user thinks, fi sends the last request again with `max_tokens: 0`: that reads the cache and gives no response. After 6 of them, about 33 minutes, one that failed or was declined, or a response that was, the cache is left to expire. Opening a session refreshes nothing until its first response. Each refresh is a row of `request` that names the response whose request it repeats, so a compaction and a branch leave it behind.
- **Kept for 1 hour otherwise**: the tools and the system prompt, always, and the conversation with one prompt per process, where nothing is left to refresh it. `anthropic.cache` sets the lifetime of the conversation for both; `"1h"` refreshes nothing. fi counts with the lifetime of the process that runs, so a session that goes from one kind to the other may compact from the wrong limit once.
- **Nothing varies during a session** except `messages` and `diagnostics`: same model, `max_tokens`, betas, effort at the top level, `system` and `tools`. The system prompt holds no date. The exception is a change of effort on a model that only takes it at the top level.
- **Every request names the previous response** in `diagnostics`. When Anthropic answers that the start of the request changed, fi prints it. Since fi is append-only, that is a bug, except after a change of model.
- **Every prompt ends with its token counts**, cached ones apart.

The measurements: [Prompt cache](docs/THINKING.md#prompt-cache).

### Credentials

| Credential | How |
|---|---|
| Claude subscription | `fi login`, removed by `fi logout` |
| API key | `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, or the profile of `ant auth login` |

`[anthropic] credential` in `config.toml` chooses: `"login"` (default) lets a stored login win over the environment, as in pi; `"key"` ignores the login. A failed refresh is an error, not a fallback to the key. Without any credential, the error comes before a session is stored. fi prints which one it uses when a session starts.

`fi-anthropic` receives the directory of `auth.json` and a callback that shows the URL and asks for the code. It never prints.

**The subscription path** comes from pi: `packages/ai/src/auth/oauth/anthropic.ts` and `packages/ai/src/api/anthropic-messages.ts`, read at `aa64e75f30`. From the audit `claude-telemetry-audit` (`telemetry/deltas/2.1.358.md` §3–§4), fi adds the `cch` checksum of the billing block (`claude_code::seal`, a middleware: the last step before the bytes leave), `x-claude-code-request-class`, `x-claude-1p-request-class` and `x-client-request-id`. It does not send the other headers or the `cc_*` keys.

**Login:** pi's two methods, with the same client ID, scopes, endpoints and PKCE:

- Browser (default): callback on `127.0.0.1:53692`, or a free port if that one is taken. Pasting the redirect URL also works.
- Copy code, for a machine without a browser: the user pastes back `code#state`.

**Requests** made with a subscription token (`sk-ant-oat`) differ from API key requests in these ways only:

| Part | Value |
|---|---|
| Authentication | `Authorization: Bearer <token>` |
| Headers | `accept: application/json`, `anthropic-dangerous-direct-browser-access: true`, `user-agent: claude-cli/2.1.358 (external, cli)`, `x-app: cli`, `x-claude-code-session-id` with the UUID of the session, `x-claude-code-request-class` and `x-claude-1p-request-class` (`main`), and `x-client-request-id`, new for each attempt |
| Betas | `claude-code-20250219`, `oauth-2025-04-20`, then the usual ones |
| `system` | first block the billing block `x-anthropic-billing-header: cc_version=2.1.358.<fingerprint>; cc_entrypoint=cli; cch=<checksum>;`, then `You are Claude Code, Anthropic's official CLI for Claude.`, then fi's prompt as a second block |
| Tool names | Claude Code's casing where the name matches: `Read`, `Edit`, `Write`. `nu` has no match and stays `nu` |

None of it leaves the crate. The session row holds fi's own prompt and tool names, and `fi-anthropic` maps `Read` back to `read` in `parts`.

The two kinds of credential have different ids, `anthropic` and `anthropic-login`, because `system` and `tools` differ. Changing credential in the middle of a session is therefore a change of provider: the replay rule sends earlier turns as `parts`, which costs the cache once and avoids the 400.

**Storage:** `~/.local/share/fi/auth.json`, mode 0600, same shape as pi's:

```json
{"anthropic": {"type": "oauth", "refresh": "…", "access": "…", "expires": 1798400000000}}
```

fi never reads or writes pi's own file. A refresh returns a new refresh token, so two programs sharing one login could sign each other out.

**Refresh:** `login.rs` implements the SDK's `Credentials` trait. `expires` is set 5 minutes early, as in pi. It locks `auth.lock` (`std::fs::File::lock`), reads `auth.json` again in case another fi has just refreshed, and only then refreshes. The lock is a separate file because the new `auth.json` is written beside the old one and renamed over it.

## Compaction

Runs after `Results` or before a new `User`, when the last response's input + cache read + cache write + output passes `compaction.limit`. Each limit is at least 20,000 tokens. `compaction.method` selects how; the key exists once there is a second method:

| Value | Method |
|---|---|
| `vcc` (default) | fi builds a view from the stored entries: no model call, any provider |
| `provider` | the provider writes a summary; for Anthropic, beta `compact-2026-09-04`. Needs a `compact` method on `Provider`, added in step 16 |

**After a pause, or for another model.** Each model has its own cache, and another one for its fast mode. When a new prompt goes to a model whose cache has expired, or that got no request since the last compaction, the whole context must be written again at full price. fi then compacts from `compaction.idle_limit` instead, because the smaller view is what gets written. The lifetime counts from the start of the last request to that model, or of its last refresh, not from its end. On a model that only takes the effort at the top level, a request at another effort does not count either: `Provider::cache_needs_same_effort` says so.

An `Effort` entry with the current effort follows every compaction, since the context starts there.

Both replace everything before them. fi keeps no tail of old turns, so no thinking block is left with a changed prefix.

### The view

`fi-compaction` has one module per algorithm, each with one function of the same signature. `vcc.rs` is the only one for now. Another one adds a module and a value of `compaction.method`; `fi-runtime` chooses by `match`, without a trait. The crate knows nothing about SQLite, providers or `recall`:

```rust
pub struct Item<'a> { pub id: i64, pub kind: Kind<'a> }

pub enum Kind<'a> {
    User(&'a str),
    Assistant(&'a str),
    Call { name: &'a str, input: &'a str, failed: bool },
    Output(&'a str),
}

/// Renders `items` in order, leaving some out to stay within `max_bytes`.
pub fn view(items: &[Item<'_>], max_bytes: usize) -> String
```

`fi-runtime` picks the items and adds the header.

Built from the original entries every time, never from an earlier view, so repeated compactions do not degrade it. In order:

- A header: tool output and reasoning were removed, the rest is verbatim, earlier claims need checking against the files, and `recall` finds what is missing. It says when to use `recall`: before relying on a detail that the view does not show. Models rarely do it unasked. It also says that what the user asked for still applies, unless a later message changes it.
- Every user message and all visible assistant text, verbatim, each with its entry number (`#1253`).
- One line per tool call: name, shortened input, and whether it failed.
- When compacting between tool calls, the results still to be read. An image among them is replaced by a line that says to call the tool again.
- The reports of children: the first line only, once the model has answered them. The header lists the children, since the results that had their numbers are removed.

Limit: 160 KiB, or `compaction.limit` taken as bytes when that is smaller, so that a low limit does not compact again at once. When not everything fits, room goes in this order, each from the newest back:

1. The first user message, which is always there, then the last one.
2. The results still to be read, and the reports.
3. The other user messages.
4. Assistant text and tool calls.

It stops at the first item that does not fit. Each gap becomes one line, `[left out: #12 to #340]`, and a text longer than a quarter of the limit loses its middle.

The notes of changed files that fi adds to a user message are left out: they are out of date by then.

### Recall

`recall` is a Nushell command, not a fifth tool. It is a short script in `fi-runtime` that filters `fi entries`, so it does not depend on the schema; `fi-nu` only runs the startup script it is given. A search ignores case, covers every branch, and leaves out compactions and earlier uses of `recall`:

```nu
recall "auth token"    # entries of this session matching a regex, with their numbers
recall 1253            # one entry in full
recall --all "words"   # all sessions, through `fi search`
recall --all 1253      # an entry of any session
```

A search gives every match, and the [output limit](#tools) of the tools applies to it. An entry with tool calls ends with the number of the entry that holds their results, and each result is shown under its call.

## Tools

| Tool | Input | Notes |
|---|---|---|
| `nu` | `command`, `timeout_secs?` | see below |
| `read` | `path`, `offset?`, `limit?` | exact file text; an image or a PDF is returned as `Media` |
| `edit` | `path`, `edits: [{old, new}]` | each `old` matches once in the original file; edits do not overlap; replaces the file atomically |
| `write` | `path`, `content` | creates parent directories |
| `web_search` | `query` | the side model's summary, then titles and URLs; at most 3 searches |
| `web_fetch` | `url` | the page's text, at most 50,000 tokens |

`read` exists because `open Cargo.toml` in Nushell returns parsed data, not the file's text, and an `edit` built from it cannot match.

A relative path starts at the session's directory, whatever `cd` did in `nu`. A failed `edit` returns the lines closest to `old`.

The web tools need an Anthropic credential, whichever provider runs the session. The side model is asked to call the web tool, not forced to, because the newest models may not accept a forced choice; a reply without a web result is an error. The output limit below applies to pages too, so a long page costs the main model at most 8 KiB until it reads more from the saved file.

PDFs need no `read_pdf` tool: Claude reads them directly. `read` refuses a file over the API's size limit, an image over [3,000 px](docs/THINKING.md#the-size-of-images) a side, and one whose size cannot be read. If the API still rejects one, every later request would fail too, so the way out is to branch from the entry before it.

**`read`** returns two texts: a line such as `lines 1-310 of 900, continue at offset 311`, then whole lines, up to 16 KiB. The file itself is the full copy.

**Output limit, the other tools:** up to 8 KiB is sent whole. Beyond that, send the first 2 KiB, a line naming the file that holds the full output, and the last 6 KiB. Tables keep their column names, and test runs keep their summary.

### Files the model has seen

`fi-tools` knows which lines of which file are in the context, and at which numbers they were shown. Three things use it:

- **`read` leaves out what was already shown**, compared by content, so lines that moved still count. The first text lists the ranges: `lines 1-900 of 900; already shown: 1-10, 12-500 (as 11-499)`. In the second, one line stands for each range. Runs shorter than 5 lines are sent. The same `read` again returns everything, for a model that no longer finds the earlier text.
- **A note** names each file that no longer matches what the model saw. It has the form of a `read` when the model knew the whole file and the reply takes at most 2 KiB, else it is only the name. It is added to the result of a `nu` call, and to the user's next message for what changed between two prompts.
- **`write` refuses** to replace a file that changed since the model saw it, and returns the same note. A file the model once knew whole, read at once or in pieces, must be exactly as known: after a change, reading only a part of it is not enough. Of any other file, only the known lines are checked.

Nothing is stored for this. The state is computed from the entries: `read` results, notes, and the input of successful `write` and `edit` calls. The same function takes a live call and a stored one: the loop gives the tools each call as the model wrote it, with the output as stored, so a hook that changed either cannot make the two differ. A resumed or branched session gets the same state. An `edit` whose `old` is not within the known lines makes fi forget them, which only costs a full `read`; a file once known whole cannot be written before that `read`. A compaction empties the state, since the text is no longer in the context.

### Nushell

The engine runs inside fi, on its own thread. Each call:

1. Clones the engine and stack (about 1 µs) and runs on the clone. When the call returns, the clone becomes the current state, so variables, `def`, `$env` and `cd` carry over.
2. Runs as a Nushell background job (`ThreadJob`). This gives every external its own process group and records its pid.
3. Sends all output to one log file: `Stack::stdout_file`, `stderr_file`, `reset_pipes`. The file is both the live output and the full copy that the output limit points to.
4. Writes the final value to the log: tables, records and lists as [NUON](#nuon), anything else as text. Errors use `format_cli_error`, which shows the position, the exit code and a hint. Exit code 1 of `rg`, no match, is no error; `complete` still reports it.

**Timeout or cancel:** interrupt the engine and `kill_process_group` each recorded pid, again every 20 ms until the call returns, because a `try` that catches the interruption would let the next statement run. If the call has not returned 2 s later, abandon its thread and continue from the state before the call. A panic is handled the same way.

**A new shell loses this state.** When a session continues in another process, or from an older entry, the engine starts again in the session's directory. The first `nu` result then begins with `new shell in <directory>: earlier variables, definitions and cd are gone`. That line is stored with the result, so nothing already sent changes.

Settings: `is_mcp = true` (externals get no stdin and no terminal, so `sudo` and `ssh` cannot prompt), `PAGER=cat`, `GIT_PAGER=cat`, `GIT_EDITOR=false`.

`exec`, `exit` and `clear` are hidden: `exec` would replace fi itself. Commands that read the terminal, such as `input`, fail at once. Jobs left by `job spawn` are killed when the engine is dropped.

`print` lives in `nu-cli`, which fi does not use, so `fi-nu` defines its own that writes to the log.

#### rtk

[rtk](https://github.com/rtk-ai/rtk) shortens the output of `git`, `cargo`, `rg` and many other commands. When it is on the `PATH`, fi puts it in front of the commands it knows, so `git log -20` runs as `rtk git log -20`.

rtk expects bash, so fi never gives it a whole script. Nushell's parser finds the commands, and rtk only sees one at a time:

- **Considered:** a top-level pipeline made of one external command, without redirection. `^` is removed first.
- **Left alone:** Nushell's own commands (`ls`, `find`), pipelines, `let x = (…)`, `| complete` and code inside blocks. Their output is data for the script, and a filter would change it.
- **Accepted:** only an answer of `rtk rewrite -- "<command>"` that is exactly `rtk` followed by the same command. Anything else, an error, or no answer within 2 s runs the original.

`fi-nu` says where these commands are, `fi-runtime` gives each one to the `command` [hook](#extensions), and rtk's extension only fills in that hook. A changed command always runs as an external one: `fi-runtime` puts `^` in front of it. The entry keeps the command as the model wrote it. rtk stores the full output of what it cuts and prints the `rtk recall <hash>` that reads it.

#### NUON

Only tool output uses NUON. Tool input stays JSON, as the API requires, and `body` in the database stays JSON.

`ToNuonConfig::default().style(ToStyle::Raw).raw_strings(true).serialize_types(true)`: no padding, commas kept, quotes and backslashes unescaped so that copied text matches the file, closures shown as their source.

`to_nuon` fails on some values whatever the settings, and one such cell would lose the whole result. So a small function rewrites the value first:

| Value | Becomes |
|---|---|
| `Error` | its message, as a string |
| `Custom`, such as an opened SQLite database | `to_base_value()`, or its type name if that fails |
| `Duration` | a string, rounded, in its largest unit: `"1.5sec"`, not `1500000000ns` |

File sizes stay in exact bytes.

#### Guide for the model

The description of the `nu` tool: [guide.md](crates/fi-nu/src/guide.md), to which `fi-runtime` adds a line about `recall`, since the command is its own. Each line answers a frequent error in real sessions or a silent trap, see [the measurements](docs/THINKING.md#does-claude-write-nushell-well).

A guide for writing `.nu` scripts is a skill, not part of this text: it is needed rarely, and this text is in every request.

## MCP

`fi-mcp` connects to MCP servers with `rmcp` and implements `fi_core::Tools`. Nothing starts unless a server is configured.

- **Configuration:** `~/.config/fi/mcp.toml`, one table per server, with `command` for a local server or `url` for a remote one:

  ```toml
  [docs]
  command = "npx"
  args = ["-y", "@example/docs-server"]
  env = { API_KEY = "…" }

  [notion]
  url = "https://mcp.notion.com/mcp"
  ```
- **Names:** `mcp__<server>__<tool>`, as in pi and Claude Code.
- **Login:** OAuth through `rmcp`'s `auth` feature, with tokens beside `auth.json`, for servers such as Notion.
- **Loading:** `ToolSpec` has a `deferred` flag, set for every MCP tool. A provider without tool search sends all definitions.
- **Start:** servers connect in parallel when the session starts, with a time limit. One that fails is reported, and the session goes on without it.
- **Resume:** the stored definitions are replayed. New or changed tools are added by a `Tools` entry. Calling a tool whose server is gone returns an error to the model.
- **Results:** text and images become `Content`; anything else becomes text. The output limit applies.

Only tools are supported, not MCP prompts, resources or sampling.

## ACP

`fi acp` lets an editor such as Zed drive fi, over JSON-RPC on stdin and stdout. `fi-acp` translates between the protocol (version 1) and `fi-runtime`, and holds no agent logic.

| ACP | fi |
|---|---|
| `session/new`, with a directory and MCP servers | a new session; the servers are added to those of `mcp.toml` |
| `session/load`, `session/resume`, `session/list`, `session/close` | the sessions in SQLite, shared with the command line; `load` replays the entries, `resume` does not |
| `session/prompt` | a `User` entry, then the loop, in its own task so that other messages still get through |
| `session/cancel` | the same cancel as Ctrl-C |
| `session/update` | the events of `fi-core`: text, tool calls and their results |
| Stop reason | `Done` is `end_turn`, `Length` is `max_tokens`, `Refusal` is `refusal`, `Cancelled` is `cancelled`, `MaxTurns` is `max_turn_requests` |
| `session/set_config_option` | model and effort |
| Authentication | the `terminal` method, which has the editor run `fi login` |

- Each session has its own Nushell engine and directory. Sessions run at the same time.
- The `env` and `headers` of the editor's MCP servers can hold secrets, so they are neither stored nor logged. The editor sends them again when it loads a session.
- fi uses its own tools, not the editor's file and terminal methods.
- fi never asks for permission, as on the command line.
- stdout belongs to the protocol. Nothing else may write to it.

## pi sessions

pi's sessions are only read and written at the edge, by `fi-pi`, as pi session version 3:

```text
fi import <file or folder>  each session with its tree; again, it replaces those that grew
fi export 42 > out.jsonl    opens with `pi --session out.jsonl`
```

- **Import:** each pi assistant message is stored with the provider id `pi`, so the replay rule already covers it. `native` keeps pi's thinking, without signatures. Images become a text placeholder. A reply that failed becomes a request without an entry. A session that fi has continued is never replaced.
- **Export:** written from `parts`. Reasoning is left out, because its signature is bound to fi's prompt and tools.

## Extensions

An extension is a struct of optional functions. fi skips those that are `None`:

| Hook | Gets | Returns |
|---|---|---|
| `system` | the system prompt of a new session | the prompt to store |
| `input` | the user's message | the message to store |
| `tool_call` | a call, before it runs | the call to run, or why it is refused, which the model reads |
| `command` | one external command of a Nushell script | the command to run |
| `tool_result` | the call and its output | the output to store |
| `end` | the outcome of a prompt, or nothing when it failed | nothing |

- Extensions run in the order of the list, and each gets what the one before returned. The first refusal stops the others.
- Hooks are async closures, not plain function pointers, because an extension has its own state: rtk needs a directory and an environment.
- `tool_call` and `tool_result` wrap the tools of the session, whatever their source. A cancel does not wait for a hook. The entry keeps the call as the model wrote it.
- No hook can change an entry already stored, so none can break [append-only](#append-only).
- A new hook is added when something needs it.

**Tools.** An extension can also provide tools: a list of definitions, each with the function that runs it, which gets the call, the cancel and the number of the session. The web tools, MCP servers and pi extensions are all extensions, so nothing else lists the sources. The first one is [`delegate`](#subagents).

- A tool with a new name is added after fi's own.
- A tool named like one of fi's own, in any case, replaces it, at the same place in the list. fi says so on stderr, because a replaced `edit` or `nu` changes what every session can do.
- When two extensions provide the same name, the first wins, and fi says which one was left out.
- The hooks and the [output limit](#output-limits) apply to these tools too.
- A cancel waits for the tool to return, so that it leaves nothing running. The shell is free meanwhile, so the user can run a command.
- The list is stored when a session starts, like the rest of what is [sent first](#append-only). What runs is what the extensions provide now: a tool that has gone away answers that it is unknown, or gives its place back to that of fi. From step 11 on, a tool that appears or goes away later is a `Tools` entry; until then, the model of a stored session does not learn of it.

## Subagents

A child is a session that works for another one, its parent. `fi-subagents` runs them, above `fi-runtime`, which does not know of it: its `delegate` is a tool of an [extension](#extensions). The Cargo feature `subagents` builds it in, and `extensions/subagents.toml` turns it on. Both are off by default. What is [stored](#storage) does not depend on either, so every fi opens a session that has children.

**`delegate`** starts a child for a `task` and returns its number at once. With `session`, the task goes to a child of the caller instead, while it works or after it ended. The rest is optional: `cwd`, `model` and `effort`, by default those of the parent. A child is never in fast mode, and never asks about trust: it has what its root has, also for this time. What is undecided is not used, and the result of the call says so.

**Contract.** An `Agent` opens a child, new or stored, and a `Child` works on a message until nothing is left to do. Each step is stored before the next, and after a cancel nothing is left running. `Local` runs a child as a session of fi. The same tests check it and a second, minimal agent. An implementation runs one child and nothing more: the rest is common to all.

**One task runs all children**, at every level, and the tool asks it over a channel, so nothing is behind a lock:

- A child ends when its model is done and none of its own children is left. Until then their reports wake it. Any other ending stops the children below it.
- Its report wakes the parent only while the prompt of the parent runs, or in the UI once it was done. After a cancel or an error it goes with the next message, so that nothing restarts what was stopped. `fi -c` without a prompt goes on with the reports that wait.
- At most 16 children of one root are unfinished at once, those that wait for their own included. One more is refused, not queued, so nothing can deadlock, and a chain that only delegates ends too.
- `fi "…"` returns once no child is left. A signal stops them all, and waits for their commands to end.
- In the UI, a prompt returns while children work. After a prompt that was done, a report starts the next one by itself, in the turns that are left, unless the child was stopped. Esc stops only the session, `/stop` its children, and the end of the UI all of them. Those of a session that is left for another go on. After `/tree`, a report counts only when the call that started the child is still on the way to the head.

## pi extensions

`fi-piext` runs pi extensions unmodified, as many as possible. It is a layer over `fi-extension`: it starts Bun and gives one [`Extension`](#extensions), whose hooks and tools forward to pi's runner. `fi-runtime` does not know that pi exists. It needs Bun and pi's npm package (126 MB) at run time, so it is separate from `fi-pi`, and fi starts Bun only when an extension is installed.

Bun runs a small host script embedded in the crate. The host does not imitate pi: it uses pi's own loader and `ExtensionRunner`, from `@earendil-works/pi-coding-agent` pinned to 1.12.0. fi supplies what the runner calls, over JSON lines. The host reports the mode `rpc`, which pi already defines for running without a terminal UI, so extensions know what is missing.

| Part of pi's API | In fi |
|---|---|
| `registerTool`, `setActiveTools` | ordinary tools, `deferred` when there are many |
| `registerCommand` | `fi "/name arguments"` |
| Session, agent, turn, tool and `input` events | sent by `fi-runtime`; `tool_call` can block or change a call, `tool_result` can change a result before it is stored |
| `before_agent_start` | its message becomes a `User` entry, its prompt change a `System` entry |
| `sendMessage`, `sendUserMessage`, `appendEntry` | `User` and `Custom` entries |
| `select`, `confirm`, `input`, `notify` | asked and shown in the terminal, the TUI, or the editor if its ACP client supports it |
| `ctx.sessionManager` | a read-only copy in pi's format, built by `fi-pi` |
| `registerMcpServer` | passed to `fi-mcp` |
| `ctx.modelRegistry` | last: requests go through fi's provider, and extensions never receive its credentials |
| `ctx.ui.custom()` and other components | nothing is drawn, as in pi's own `rpc` mode |
| `context`, `before_provider_request` | run, but their changes are ignored with a warning, because they rewrite [earlier messages](#append-only) |
| `registerProvider` | not supported: providers are crates |

- pi's events name pi's tools, so the shim translates: `nu` is `bash` to an extension, and the fields of `edit` get pi's names. An extension that parses bash still misreads Nushell.
- `before_agent_start` runs before every prompt, while the `system` hook runs once per session: it needs a hook of its own that adds entries.
- What an extension asks of fi (`ctx.ui`, `ctx.sessionManager`, `ctx.modelRegistry`) goes the other way, and the shim answers it.
- An unsupported call returns an error that names it. fi lists what an extension uses and does not get when it is installed.
- Extensions live in fi's own directory, installed by pi's package manager. Those of a project (`.pi/extensions`) are not loaded. fi never touches pi's directory.
- The output limit applies to their results.
- An extension runs with the user's rights, as in pi.

## Interface

The user's shell is the UI:

```text
fi "fix the failing test"      new session in this directory
fi -c "now add a test for it"  continue the session last used in this directory
fi -c                          resume a prompt that was interrupted or reached `max_turns`
fi -s 42 "…"                   continue session 42, in its own directory
fi -s 42 --from 1253 "…"       branch: continue it from its entry 1253
fi entries 42                  print a session as JSON lines, with the numbers of its entries
fi search 'rate limit'         search all sessions, imported ones too
fi project                     list the projects; `merge`, `tag` and `untag` change them
fi models                      list the models and their prices
fi rm 42                       delete a session
fi acp                         serve an editor
```

fi prints the session's number when it starts. Without a prompt, a session continues only if its last entry waits for the model, a `User`, a `Results` or a `Report`. Otherwise fi says that there is nothing to resume and changes nothing.

A continued session keeps its stored system prompt, tools, directory, effort and model: that of its last response. `config.toml` gives the model and the effort of new sessions. An imported session keeps its effort, but has the model of `config.toml` until fi first answers in it, since its last model may be gone or of another provider.

Text goes to stdout, one line per tool call to stderr. `fi-core` reports through a channel of events, which the terminal UI reads too.

Ctrl-C, SIGTERM and the end of the terminal cancel a prompt: the running command is killed and what was done is stored. A second one exits at once. Under `nohup`, the end of the terminal changes nothing.

fi runs commands with the user's rights and does not ask. Isolation belongs to a container or VM around it.

### Terminal UI

`fi`, `fi -c` and `fi -s 42` without a prompt open it, when stdin and stdout are terminals. An interrupted prompt goes on at once. One provider, toolbox and session serve all its prompts, so shell variables stay.

It looks and behaves like pi in fullscreen: the conversation scrolls, the prompt and the footer stay in place, with pi's keys and the colours of its dark theme. `fi-tui` only draws and reads keys. Two channels connect it to `fi`, and it knows no session, provider or file. When it ends, the conversation is printed to the normal screen.

fi takes the mouse, so the terminal has no selection of its own. A drag copies when the button is released, and Cmd+C copies it again where the terminal passes that key on. Ctrl+Z stops fi until `fg`; the commands it runs go on, as each has its own process group.

The footer shows what the session cost: `$0.42`, `$0.42+` when the price of some requests is not known, or `$?` when that of none is. ` (sub)` follows with a login: the subscription pays, so the amount is what the API would charge. ` (sub 5h 2% 7d 91%)` also says how much of its limits is used, by all that shares it, as told by the last response of the session in the last five hours.

As in pi, a new session says which files of instructions, skills and extensions it loaded, and a call that opens a `SKILL.md` or instructions has the title `[skill] <name>` or `[context] <path>`. Both are only shown, not stored. A `nu` command keeps its title after that of the skill, which is guessed from its text.

What pi does not have:

- **Shared shell.** `!cmd` runs in the Nushell of the model, so each sees what the other defines. Its output goes with the next message; that of `!!cmd` does not.
- **Folded turns.** A finished turn becomes one line, such as `14 calls, 3 files, 2 min`, and its last answer.
- **Cache.** The footer says how long the provider's cache still holds. Once it holds no more, the footer and `/context` show the context against `compaction.idle_limit`. Changing the model says what it costs: the conversation is written to another cache, after a compaction if it is above that limit.
- **Tables.** `/table` opens the last result of `nu` that is one table, from its saved file when it was cut, to scroll and sort it.
- **Review.** `/review` shows all that changed since the last prompt started, as one diff, whoever changed it. Comments on its lines become one message. The state before comes from a git repository of fi's own, in the directory of the session: it reads the objects of the user's, in which it changes nothing but the times of some object files, as git does. Ignored files and those above 5 MB are left out, and there is no review outside a git repository.
- **Side question.** `/btw …` is answered from the context of the session, also while fi works, and is not stored in it. The request has the same start as the others, tools included, so that it reads the cache; a call in the answer is not run. Only its cost is stored, as a request with the purpose `btw`.
- **Agents.** The footer counts the [children](#subagents) that work for the session. A report is one line until a click or Ctrl+O opens it. `/agents` lists all below the session as a tree, with those that ended, and Enter opens the log of one, drawn as the conversation is and only to be read. Both are read again from the store every second while they are open, so a log grows by whole entries. `/stop` stops them all.
- **Context.** `/context` shows what fills it, by file and by command, and the size a compaction would leave. The parts are estimates, scaled to what the provider counted.

As in pi, `/resume` opens another session, without sending anything until the next message, `/tree` goes back to any entry of this one, `/model` changes the model from the next prompt on, `/thinking` the effort, as Shift+Tab does, and `/fast` turns fast mode on or off. A message of the user that is gone back to returns to the prompt, to be changed. Only models that take what fi always sends are listed.

Going back in the tree does not change files: it could overwrite what the user did meanwhile. The shell keeps its state too.

## Build order

Each step is done when its check passes. API tests use the SDK's mock client. A crate is created by the step that first needs it, never empty.

1. **Skeleton.** Workspace with `fi-core` and its types, lints, `justfile`, `deny.toml`, CI, `AGENTS.md`. Checks: in CI, `just check` passes on Linux and `just test` on macOS; a line breaking each rule above fails it.
2. **Loop, `fi-store`, `fi-anthropic` with an API key, `fi-runtime`.** No real tool yet. Checks: `fi-core` tests run the loop with a fake provider, fake tools and an in-memory journal, without building Nushell, SQLite or the SDK; a mock conversation with two tool calls produces the expected entries; the loop stops at `max_turns`, and a compaction does not reset the count; the data directory has mode 0700; each request of a mock conversation starts with the whole previous one; the static Linux binaries build in CI; live, `fi "…"` answers a question, and a second turn reads the cache after a change of effort.
3. **`fi login`.** `hyper` serves the callback; it is already in the tree. Checks: a session started with an API key continues with a login, and back; on the mock client, the headers, betas, `system` blocks and tool names equal those pi sends for the same conversation, and each beta appears once; both login methods work; live, with a subscription token, `fi "…"` answers and the cache check of step 2 passes; two fi processes started with an expired token both succeed; `auth.json` has mode 0600.
4. **`fi-nu`.** Checks: a table holding an error, a closure and a duration still prints; a cancelled `^sh -c 'sleep 60 & sleep 60'` returns at once and leaves no process; `^sh -c 'echo out; echo err >&2; exit 3'` reports `out`, `err` and 3; a variable set in one call is readable in the next; two sessions in different directories run at once and each sees its own; every example in the guide runs; `^git log` goes through rtk, while `ls`, `find foo` and `git log | lines` do not, and all of them still work without rtk on the `PATH`; with `ANTHROPIC_API_KEY` set, `$env` and `^env` do not show it; live, the second request of a prompt reports `cache_read_input_tokens > 0`.
5. **`config.toml` and observability.** Checks: a misspelled key is reported by name; after a prompt, the log holds its spans and metrics, and a marker string placed in the prompt, a command and its output appears nowhere in it, even with `FI_LOG=trace`; two processes writing at once leave only whole lines; Clippy rejects a `tracing` span guard held across an `.await`, which would put other tasks' events in the wrong span.
6. **`fi-tools`, `fi-extension`, `AGENTS.md` and retries.** The [system prompt](#system-prompt) gets the instructions, and fi's own prompt a line asking for independent calls in one response. Checks: the prompt is stored once and stays the same after the file changes; `read` on a PDF lets the model quote it; `edit` rejects zero, multiple and overlapping matches and leaves the file untouched; a 1 MB output is cut and its full copy is readable; on the mock client, a call whose input is not valid JSON gets an error result and the session continues; a reply cut in the middle is asked for again and stored once.
7. **Continue, branch, delete, then the lines already shown**, in two pull requests. Checks of the first: `kill -9` during a tool call, then `-c`, gives a request the API accepts; a second process on a busy session fails and changes nothing; `fi -c` alone continues after `max_turns`; after `cd` in one process, the first `nu` result of the next one says that the shell is new; `fi rm` leaves nothing in the store and no file; replayed requests are byte-identical up to the new entry. From here, fi is used to build fi. Checks of the second: reading a file again after a change returns only the changed lines; the state computed from the entries equals the live one, also in a continued session; a file changed between two prompts is named in the note stored with the second one; `write` on a file changed by a command is refused; with `read.skip_shown = false`, every `read` is whole.
8. **`fi-compaction` and `recall`.** Checks: `view` runs over every local pi session, stays within its limit, and its size is recorded in THINKING.md; `just gungraun` reports the cost of `view` and of building the context; live, a session compacted between tool calls finishes its task; compacting twice gives the same text as compacting once at the later point; a prompt sent after the cache has expired compacts from `idle_limit`; `recall` finds a tool output that the view dropped.
9. **Skills.** Their names, descriptions and paths go in the system prompt; the model opens the file with `read`. `trust.json` replaces `trust` in `config.toml`, covers all that comes from a project, and fi asks when it has no answer. Checks: pi's `trust.json` works as it is; the model opens a skill when a task matches its description.
10. **`fi-tui`**, in six pull requests: messages while fi works and the thinking of the model; the UI; the shared shell, folded turns, cache, commands and file names; the tree and the pickers of sessions and models; review; side questions, context and tables. Checks: after the UI ends by Ctrl+D, a panic or `kill`, the terminal is as before; a session of 5,000 entries scrolls and streams at 30 frames a second; each request still starts with the whole previous one, with messages in between; live, the second prompt of a session reads the cache.

    **The database**, in three pull requests between the second and the third: the [schema](#storage) with projects and commits; requests, tool calls and prices; `fi import` for pi's sessions, and search. Checks: a database of the old version opens with all its sessions; the cost of a prompt equals that of its tokens at the listed prices; all of pi's sessions import, and their tokens and costs equal those tokenmtr counts; an imported session continues.

**Pause here.** Use fi for real work, then run the same ten tasks with fi and with pi, on the same model and effort. Fix what counts as a success before the first run, alternate fi and pi on the same day, and check that the instructions were followed, not only that the task succeeded. Compare success, cost, time and the rate of Nushell errors, and record them in THINKING.md. So few tasks only show large differences. If fi makes more Nushell errors than pi, extend the guide. Run fi again with effort `high`, with `compaction.limit = 100000` and with `read.skip_shown = false`, and compare the cost of a completed task, not of a request. Then decide which of the next steps are still wanted.

11. **Web tools.** Checks: live, a question that needs a search is answered with its source; a long page is cut and its full copy is readable; the side request's tokens appear under `purpose = "web"`; both work with `web.model` set to Haiku 5.5 and to Sonnet 5.6.
12. **`fi-mcp`.** Checks: the official `server-everything` lists its tools and `echo` answers; a remote server works after an OAuth login; live, Claude finds and calls a deferred tool, and the next request reads the cache; on the mock client, a turn that ends with `Pause` continues; a session resumes after a server has added and lost a tool; a server that never answers does not block the start.
13. **`fi-acp`.** Checks: in Zed, a prompt streams text and tool calls, cancel stops a running command, and a session started on the command line loads; two sessions run at once and cancelling one leaves the other running; every line on stdout is valid JSON-RPC, even when a command prints.
14. **`fi export`.** Check: an exported session opens in pi 1.12.
15. **`fi-piext`.** One row of its table at a time, starting with tools, then events, commands and dialogs. Checks: `git-clone` from pi-ext clones a repository, and cancelling it leaves no process; an extension that blocks a `tool_call` stops the command; the most downloaded extensions are run in a container, and the result of each is recorded in THINKING.md; without an installed extension, Bun is not started.
16. **`compaction.method = "provider"`.** Check: the same live test as step 8. Drop this step if the view turns out to be enough.

A second provider comes when one is wanted. It is a new crate beside `fi-anthropic`. Try one built on `genai` or `rig-core` before writing a wire format by hand.
