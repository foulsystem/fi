# Why fi is shaped this way

Evidence behind [ARCHITECTURE.md](../ARCHITECTURE.md), gathered since 2026-12-27 from source code, throwaway spikes on macOS and the sessions of pi and fi.

## Where the code goes in existing agents

| Project | Part | Lines |
|---|---|---|
| pi | agent loop (`agent-loop.ts`) | 952 |
| pi | whole `agent` package | 2,562 |
| pi | `ai` (providers) | 31,897 |
| pi | `tui` | 21,074 |
| pi | `coding-agent` | 82,037 |
| rig | `rig-core` | ~107,000 |

The loop is small. Providers, UI and extensions are where size comes from, so those are what fi postpones.

## Nushell runs inside fi

An earlier version of this document said to spawn `nu`, because cancelling an external command did not work in the embedded engine. That was wrong: it works once the call runs as a Nushell background job.

Same source text, cancelled after 1 s:

| Command | Plain embedding | As a job, `job.kill()` | As a job, group kill first |
|---|---|---|---|
| `^sleep 6` | ran 6 s | 1.0 s | 1.0 s |
| `^sh -c 'sleep 6; echo done'` | ran 6 s | 6.2 s | 1.0 s |
| `^sh -c 'sleep 6 & sleep 6; …'` | not tried | 6.2 s | 1.0 s, no survivors |
| `loop { }` | not tried | 1.0 s | 1.0 s |

`job.kill()` kills only the direct child. A grandchild then holds the output pipe open, and the call waits for it. Background jobs give each external its own process group, so killing the group fixes it.

| | Embedded | `nu -c` per call |
|---|---|---|
| Runtime dependency | none | `nu` on `PATH`, any version |
| State between calls | kept | lost |
| Cost per call | under 1 ms, plus the command | ~13 ms, plus the command |
| fi's own commands (`recall`) | defined in the engine | need a config file |
| Unique crates | 470 | 129 |
| Binary, SDK and SQLite included | 42 MB | 6.5 MB |
| Clean release build | 2 min 53 s | 58 s |
| Debug rebuild after an edit | 2 s | not measured |
| Upgrades | internal APIs change between Nushell releases | the command line is stable |

The price is build size and upgrade work, not behaviour. `fi-nu` is the only crate that touches Nushell's, which keeps an upgrade in one place and leaves spawning as a fallback.

### Traps found

| Trap | Fix |
|---|---|
| In a job, output of every statement but the last goes to `/dev/null` | send the stack's stdout and stderr to a file |
| The last external's stderr bypasses that file | `reset_pipes()`, which sends both to it in their real order. `collect_value()` loses that order |
| `try` catches a cancellation and the next statement runs | interrupt and kill again every 20 ms until the call returns |
| `exec` replaces the whole program, and a test run still reports success | hide it, with `exit` and `clear` |
| `print` is in `nu-cli`, so it is missing | define it; write to the log directly, not to `stack.stdout()`, which loses `print` inside `catch` |
| `EngineState::merge_env` changes the directory of the whole process | do not call it: `fi acp` runs several sessions at once |
| `http get` is missing without the `network` feature | leave it out; `^curl` works |

Also checked: `exit 3` returns an error and does not end fi; endless recursion stops at Nushell's limit of 50; `input` and `^cat` do not wait on the terminal. **Not checked:** a builtin that blocks and ignores the cancel signal. The 2 s rule in the design is there for that case.

`nu --mcp`, also tried: a command that exited 3 came back as `isError: false` with no exit code, so a failing `cargo test` would look fine.

## Does Claude write Nushell well?

Replacing bash rests on it, so it was measured on 2026-12-27, on your pi sessions, where the `bash` tool runs Nushell:

| Model | Shell calls | Syntax errors | Runtime errors |
|---|---|---|---|
| Opus 5.6 | 2,389 | 1.0% | 1.9% |
| Opus 5.5 | 68,847 | 1.3% | 2.2% |
| Fable 5.2 | 1,512 | 1.5% | 3.0% |
| Sonnet 5.5 | 8,453 | 4.1% | 1.9% |

Yes for the models fi targets. Read the table with these limits:

- Runtime errors include ordinary failures, such as a missing file.
- Any call made with real bash lowers the rates.
- 930 failures are left out: the rtk extension had put a bash `export` before the command, so the model did not cause them.
- pi's tool comes with a long guide. fi's is shorter and untested, so its rates may be higher. On 2026-12-31, 153 of 3,154 `nu` calls of fi had failed (4.9%), over a third of them only because a command returned an exit code other than 0.

**The guide is built from these errors**, not from a general introduction. The most frequent ones a guide can prevent:

| Error | Count |
|---|---|
| Backslash in a double-quoted string, as in `"\."` | 455 |
| `2>&1` | 211 |
| Missing column | 154 |
| `o+e>\|` after a builtin | 73 |
| `ls` with a pattern that matches nothing | 41 |

One trap never shows up as an error: `'text' > file` compares, prints `false` and writes nothing. The guide's claims were run on Nushell 0.118.

Left out on purpose: Polars and `http`, which fi's build does not include, and the rules for writing scripts in your `INSTRUCTIONS.md`, which suit a skill.

**`max_turns = 200`** comes from the same sessions: of 7,956 prompts, half took 7 turns or fewer, 99% took 119 or fewer, and 18 went over 200.

## NUON rather than TOON

Confirmed by you on 2026-12-27. Counted again on 2026-12-30 with Claude's own tokenizer: `/v1/messages/count_tokens`, for Opus 5.6. Tokens of nine real Nushell results, written with `to json --raw`, `to nuon` and the TOON command line:

| Sample | JSON | NUON | TOON |
|---|---|---|---|
| `ls` | 1,016 | 787 | **755** |
| `ls \| select name size` | 335 | 269 | **216** |
| 100 `.rs` files | 6,033 | 4,944 | **4,745** |
| `ps \| first 50` | 3,366 | 1,926 | **1,637** |
| git log, 50 rows | 2,844 | 2,306 | **2,159** |
| `open Cargo.toml` | 1,996 | **1,841** | 2,090 |
| its `workspace` key | 1,892 | **1,750** | 1,991 |
| list of names | **138** | 148 | 139 |
| `sys host` | 107 | 106 | **101** |
| **Total** | 17,727 | 14,077 | **13,833** |

- **NUON stays.** The two are 2% apart in total, and both save about 20% on JSON. The first count put NUON 11% ahead of TOON, but with the `o200k` tokenizer and with larger nested samples.
- TOON is smaller on tables, by 4% to 20%, and larger on nested data, by 14%. Using the smaller of the two for each result would save 5% more than NUON alone, for a dependency, a rule, and a second format for the model to read.
- NUON keeps types such as `139158b`. TOON is made from JSON, which loses them.
- TOON's own README says compact JSON often wins on nested data. rtk uses it only for uniform flat arrays, and only when the result is shorter than minified JSON.

Limits: one run of nine samples, on one model. Whether Claude reads one of them better was not measured. TOON publishes accuracy benchmarks (72.2% ±2.8 against 69.0% ±2.9 for compact JSON, overlapping); I found none for NUON.

**Encoding is a small lever either way.** On Opus 5.6, 1,000 tokens of tool output cost $0.005 to cache, then $0.0002 per later turn. Saving 13% of that is worth far less than not sending 60 KB of log, so the output limit comes first.

### Settings, checked against `nuon` 0.118

Your Gemini notes, tested:

| Claim | Result |
|---|---|
| Durations come out in nanoseconds | True. But Nushell's own exact form (`2ms 234µs 567ns`) costs more tokens: 891 against 693 on a 40-row table. So fi rounds, for readability rather than savings |
| Closures, blocks, globs and errors fail without `serialize_types` | True for closures. Globs always work. **Errors and custom values fail even with it on**, so fi rewrites them first |
| Keep the commas | Agreed for readability. Not measured |
| Raw strings save more than dropping commas | They save nothing here: 0% to 2% more tokens. fi uses them so that text copied into `edit` is not escaped |
| Keep tool input in JSON | Yes |

What does save tokens is `ToStyle::Raw`, which removes spaces: 3% to 13% on six samples. `o200k` tokenizer again.

## Lessons from rtk

rtk (1.4.0) filters command output with a hand-written filter per command. On the Nushell repo:

| Command | Raw bytes | With rtk |
|---|---|---|
| `git log -20` | 69,310 | 5,005 |
| `git status` | 63 | 55 |
| `ls crates` | 655 | 655 |

**Taken:** filter once, before output enters the conversation, so the cache holds; never send more than the original; always say where the full output is.

**Integrated**, decided by you on 2026-12-27, and moved to `fi-extension` on 2026-12-28: `fi-nu` only says where the commands are, and fi works without rtk. An earlier version of this document left it to a line in `AGENTS.md`, because `rtk rewrite` reads bash and does not know Nushell's builtins:

- `find foo` becomes `rtk find foo`: a text filter turned into a file search.
- `ls` becomes `rtk ls`: a table turned into text.

The 930 failures above have the same origin: the rtk extension put a bash `export` before the command. Nushell's parser removes the problem, because it knows which words are external commands. Tried with rtk 1.4.0:

| Command | Runs as |
|---|---|
| `^git log -20` | `rtk git log -20` |
| `cd /tmp; git status` | `cd /tmp; rtk git status` |
| `git commit -m "a; b"` | `rtk git commit -m "a; b"` |
| `ls`, `find foo`, `git log --oneline \| lines`, `git diff o> d.txt`, `let r = (git status \| complete); $r` | unchanged |

Exit codes and stderr come through, and killing the process group leaves nothing behind. Asking rtk adds 13 to 18 ms per command.

**What to expect:** in a sample of 2,931 shell calls from your pi sessions, 20% contain a command that would go through rtk, and those calls hold 13% of the shell output. That is the most it can act on, not what it saves: `git log -3 -p` came out unchanged. Output piped into Nushell is left alone.

**Not extended to `print (^cmd)`**, measured on 2026-12-31. Nothing in a script reads that output either, and the parser can find it. In the 492 `nu` calls stored so far, it reached 73 more commands:

- Of the 48 replayed ones that rtk takes, 47 printed 19 kB, which rtk made 16 kB. Almost all of that came from one `git log` with commit messages, cut with 56 lines hidden. The other one is a diff of 128 kB, made 27 kB: fi's own limit shows 16 kB of either.
- Of the diffs of 7 commits, the 4 under 20 kB lost 3% to 10%. The 3 larger ones lost 27% to 37%, and with it 27% to 46% of their added lines.

**Why a process and not a library:** the `rtk` crate exposes only its command line entry point, and says it is "an application, not a library API".

## Lessons from rig

**Taken, the replay rule.** `rig-core` puts all history conversion in one function (`completion/history.rs`, `adapt`): a turn from the same model keeps its original provider items, any other turn is rebuilt from neutral fields. rig stores both forms and a fingerprint to detect drift. fi also stores both, but writes them once from the same response and never changes them, so it needs no fingerprint.

**Taken, shell details.** No editor, no pager, and long output saved to a file the model can read. rig's default tools are also `read`, `edit`, `write` and a shell, the same four as pi.

**Not used as the Claude layer.** `rig-core` alone brings 102 crates, and I found no use of on-demand compaction or per-message effort in its Rust code. The official SDK covers both. An assistant message with an unknown block type and signed thinking came through SDK parse, store and replay unchanged.

**Kept in mind for the second provider.** One crate built on rig could cover many providers at once. So could [genai](#other-projects-reviewed).

## Compaction: VCC by default

The first design used Claude's own compaction, for two reasons:

- It is one request parameter, with no code to maintain.
- A summary written by the client invalidates the thinking in any turns kept after it.

The second reason disappears because fi keeps no turns. The first still holds, but a view over SQLite entries is a small function, and it brings what the API cannot: no cost, no wait, the same result every time, and it works with every provider.

[pi-vcc](https://github.com/sting8k/pi-vcc) reports a median of 1 ms and a 97.6% size reduction over 1,884 sessions (its own figures).

**What the view should contain.** [A study](https://arxiv.org/pdf/2611.38421) resumed one real session many times and counted how often the agent kept the direction it had already chosen:

| Compaction | Kept direction |
|---|---|
| none | 15 of 15 |
| transparent-compact-pi | 24 of 35 |
| pi's model-written summary | 13 of 35 |
| pi-vcc | 12 of 35 |

All of the last three lose something, and pi-vcc did no better than a summary. The best one keeps user messages and visible assistant text verbatim and in order, reduces tool calls to one line, and says what was removed. fi's view follows that. It is also less code than pi-vcc's sections and ranking. From pi-vcc, fi takes numbered entries and recall.

Limits of that study: one session, mostly one local model (Qwen3.8-27B), written by the authors of the winning tool. Claude's API compaction was not tested, so `compaction.method = "provider"` stays available for comparison.

**billion-context.** [It](https://github.com/ranxianglei/billion-context) is a proxy that lets the model fold parts of the conversation into summaries and unfold them later.

- **Not built in.** It replaces ranges in the middle of the history. fi never edits history, because on recent Claude models a thinking block is tied to everything before it. Its docs insist on keeping thinking blocks byte for byte; I found nothing in them about that tie.
- **Usable without code.** The SDK reads `ANTHROPIC_BASE_URL`, so fi can be pointed at the proxy. Not tested.
- **What its numbers suggest.** In a 1,500-question evaluation in its repository (DeepSeek V4.1 Flash, not Claude), code search was slightly better than with full history (F1 0.310 against 0.293) at 58% less cost, but exact lookups fell from 69% to 27%. Summaries lose details, which is why fi has `recall`.
- **What its paper adds.** Most of the drop in repeated reads (62% of 63%) also appeared with instructions and message numbers alone, without any compression. So the view's header and entry numbers deserve as much testing as its content.

**Why its own crate.** `fi-compaction` takes borrowed items and returns text. It needs no dependency, so it can be run over the 494 pi sessions on this machine in a build of seconds instead of minutes. That matters because the view's format is the part most likely to need tuning. It is named after the job, not after VCC, so that other algorithms can be tried beside it on the same sessions. Recall stays in `fi-runtime`: it is a query on the database, not part of the view.

It shares an idea with pi-vcc, not code or format, and it is not published until something else uses it.

**Size.** `view` over your 496 pi sessions, each taken whole, with the limit of 160 KiB:

| | |
|---|---|
| Median | 36 KiB |
| 90% are below | 144 KiB |
| Leave something out | 46 sessions |
| Lose messages of the user | 3 sessions |
| Slowest | 3.4 ms |

An estimate before that gave 44 sessions that lose messages of the user, when room was given from the newest entry back whatever its kind. That is why what the user said gets room first.

**Only the last 100 calls**, and 100 KiB instead of 160, since 2027-01-01. In long sessions the lines of old calls took most of the view: 77% in the 52nd compaction of one session, which left out 140 of the 240 texts of the model. The same compactions rendered again, with the tokens of the context after them (0.51 for each byte of a call, 0.39 for the rest, within 2,500 of what 76 real ones took):

| Calls | Limit | Tokens, middle case | Most | Texts kept in the last one |
|---|---|---|---|---|
| all | 160 KiB | 74,000 | 76,000 | 100 of 240 |
| 200 | 100 KiB | 45,000 | 48,000 | 227 of 240 |
| **100** | **100 KiB** | 37,000 | 45,000 | 240 of 240 |
| 50 | 100 KiB | 33,000 | 44,000 | 240 of 240 |

- **What old calls are good for:** the files they name. Of the files named again later, 92% were in the last 100 calls, and 96% in the last 200. `recall` finds the others.
- **Cost:** the input of that session, replayed, costs 33% less, and still 19% less if each compaction makes the model read 20,000 tokens more. Three shorter sessions gain less than 8%, as their views were small already, and lose it if the model reads 10,000 tokens more.
- **What it loses:** of 542 sessions, 4 lose messages of the user instead of 3.
- **Not measured:** whether the model works as well from the smaller view.

**PENpi-bench.** [It](https://github.com/penfieldlabs/PENpi-bench) (read at `75029d9`) asks for exact facts after the context was cut, 20 sessions for each agent. PENpi drops old messages without a summary and lets the model search them; pi summarises:

| | Facts recalled | Cost |
|---|---|---|
| PENpi, search | 159 of 160 | $4.54 |
| pi, summary | 45 of 160 | $4.18 |

- **What fi takes from it.** Keep what the user said, make everything else searchable, and say so in the header. PENpi's one miss came from a search that showed the 10 newest of 11 matches, so `recall` has no such cap.
- **Its limits.** Made-up facts, one model (DeepSeek V4.1 Flash), a window lowered to 200k tokens, and written by the authors of PENpi. Both agents did about as well on its small coding tasks. In another of its studies, pi with its full window of 1M recalled everything, at 57% more cost.

**Live checks**, on 2026-12-28 with a subscription:

- With `limit = 20000`, a session that reads eight files was compacted after the sixth, from 23,547 tokens to 7 KiB. The model used `recall` unasked for the codes it had read before, got all eight right, and followed an instruction given at the start.
- With a cache of 5 minutes and `idle_limit = 20000`, a prompt sent at once compacted nothing, and one sent after 310 s did.
- `recall` first showed the results of six `read` calls without their files, and the model had to go by position. Each result is now under its call.

**Lost either way:** reasoning. A decision that Claude made only in its thinking does not survive.

**API compaction, unverified:** what must follow its block when compacting between tool calls. The documented examples continue with a user message.

## Prompt cache

Simulated on your pi sessions: 116,688 Claude requests in 481 sessions, from their timestamps and token counts. Costs count input only, in millions of uncached input tokens, at the prices of Opus 5.6 (read 0.05x, write 1.25x for 5 minutes and 2x for 1 hour).

**How long to keep it:**

| | Cost |
|---|---|
| no cache | 13,884 |
| 5 minutes | 1,696 |
| 1 hour | 1,572 |

1 hour is 7% cheaper overall, because 3,090 requests came 5 to 60 minutes after the previous one and would have written everything again. But 5 minutes was cheaper in 291 of the 481 sessions, the short ones, hence the setting.

**5 minutes, refreshed.** Simulated again on 2026-12-31, output included, on 425 requests of fi and 118,840 of pi: a cache of 5 minutes, refreshed up to 6 times, costs 19% less than 1 hour on the sessions of fi and 9% less on those of pi. The refresh needs fi to keep running, so it is for the UI only. On the subscription, how the limits count a write is not known.

Checked with a login and thinking on, on a prompt of 7,590 tokens: a request with `max_tokens: 0` is accepted, but not streamed. It gave no output token and wrote nothing. Refreshed after 285 s, the cache was read in full after 9 minutes; without a refresh, it was lost.

**When to compact**, with the 1-hour cache and a view of one eighth of the context:

| Limit | After a pause of 1 hour | Cost | Compactions |
|---|---|---|---|
| 300k | same | 1,558 | 476 |
| 200k | same | 1,220 | 823 |
| 200k | 100k | 1,063 | 945 |
| 200k | 50k | 1,003 | 1,117 |
| 150k | same | 1,032 | 1,172 |
| 100k | same | 845 | 1,911 |

This table is not comparable with the first: it replaces your real compactions with simulated ones.

Compacting from 100k after a pause saves 13% for 15% more compactions, so it is in the design. With a view of one quarter, the saving is the same. A lower limit always looks cheaper here, because the simulation ignores what a compaction loses and the model must read again. So the limit stayed at 200k until that was measured.

**What is read again**, measured on 2026-12-31 on 17 compactions in fi's own sessions: the 10 responses after one read again about 50 KB that had been read before it, against 1 KB elsewhere. That is about $0.13 on Opus 5.6. Simulated on five of those sessions, with the 5-minute cache, against 200k and 100k after a pause:

| Limit | After a pause | Cost | With what is read again | Extra compactions |
|---|---|---|---|---|
| 150k | 75k | 6% less | 4% less | 5 |
| 100k | 50k | 11% to 12% less | 5% to 6% less | 18 |

The requests that read again are not counted, so the gap between the two is smaller still. fi compacts from 150k, or 75k after a pause. The context after a compaction is [at most about 45,000 tokens](#compaction-vcc-by-default), well below both.

**Why one breakpoint is enough inside a session.** Anthropic looks back 20 blocks for an earlier entry, and a run of tool calls or of results counts as one block. A turn adds two or three.

**Between sessions** it is not. Measured on 2026-12-28 with a subscription login, on the first request of a second session, of about 5,130 tokens:

| Breakpoints | Read from the cache |
|---|---|
| at the end only | 0 |
| also after the tools | 1,774 |
| also after the system prompt | 5,049 |
| the same, in another directory | 1,774 |

Per new session within the hour, that saves about 4 cents on Opus 5.6, and more with long instructions or many skills. The first system block of a login has a fingerprint of the first message. Prompts with other fingerprints read the same tokens, so it does not get in the way. A session started before this change went on from its cache.

**Replaying through the SDK is stable.** A stored response, including an unknown block type and unusual numbers, gave the same JSON on every replay, and each request started with the whole previous one. The SDK does rewrite numbers once (`1e2` becomes `100.0`), before the response is stored.

**Verified** on 2026-12-27 with a subscription login: `just live` passes, so the second turn reads the cache after a change of effort. Extra usage did not go up.

**Continued sessions**, on 2026-12-28 with Sonnet 5.6: `fi -c` in a new process reads the cache, also after a change of effort, after `kill -9` during a command, and on a branch. After a change of model, nothing is read and fi says about how many tokens that cost.

## Retries

Measured on your pi sessions: how long requests kept failing before one succeeded, without a new message from you.

| Failure | Runs of errors | Recovered | Half within | 90% within |
|---|---|---|---|---|
| 429 | 1,576 | 1,565 | 7 s | 16 s |
| 5xx | 42 | 17 | 11 s | 27 s |
| Connection lost or timed out | 25 | 17 | 8 s | 69 s |
| 429, monthly spend limit | 15 | 0 | - | - |

The times include the answer that followed. Many of the runs that did not recover ended after one error, so they say little about waiting longer.

8 tries with fi's delays last 2 to 3 minutes, which covers these. The SDK's default, 2 tries within about 1.5 s, does not. A [spend limit](https://platform.claude.com/docs/en/api/rate-limits#reaching-your-spend-cap) is not retried: it lasts until the next month. The SDK takes it for a rate limit, so fi tells it by its error code.

When a window of a subscription is used up, `retry-after` should give the time to its reset, and fi stops for that. Claude Code's own mock of the API does so; no real response was seen.

**A silent stream** is given up after 90 s, where the SDK waits 300 s. The TCP keep-alive of the SDK notices a dead connection after about 105 s, but not a stream that stalls on a live one. Time between two chunks of a response, measured on 2026-12-31 with a login, on Opus 5.6:

| Turns | Length | Longest silence |
|---|---|---|
| 4 that think, effort `high` | 5 to 38 s | 1.8 s |
| 4 that think, effort `xhigh` | 6 to 51 s | 1.9 s |
| 2 that write a file of about 400 lines with one call | 46 and 54 s | 1.6 s |

The limit is 47 times the longest silence, and not less: one that is too short throws away a response already paid for, and asks for it again. These are 10 turns of one morning, all without a fallback to another model.

## The size of images

`read` takes an image of at most 3,000 px a side. The [docs](https://platform.claude.com/docs/en/build-with-claude/vision#request-limits) advise that for a request with more than 20 images, where the usual limit of 8,000 px does not hold. An entry is never changed, so one accepted long ago would block the session when the 21st arrives. A full-screen 4K screenshot is 3,840 px wide. Nothing is lost: Claude scales a larger image down to 2,576 px at most.

**Checked** on 2026-12-31 with a login: Opus 5.6 accepted 21 images of 3,000 by 10 px. The 2,000 px that other agents use no longer holds.

**`imagesize`** reads the width and height: MIT, no dependency, only four of its formats built. Its code for those four was read at 0.15.0: no `unsafe`, nothing that panics, and no loop without progress. It replaces about 50 lines, most of them for JPEG and the three kinds of WebP.

**Left out:** a damaged image or a PDF with a password can still block a session.

## Another model after a refusal

Decided on 2026-12-31, from the [documentation](https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback/server-side-fallback/responses). None of fi's own 637 requests was refused, so no real fallback was seen: the tests use the responses of the documentation.

- **`"default"`, not a list.** Anthropic picks the model by the kind of refusal, and there is no list to keep.
- **On every request, with a key or a login.** The API then sends later turns straight to the model that answered, for about an hour. Tried live with a login: it takes the field on Opus 5.6 and Sonnet 5.6, after a change of effort, on a refresh, and on Opus 4.8, which has no fallback models. The cache is still read.
- **What it does not do.** On Opus 5.6 and Sonnet 5.6, refusals in `general_harms` and `reasoning_extraction` never fall back. The first turn of another model writes the prompt to its own cache, less what the API credits.
- **Whether a refusal is billed** is in no field. fi follows the [pricing page](https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback/pricing): always after some output, else by category. That list can change.
- **A declined prompt stays in the context**, though the API may then decline every later one: it can come after many calls whose work is worth keeping. fi says how to go back or change the model instead.

## Lines already shown

Asked by you on 2026-12-28, after [pi-readcache](https://github.com/Gurpartap/pi-readcache). Simulated on your 496 pi sessions, as the share of the context that would not be sent, each byte counted once per request that carries it. The first figure cuts the context at about 200k tokens, as fi will; the second keeps it until pi compacted.

| What a second `read` leaves out | Context saved |
|---|---|
| all of it, if nothing changed | 0.5% to 0.8% |
| the same, and sends only the changes otherwise, close to pi-readcache | 0.6% to 0.9% |
| any line shown at the same number, whatever the ranges read before | 1.7% to 2.8% |
| **any line shown before, at any number, in runs of 5 lines or more** | **2.7% to 4.3%** |

The last two also count the text of `write` calls as shown. Files printed by shell commands are not counted.

**Against pi-readcache:** it keeps hashes and copies of files, and adds a `readcache_refresh` tool. fi computes the state from the entries, and the same `read` again returns everything.

**Not measured:** whether relying on text far back in the context makes the model work worse. Hence the setting.

**`similar`** compares the lines: Apache-2.0, no dependency. 3,000 lines with three changes take 0.1 ms, and two files of 20,000 lines with nothing in common 7 ms.

**Verified** on 2026-12-28 with a subscription login and Sonnet 5.6, on a file of 400 lines:

- After a command changed one line, the result of that command held only this line, and the model answered from it without reading again.
- A line added between two prompts was named in the next message. That request wrote 96 tokens to the cache and read 5,857.
- A `write` over a change the model had not seen was refused. It read the file, which left out 401 of 402 lines, and wrote again.
- The model first took a note for text the user had pasted. The description of `read` now says that fi adds it, and the model then named fi as its source.

**No file watcher.** Files are looked at after a `nu` call and before a `write`, which is when it matters.

## Fewer tokens

From 117,000 Claude requests of your pi sessions: 40% of the cost is reading the cache, 40% writing it, 20% output. Estimates, which overlap:

| Idea | Saving | Verdict |
|---|---|---|
| Ask for independent calls in one response | up to 9% of the total | done, one line of the prompt. 86% of the turns with tools made one call, and each request reads 114k tokens again on average |
| Lower effort | not measured; thinking is 35% of the output | `medium` by default, see [Effort](#claude-code-and-its-sdk) |
| Compact at 100k tokens instead of 200k | 21% of the input, without what must be read again | no: what is read again takes half of it. 150k instead, see [when to compact](#prompt-cache) |
| 5-minute cache, refreshed up to 6 times | 13% of the input if fi keeps running, about 1% with one prompt per process | done in the UI |
| Output limit of 8 KiB instead of 16 | measured again on 2026-12-31: 26% of the tool output of fi and 13% of that of pi, simulated as 13% and 3% of the cost, without what must be read again. It cuts 3 in 10 outputs of fi | done, except for `read`, where the model chose the range |
| Clear old tool results through the API | costs 11% to 30% more, since it rewrites the cache | no |
| Keep the 1-hour cache warm during pauses | at most 1.7% | no |

Web side requests stay under 100,000 tokens: above, Haiku 5.5 costs 5 times more.

## Storage formats

You asked on 2026-12-28 for `fi-store` not to depend on its format, and it had two, SQLite and JSONL. You dropped JSONL on 2026-12-29: each new table would have had to be built twice, nobody used it, and `fi entries` still prints a session as JSON lines.

NUONL was not an option for storage: `native` has to keep its bytes, and it turned `12345678901234567890` into `1.2345678901234567e+19`.

## Database

You asked on 2026-12-29 for projects, commits, exact times, tokens for each message, more metrics, and pi's sessions. The [design](../ARCHITECTURE.md#storage) also took ideas from [tokenmtr](https://github.com/spnngl/tokenmtr), Claude Code and opencode.

**What was lost before.** Model, stop reason and tokens were already in the JSON of each reply. Durations and request ids were only in the log, which is kept for 14 days. Failed and cancelled requests, commits and prices were nowhere.

**Tokens of a message.** Measured on 496 pi sessions, 991 MB:

- The difference between two requests gave a usable size for 112,815 of 115,529 pairs. It was 0 or less for 1.6%.
- For tool results of at least 400 bytes, one token is 2.24 bytes. That single ratio has a median error of 11%, against 44% for the usual 4 bytes. Models before Claude 4.7 use an older tokenizer: 2.94.
- Counted on 2026-12-30 with `count_tokens` for Opus 5.6: 2.7 to 2.9 bytes for Rust, 2.6 for Markdown, 2.0 for NUON, 1.9 for `Cargo.lock` and 1.8 for a list of paths. So `/context` shows source files up to about 30% too large beside tool results, and lists of paths about 20% too small. Its total is what the API counted. An exact count would take one request for each piece, so fi does not call `count_tokens`.
- Unknown is null, not 0, which would lower every average.

**Projects.** Your 213 pi directories come from about 63 remotes, and 140 no longer exist. tokenmtr knows all 140, 125 of them with a remote. You proposed a `rename` column for a project that moved. `project_location` does that for several moves, several clones and a renamed remote.

**Tables shared by providers.** You proposed a table for each provider. That would mean a change of schema for each new one, and `fi-store` would have to know them. What only one provider has is in `model.details`, as JSON.

**Models.** Anthropic's list works with a subscription login: 18 models in 0.3 s, with context, effort levels and retirement, but without prices. fi ships the prices. tokenmtr downloads a public list, which is more code and more network than fi needs.

**Machines.** You asked on 2026-12-30 for the machine of each session, with [machine-uid](https://github.com/Hanaasagi/machine-uid), to compare several and to prepare for Postgres.

- A column of `session` is enough: a session needs its directory and its saved outputs, so it stays on one machine.
- The id is stored as the system gives it, which was your choice over a hash, so that it matches other tools. Its documentation asks to keep it confidential: think of it before a database is shared.
- Debian and Alpine images have no id. Those of Ubuntu and Fedora have an empty file, which the crate returns as an id. fi stores no machine then, else all such containers would be one.
- With Postgres, `project_location` will need the machine too: one path can be two repositories on two machines.

**Builds.** The version was stored once for each session and is always `0.0.0`. Each request now has the version and the commit of fi, so that the cost before and after a change can be compared.

**Search.** 23,470 texts of pi's users and models, 16.6 MB:

| FTS5 table | Size | Built in | Search |
|---|---|---|---|
| **without a copy of the text** | 9 MB | 0.2 s | 1.4 ms |
| with a copy | 30 MB | 0.2 s | 0.3 ms |
| any part of a word (trigram) | 51 MB | 1.2 s | 1.3 ms |

**Git.** You asked on 2026-12-30 to read repositories with a library instead of the `git` command, first with [jj](https://github.com/jj-vcs/jj)'s, then with `git2`. Compared on the 1,047 repositories of your `~/src`:

| | `git` | `git2` | `gix`, which jj uses |
|---|---|---|---|
| New packages | none | none, Nushell brings it | 73, and 112 for `jj-lib` |
| What is checked out, median and 99% | 42 ms, 0.58 s | 7 ms, 0.49 s | not measured alone |
| Not read | none | 1 in the reftable format, 1 too slow | 2 |

- `jj-lib` opens only a directory that has a `.jj`, and fi must not create one.
- For everything else the two versions of fi gave the same project, languages and commit, but for the spaces in one subject.
- `git2` counts files that a sparse checkout leaves out as deleted, and untracked files of a submodule as changes. fi corrects both.
- libgit2 does not read the reftable, SHA-256, split index and sparse index formats. Reading SHA-256 needs an unstable feature. Partial and shallow clones work.
- It runs no filter, so a file of Git LFS that was touched but not changed counts as changed until the next `git status`.
- A thread cannot be killed as a process can. One that takes too long goes on until it ends or fi does, and no other is started.

**The import, tried on 2026-12-30** on a copy of the database, with your 496 pi sessions (1.04 GB):

| | |
|---|---|
| Time, first and again with nothing new | 14.5 s, 5.7 s |
| Peak memory | 64 MB |
| Size of the database | 613 MB, of which 577 MB of entries |
| Entries, requests | 239,334 and 127,509, of which 2,142 failed |
| A search | 18 to 34 ms |

- **Against tokenmtr:** the same 491 sessions with usage, and totals within 0.1%: $8,635.73 against $8,637.43 as pi recorded them. 18 sessions differ. In the 8 looked at, tokenmtr counts some requests that keep the cache warm twice, and pi's files hold them once.
- **Estimated tokens of a reply are too low.** For replies without visible thinking, the median is 0.69 of what the API counted, and 80% are between 0.39 and 1.01. Part of it may be thinking that pi's files do not show. Good enough to compare entries, not to compute a cost.

**Left out:** files touched by each session, which the entries already tell; a rating of sessions; embeddings; compression; quotas, budgets and currencies, which tokenmtr handles.

## Release build

Compared with foulwaf, on the static arm64 build with Nushell linked in, in Docker on this Mac:

| | Result | In fi |
|---|---|---|
| mimalloc, static Linux | `par-each` over 20,000 rows: 43 ms against 155 ms. JSON: 29 ms against 36 ms. Small commands and sorting: no clear change. Peak memory 67 MB against 23 MB | yes |
| mimalloc, macOS | tables 15.6 ms against 18.3 ms, JSON 14.8 ms against 18.0 ms, `par-each` 14.8 ms against 15.5 ms, small commands the same. Peak memory 32 MB against 25 MB | yes |
| `strip = true` | 51 MB instead of 73 MB | yes |
| mold | rebuilding `fi` after an edit: 60 s, against 58 to 75 s with the default linker | no longer: zig links since 2026-12-28 |
| Thin LTO | 53 MB, larger than without, and 870 s to build against 572 s | no |
| Fat LTO, as in foulwaf | the build failed after 19 min, cause not looked into | no |

One run each on Linux and four on macOS, so small differences mean nothing. The time of a rebuild goes into compiling, so the linker changes little here. `just musl` fails if the binary is not a static PIE or has no mimalloc.

## What the slow checks found

You asked on 2026-12-28 for foulwaf's checks in fi. An earlier version of this document had rejected them, since fi has no `unsafe` and no parser that faces attackers. On their first run:

| Check | Result |
|---|---|
| `just fuzz externals` | a run of form feeds counted as an external command. Harmless, fixed |
| `just fuzz externals` | each unclosed `(` doubles the time and memory of Nushell's parser: 18 take 0.34 s and 700 MB. Balanced ones cost nothing up to 18, the deepest tried |
| `just fuzz entry` | nothing in 13 million inputs |
| `just careful` | nothing |
| `just rapx` | many double frees and uses after free, in a workspace that forbids `unsafe`: taken for false alarms, not checked one by one |

**Known limit:** a command with more than about 20 unclosed parentheses can exhaust the memory, and a cancel does not stop the parser. fi does not guard against it, because no real command looks like that. The fuzz target skips such inputs.

## Crates

Decided by you on 2026-12-27: several reusable crates with a tiny `fi-core`. This replaces the earlier plan of one crate plus `fi-compaction`.

How pi splits the same parts (`aa64e75f30`, TypeScript under `src`):

| pi package | Files | Lines | In fi |
|---|---|---|---|
| `pi-ai`: types, every provider, login | 234 | 31,897 | types in `fi-core`, one crate per provider |
| `pi-agent-core`: the loop | 6 | 2,562 | `fi-core` |
| `pi-coding-agent`: tools, sessions, compaction, CLI, UI | 269 | 81,995 | `fi-tools`, `fi-extension`, `fi-nu`, `fi-store`, `fi-compaction`, `fi-runtime`, `fi` |
| `pi-tui` | 47 | 21,074 | `fi-tui` |

What fi takes: the loop as its own small package, apart from the application.

What fi changes:

- **Direction.** `pi-agent-core` depends on `pi-ai`, so using the loop installs the Anthropic, OpenAI, Google and AWS SDKs. In fi, `fi-core` owns the types and providers depend on it.
- **Sessions.** The session files that `pi` writes are handled inside `pi-coding-agent`, the application. In fi they are a crate.

Three consequences:

- **`Provider` is a trait, no longer an enum.** A crate cannot list providers it does not know. The enum moves to `fi`, where the list is closed.
- **Turns are stored in neutral form too.** Before, the neutral form was computed from `native` when needed, which requires the code of the provider that wrote it. The price is storing the text twice.
- **Three crates do not use `fi-core` at all** (`fi-nu`, `fi-tools`, `fi-compaction`), so they work in a program that is not an agent.

No crate is published until someone outside fi wants one: publishing means keeping an API stable.

**`fi-runtime`**, your suggestion, holds what the command line and the UI would otherwise both need: prompt, tools, recall and compaction. `fi` keeps arguments, paths, provider choice and printing. Another program can embed a full session without fi's command line.

## Hooks of an extension

The first version of `fi-extension` exported rtk, and `fi-runtime` called it by name. You asked on 2026-12-28 for extensions that the runtime knows nothing about, as in pi.

pi has more than 30 events. Handlers run in order, each sees the changes of the one before, and pi skips an event without a handler. fi has six hooks, chosen from what popular pi packages use (counts of 86, see [below](#pi-extensions)):

| fi | pi | Packages |
|---|---|---|
| `system` | `before_agent_start` | 47 |
| `tool_call` | `tool_call` | 28 |
| `input`, `tool_result`, `end` | `input`, `tool_result`, `agent_end` | not counted |
| `command` | none: extensions rewrite the whole bash command in `tool_call` | - |

- **`command` is fi's own.** Rewriting a whole script is what broke rtk under Nushell. This hook gets one external command that the parser found.
- **`system` runs once per session**, while pi's event runs before each prompt: a later change would lose the cache.
- **Left out:** `session_start` (64 packages), since an extension is built when fi starts; `context` and `before_provider_request`, which rewrite earlier messages; the events of a stream, which are for drawing.

**Tools from extensions**, agreed on 2026-12-28. Before, `fi` was to list every source of tools in an enum. An extension that brings its own tools makes that list useless, and `fi-piext` becomes a layer over `fi-extension`. Adding and replacing follow pi: the tool of an extension replaces the built-in one of the same name, and between extensions the first wins. The `nushell` extension of pi-ext replaces pi's `bash` that way.

**Verified** on 2026-12-28 with a subscription login and Sonnet 5.6, in a scratch project: fi read a PDF and quoted it, edited a file, followed the project's `AGENTS.md`, and rtk shortened `git status` and `git diff` through the `command` hook. The model asked for its two independent reads in one response. The three requests after the first read 9,277 tokens from the cache and 6 at full price.

## Searching files

The model runs `rg` through `nu`. In 91,832 shell calls of your pi sessions, about 21,600 name `rg` and 11,700 `grep`.

**ripgrep's code in fi, rejected** on 2026-12-28. Only its search engine is a library; its options belong to the program, so fi would have to write them again. It is not faster: 33 to 66 ms on Nushell's repository, against 39 to 46 ms for the program.

**Without `rg`**, Nushell's own `idx` does it, and is already compiled in. It gives the same number of matches. Indexing and searching in one call takes 58 to 76 ms on Nushell's repository and 184 to 295 ms on pi's.

The guide asks for a new index each time, and fi starts none itself, for three reasons:

- **The watcher is late.** Right after a file was replaced, a search returned its new line cut at the old length, and missed a new file. Both were right between 0.1 and 0.5 s later. An `edit` and a search in one response would fall in that gap, and `idx` has no command to update one file.
- **One index per process.** A second session that searches gets the files of the first one, without an error.
- **Most sessions would not use it**, since `rg` is there.

`idx search` stops at 50 matches unless told otherwise, and does not say so: hence `--limit`.

## Diesel

You asked on 2026-12-28 for Diesel instead of `rusqlite`, because the store will also support PostgreSQL. For SQLite alone it would not pay: 11 more crates for about 15 short queries. With two databases, the queries are written once and checked against the schema when compiling.

- **Same database.** The schema and `user_version` did not change, and each version opens what the other wrote. Diesel's own migrations are not used: existing databases do not have its table.
- **Same speed**, for 600 entries of 7 kB: about 80 µs for an append and 12.5 ms to read the context, with both.
- **Still SQL:** the recursive query of the context, which Diesel's query builder cannot write, `vacuum` and the pragmas.
- **PostgreSQL was tried** on a small program built for musl, against PostgreSQL 18: the recursive query is the same text for both and gives the same rows, and the binary stays static. Diesel reaches PostgreSQL through `libpq`, which brings its C code and OpenSSL's, both compiled in with `pq-sys/bundled` and `openssl-sys/vendored`. `diesel-async` would avoid them, but the store would have to become async.
- **To decide then:** what replaces the lock file, the saved outputs and `fi rm`'s `VACUUM` when sessions are on a server, and whether PostgreSQL is a build option, so that others do not carry OpenSSL.

## Deleting a session

Measured on 2026-12-28 on a database of 490 MB, 200 sessions of 600 entries: deleting one session takes 63 s with foreign keys on, and 0.4 s with them off. `entry.parent` had no index, so SQLite looked for children in the whole table for each deleted entry. Version 3 of the schema has one, and foreign keys stay on: deleting a session of 5,000 entries takes 60 ms.

**Deleted text stays in the file without `VACUUM`.** `secure_delete` overwrites what is deleted, but not the copies that SQLite leaves in its pages when it moves entries. On 300 random databases, 258 still held text of the deleted session; with `secure_delete` on from the start, 2; with `VACUUM`, none. It takes 1.8 s on 490 MB, and other processes wait meanwhile, so fi waits up to 30 s for the database instead of 5.

## Speed of the database

You asked on 2026-12-31 to optimise SQLite and the code around it. Measured through fi's own code, built for release, on a copy of your database: 656 MB, 553 sessions, 242,494 entries, SQLite 3.54.1 as linked. Each figure is a median.

**The path holds no body.** The recursive queries of the context and of the history carried the body of each entry along the path. SQLite copied it into the table of the recursion, then again to sort the rows. They now collect ids, and read the bodies by id afterwards. Both gave the same rows in the same order for all 553 sessions, with and without a first or a last entry: 3,138 comparisons.

| Read | Before | After |
|---|---|---|
| Context of a session never compacted: 12,435 entries, 30 MB | 71.8 ms | 36.5 ms |
| Its whole history | 72.8 ms | 36.6 ms |
| History of a session compacted often: 894 entries on its path, 20 MB | 50.0 ms | 14.8 ms |
| Context of that session: 24 entries | 0.32 ms | 0.24 ms |

Of the 36.5 ms that are left, SQLite takes 10, parsing the JSON 18, and writing the kind before each body, to parse it, 3.6.

**Nothing else was worth its cost.** Each was tried alone, on the same copy:

| Change | Gain | Why not |
|---|---|---|
| `synchronous = normal` | an append 77 → 52 µs, a turn of 20 calls and its 83 commits 6.1 → 5.0 ms | a power cut can lose the last commits, for 1 ms before a request that takes seconds |
| `mmap_size` of 2 GB | the history of 30 MB 37 → 32 ms | an error of the disk becomes a signal that ends fi |
| `cache_size` of 64 MB | the same history 37 → 34 ms | each connection may keep that much, and each child has one |
| `analyze`, 50 ms | the cost 0.69 → 0.47 ms, the sessions below 0.25 → 0.05 ms, nothing else | the plans would depend on what each database holds |
| `vacuum`, 1.4 s | none: no page is free, and a vacuumed copy is as large | of the 591 MB of entries, 80 MB are unused inside pages, before and after |
| An index on the session and kind of entries | what the cache holds of the long session, 3.8 ms, asked when the model changes | a second index to write at each append |
| An entry parsed without the copy of its body | 3.6 of 36.5 ms | a deserializer written by hand |

The other reads take less than 1 ms: opening the database 0.1 to 0.4, the cost and the quota of the footer 0.7 each, a search 0.3 to 0.6, the sessions below 0.25, a log from its last entry on 0.02. The children of the long session take 6.6 ms, read when it is compacted or shown from outside.

## pi extensions

You asked on 2026-12-27 to support as much of pi's ecosystem as possible. The earlier plan ran tools only and came last.

**What extensions use.** npm lists 16,055 packages tagged `pi-package`. Of the 150 most downloaded, 86 contain extensions. A text search of their code, without running it:

| Used by | Packages, of 86 |
|---|---|
| `session_start` event | 64 |
| `registerCommand` | 60 |
| `registerTool` | 52 |
| `ctx.sessionManager` | 50 |
| `before_agent_start` event | 47 |
| `ctx.modelRegistry` | 36 |
| `ctx.ui.custom` | 29 |
| `select` dialog, `tool_call` event | 28 each |
| Changing the context or the request | 23 |
| `registerProvider` | 20 |

Tools alone would cover little. 44 of the 86 neither draw their own components nor change the context, so they are the realistic first target. The count is an estimate, since a text search can miss or misread a use.

**Reuse pi's runner.** pi exports its `ExtensionRunner`. A short Bun script loaded `git-clone`, `nushell`, `cloclo`, `pi-vcc` and `pi-notion` through it, outside pi and without errors, in 3.3 s the first time. It listed their tools and commands, sent events, and ran the `nushell` tool. Writing our own copy of the API would mean following every pi release by hand.

**What stays out.** Extensions that rewrite earlier messages break [append-only](../ARCHITECTURE.md#append-only): the cache is lost, and recent Claude models can reject the request. Extensions that draw their own screens need pi's TUI.

## MCP

The official Rust SDK fits. A test program with `rmcp` 3.17.0 listed the 16 tools of `server-everything` and called one. The start took 3.5 s, most likely spent in `npx`.

**Deferred tools.** Those 16 definitions are 25,694 bytes, sent with every session that never uses them. Anthropic's tool search loads a definition only when Claude looks for it, and keeps the cache. The alternative was to make servers Nushell commands (`mcp call docs search …`). That works with every provider, but images do not survive as text, and Claude needs an extra call to read each schema.

**Tried live on 2027-01-01**, with a login, the default model at effort `low` and those 16 tools:

- Not deferred, they add about 3,000 tokens to the first request: 8,086 instead of 5,076.
- **The system prompt must name the servers.** On ten questions, Claude called the right tool first for 9 with the line `MCP servers: everything. Search for their tools.`, and for 5 without it.
- **BM25, not regex.** Both found 9 of 10, but regex wrote 25,648 tokens to the cache over the ten questions and BM25 14,490: a broad pattern loads many definitions.
- The next request and another session read the cache. After a compaction, which drops what was found, Claude searches again.
- **A search beside an ordinary call does not run in that response.** One of the ten questions did this each time. The API runs the search at the start of the next response, which the [documentation](https://platform.claude.com/docs/en/agents-and-tools/tool-use/server-tools) describes. When a prompt follows instead, it answers 400, and would for every later request of the session.

**Built on 2027-01-01**, the login after the rest. The numbers are without it. Measured on macOS, arm64:

- A new session starts in 0.46 s with `server-everything` through `npx`, and in 0.03 s without a server. The first of five starts took 0.75 s, with the package already in the cache of `npx`. So there is no list of tools on disk to avoid the wait: it could be out of date.
- The feature adds 21 packages to `Cargo.lock`, of which 10 are for Windows only, and 4.3 MB to a release binary of 57 MB.
- **`rmcp` is connected to without a `tracing` subscriber.** Its tasks keep the span they start in, so `mcp_connect`, and the `prompt` around it, ended with the server instead of with the connection.
- **The login** adds 11 more packages to `Cargo.lock`, among them `oauth2` and second versions of `base64` and `sha2`, and 2.1 MB to the release binary. Its refresh looks for the authorization server again, so a server that cannot be reached says that it cannot be asked how to log in.

## Plugins, considered

You asked on 2026-12-28 whether almost everything could be a plugin loaded from `~/.config/fi/plugins/`, so that the core stays small and people build on it. **Not decided, and not a step of the build order.** What follows is where the discussion ended.

**Separate processes rather than shared libraries.** You first thought of `.so` files with a C interface. A plugin would instead be an executable that reads and writes JSON lines:

- A static musl binary cannot `dlopen` (tested in Alpine: `Dynamic loading not supported`), so the Linux binaries would have to become dynamic.
- Loading a library needs `unsafe`, which the workspace forbids, and a crash in it ends fi.
- Each provider written in Rust would carry its own `tokio`, TLS and HTTP client in fi's process.
- A process can be in any language, and is cancelled by killing it. `fi-piext` already plans JSON lines.

Neither needs unloading: a prompt of the command line is a new fi process, so it finds a new file. Only the UI and `fi acp` would have to restart.

**Speed does not decide.** Small test programs on macOS arm64, medians, the machine also busy with other work:

| | Process, Rust | Process, Python | `.dylib` |
|---|---|---|---|
| Start, once per prompt | 3 to 6 ms | 22 ms | 0.2 ms, but 135 ms the first time |
| Small call | 3 to 4 µs | 5 to 6 µs | under 0.1 µs |
| Call with 4.4 MB | 0.7 ms | 1.5 ms | 0.04 ms |
| 10,000 streamed events | 5 ms | not measured | 0.1 ms |

Writing and parsing the JSON is not included. The first token of 9 real turns took 1.1 s on average.

**What could be one:**

| Part | Plugin? |
|---|---|
| Provider | the best first one: a request in, events and a turn out. `native` is already opaque to the rest of fi |
| Hooks | yes, the same as those of `fi-extension` |
| Compaction | yes: entries in, text out |
| Tools | already possible with an MCP server |
| Nushell | possible, and the largest saving in the binary, but it is fi's main tool |
| Store | no: locks, crash safety and deletion |
| Loop and append-only rules | no: they are what fi is |

Claude, Nushell, the file tools and the store would stay built in, so that fi works without any plugin. `fi` would get one more provider, which talks to the process.

**The price** is a protocol that has to be kept. The compiler no longer checks both sides, while `Provider` and `Tools` still change. The promise would be the JSON protocol, with a version and only optional additions, and never the Rust traits.

**To settle before building it:**

- A provider that changes earlier messages loses the cache. fi can show the usage it reports, but not repair it.
- fi removes its API keys from the environment of what it starts, so a plugin needs its own settings for its keys.
- A plugin has the user's rights, so none is loaded from a project.
- A hook runs at every tool call: it needs a time limit and a fixed order.
- Authors need a command that replays sample conversations against their plugin.

**When:** once the two traits have settled and a second provider exists to test the protocol.

## Web and PDF tools

Decided by you on 2026-12-27: the web tools use a cheaper, configurable model. fi does it as cloclo does, with a side request. An earlier version of this document put Anthropic's web tools in the main request, which needs less code.

| Per million tokens | Input | Output |
|---|---|---|
| Opus 5.6 | $4 | $20 |
| Sonnet 5.6 | $2 | $10 |
| Haiku 5.5, prompts up to 100,000 tokens | $0.10 | $0.50 |
| Haiku 5.5, longer prompts | $0.50 | $2.50 |

A search also costs $0.01, whatever the model.

**Correction.** That earlier version said cloclo's cheap model reads the pages. It does for a search, which returns a summary. For a fetch, cloclo returns the page itself, and the main model pays for it. fi's output limit is what keeps that small: beyond 8 KiB, the page goes to a file.

**Forced tool choice.** cloclo forces the side model to call the web tool. Anthropic's pricing table gives no token count for a forced choice on Opus 5.5 and 5.6 or Sonnet 5.5 and 5.6, which suggests they do not accept one. Since the model is configurable, fi asks instead of forcing. Not tested.

`read_pdf` disappears: a tool result can hold a PDF, so `read` returns it.

## ACP

You asked for it on 2026-12-27. The official SDK, 5.10.0, adds 15 crates to the 497 that the Anthropic SDK, Nushell, SQLite and `rmcp` bring.

**Tried:** a 50-line agent with two sessions. A cancel sent during a prompt arrived at once and stopped only its own session, provided the prompt runs through `ConnectionTo::spawn`; a handler that waits blocks every other message.

zerostack's ACP module is 2,939 lines, partly because it drives the agent itself. In fi, `fi-runtime` does that, so `fi-acp` only translates.

## Claude features considered

Checked on 2026-12-28 against Anthropic's documentation and SDK 0.5.0.

| Feature | Verdict |
|---|---|
| [Fine-grained tool streaming](https://platform.claude.com/docs/en/agents-and-tools/tool-use/fine-grained-tool-streaming) | **yes**, with `write` and `edit`. pi sends it, and the UI can show a file while it is written |
| [Resumable Messages](https://platform.claude.com/docs/en/build-with-claude/resumption) | not now. They continue a response cut by `max_tokens`: 1 of 119,261 Claude responses in the local pi sessions, at pi's limit of 32,000 tokens, and fi asks for 128,000. They do not help with a lost connection, since the token comes at the end of a response. The SDK can do it with `beta_max_resumes`, but its `usage` is then the total of all requests, which would trigger compaction too early |
| [Advisor](https://platform.claude.com/docs/en/agents-and-tools/tool-use/advisor-tool) | not now. A cheaper model asks a stronger one for advice. The advice is short, but the advisor also reads the whole conversation at its own price: about 0.40 dollars per call for 100,000 tokens with Opus 5.6, uncached. fi already runs on Opus by default. To test with Sonnet 5.6 as the model |
| [Task budget](https://platform.claude.com/docs/en/build-with-claude/task-budgets) | not now. It tells Claude how many tokens are left, as a hint. `max_turns` is the limit that holds. After a compaction by fi, the remaining budget has to be sent again, which changes the prompt |
| [Tool search](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool) | built for [`fi-mcp`](#mcp). A deferred tool with `cache_control` is refused, so the breakpoint after the tools goes on the search tool |

Checked on 2026-12-31. The numbers are of fi's own 637 requests, all with a login:

| Feature | Verdict | Look again when |
|---|---|---|
| [Message threads](https://platform.claude.com/docs/en/build-with-claude/message-threads) | not now. They shorten the time to first token, but that time is mostly thinking: 2.4 s on average without thinking, 10.9 s with 200 thinking tokens or more, which 74 of the 75 waits over 10 s had. The price is a state on the server, and a second path to replay a lost thread | requests without thinking become slow |
| [Thinking titles](https://platform.claude.com/docs/en/build-with-claude/thinking/titles) | no. fi shows the summarized thinking, which says more | the display of thinking changes |
| [Fast mode](https://platform.claude.com/docs/en/build-with-claude/fast-mode) | **yes, in the UI**, asked for on 2026-12-31: `/fast`. Twice the price of every token, a cache of its own, and with a login paid from usage credits. A live request on Opus 5.6 was refused, as it has no fast mode on the Claude API, and one on Opus 5.5 too, as fast mode was not enabled for that login, so no fast answer was seen yet | Opus 5.6 gets it |
| Accepting an unknown stop reason | no. The docs of `schema_enforcement_failed`, which fi does not know, say to discard the response and not run its calls. An error is the safe answer | fi uses strict tools or structured outputs |
| The other headers and `cc_*` keys of Claude Code 2.1.358, from `claude-telemetry-audit` | no. Requests are accepted without them. They report on the user (`x-claude-code-prompt-id`, `-prev-tool-durations`, `-sandy-plover`: the tools used) or vouch for the history (`-own-history`), and none changes the answer as far as the audit shows | a login is refused without them |
| Random delays between retries | **yes**, since a session can have [children](../ARCHITECTURE.md#subagents): they are refused together. Up to half is added and nothing taken off, as the API may have asked for the delay | - |

## Shell state

**Calls in the same response cannot disturb each other**, because fi runs them in order. Running them in parallel would need a copy of the shell for each, and a rule for merging their changes.

## Subagents

You asked for [them](../ARCHITECTURE.md#subagents) on 2026-12-31, in a crate that can be left out, behind a contract that allows more than one implementation.

**What pi's sessions show:** 1,979 calls of `acp_delegate` in 98 of 516 sessions. Times are medians and 90th percentiles.

| Measured | Value | So |
|---|---|---|
| Time to the report | worker 35 and 178 min, reviewer 9 and 18, researcher 7 and 14 | a call that blocks is no option |
| `acp_delegate_wait` | 976 calls, 643 timed out, about 61 hours of waiting | no tool to wait: the report wakes the parent |
| Children at once | at most 4 in 79 of the 98 sessions, 13 at the highest | 16 unfinished ones, a constant |
| Time limit | about 44 of the 139 failures are the limit itself | none: `max_turns` bounds a child |
| `resumeFrom`, `model` | 236 and 1,207 calls | `session` and `model` are arguments |
| Worktree named in the task | about 7 of 10 workers | `cwd` is an argument, and the model makes the worktree |
| Cost of the delegates | about $3,400, against $5,200 for the sessions that started them | the cost of a session includes its children |

The reasons of failures come from matching words, so they are approximate.

**Live**, on 2026-12-31 with a login and Opus 5.6, each once, headless. Costs are at API prices:

| Task | Children off | On, left to choose | On, told to delegate |
|---|---|---|---|
| Review three pull requests | 16.3 min, $9.61, 8 findings | 14.4 min, $6.96, 4 findings | 14.5 min, $7.37, 12 findings |
| Fix what mutation testing found | 3.1 min, $0.53 | 3.4 min, $0.58 | 4.1 min, $0.71 |

- **Left to choose, the model never delegated**, so the middle column is a second run without children, and shows how far two runs differ.
- **Told to, it found more in the review** in about the same time. The small fix took longer and cost more.
- One run each proves little. Hence off by default.

**Not measured:** `delegate` in the UI with a real model, and how much of the parent's cache is lost while it waits. The [refresh](#prompt-cache) lasts about 33 minutes, which covers most reviewers and about half of the workers of pi.

**Rejected:**

| Option | Why |
|---|---|
| `^fi "…"` from `nu`, which works without any code | the call holds the shell until the child ends, and the child is not linked: no cost, no report, no way to steer |
| A process for each child, as pi does | more to supervise and a protocol to write, for an isolation nothing asked for. Reconsider it if a child brings down fi |
| Nushell's `job spawn` | a thread for each job, and results as text through mailboxes |
| `CancellationToken`, `DashMap`, a semaphore around requests | for a tree with many owners. One task owns all children, so the `JoinSet`, `watch` and `mpsc` of `tokio` do |
| [kameo](https://github.com/tqwewe/kameo) 0.22.2, [ractor](https://github.com/slawlor/ractor) (read at `b7098b7`) | one owner, a mailbox and the end of a child as a message are here already. What they add is supervision that restarts, which would pay again and repeat what was done. Going on from the entries is the parent's choice |
| A report as a `User` entry with a marked text | a compaction, the tree and the UI would take it for words of the user. The price: a fi from before `Report` cannot open the session |
| Several tasks in one call that waits for all | the slowest holds back the others and the user |
| A child that starts from the context of its parent | no measured need. It could read the parent's cache, so look again for short questions |
| Roles | those of pi differ by a short prompt, and the tasks already say what matters. "Read-only" cannot be enforced, since `nu` can write |
| Fast mode inherited | twice the price, and nobody waits for each token of a child |
| A limit on what children cost together | none ran away yet |
| A module of `fi-runtime` | it could not be left out of the build |
| The feature around the entry and the column too | the data outlives the build that wrote it |
| Plugins as dynamic libraries or WASM, or a protocol of fi's own | [a process](#plugins-considered) needs neither, and ACP already has sessions, prompts, cancel and progress. A program that speaks it would be the next `Agent`, after `fi-acp` |

### Later: children in a cluster

Notes of 2026-12-28. Nothing here is decided. Kubernetes comes later, by your choice.

| Use | Splits well? | What it needs |
|---|---|---|
| Debug a network from metrics, traces, logs and profiles | best: each source is read apart, nothing is written | read-only children that return findings, with their source, query and time range so that the parent can check them |
| Watch a Kubernetes cluster | not needed: a schedule or an alert starts one agent | read-only rights, changes as pull requests |

**[kagent](https://github.com/kagent-dev/kagent)** (read at v1.1.0), three ways, from the least work:

1. Its own agents, without fi: schedules, Kubernetes tools, and approval for each tool. Enough for a daily check of a cluster.
2. A local fi uses the cluster through `fi-mcp`, since kagent serves its agents over MCP.
3. fi as an image in the cluster, in a crate `fi-a2a`: A2A over gRPC, state in `/data`, the rest lost between turns. fi does not ask before it acts, so the rights of its service account are the only limit. It needs an API key, not a personal subscription.

## Observability

You asked for `tracing` and `metrics` on 2026-12-27. Both cost little: Nushell already brings `tracing` and most of `tracing-subscriber`, and `metrics` with `metrics-util` adds about 6 crates.

**A file, not an endpoint.** `fi "…"` ends after a few seconds or minutes, so a Prometheus server would rarely find it running. Lines that hold the change since the last prompt also work for `fi acp`, which runs for hours.

**`DebuggingRecorder` in production.** Its name says tests, but it does what is needed: a snapshot returns the values and resets them, so memory stays bounded. Tested with `tracing-subscriber`'s JSON output, in one file.

**One file for all processes.** Tested on 2026-12-28: four processes wrote 2,404 lines to the same file at once. None was broken, and the token counts added up.

**`FI_LOG` is a level, not a filter.** With a free filter, `trace` made Nushell's parser write part of a command to the log. With other crates held at `warn`, it did not.

**OpenTelemetry waits.** Exporting traces takes `opentelemetry-otlp` (11 crates) and `tracing-opentelemetry` (2). Metrics cannot follow yet: both exporters on crates.io, `metrics-exporter-opentelemetry` 0.2.2 and `metrics-exporter-otel` 0.3.1, need `metrics` 0.24. Because only `fi` installs the outputs, adding this later touches one crate.

The Anthropic SDK emits only warnings, so fi writes the request spans itself.

## Other projects reviewed

You listed these on 2026-12-27. "In the tree" means that Nushell or an SDK already compiles it.

| Project | In the tree | Verdict |
|---|---|---|
| [hyper](https://github.com/hyperium/hyper) | yes | used for the login callback; `reqwest` uses it for the rest |
| [gungraun](https://github.com/gungraun/gungraun) | no, development only | used for benchmarks, in a container |
| [clap](https://github.com/clap-rs/clap) | yes | used for the arguments of `fi` |
| [axum](https://github.com/tokio-rs/axum) | no | no use: fi serves one route, once, for the login callback. `hyper` does it and was already there |
| [Vector](https://github.com/vectordotdev/vector) | - | a data pipeline, so its architecture does not apply. Taken from its rules: metric labels from a fixed set, and Clippy's `await-holding-invalid-types` for `tracing` spans |
| [rayon](https://github.com/rayon-rs/rayon) | yes | no use: fi waits for the API and for commands. Nushell's `par-each` already uses it |
| [crossbeam](https://github.com/crossbeam-rs/crossbeam) | in part | no use: `tokio` and `std` channels are enough |
| [zerocopy](https://github.com/google/zerocopy) | yes | no use: fi reads JSON and text, no binary format |
| [rkyv](https://github.com/rkyv/rkyv) | yes | no: a session of 600 entries and 4.4 MB is read in 16 ms, of which 6 ms is JSON, before a request that takes seconds. `native` has to stay the provider's JSON anyway, a stored archive cannot follow a change of its types, and Nushell could not read it |
| [flate2](https://github.com/rust-lang/flate2-rs) | yes | not now, see below |
| [tokenizers](https://github.com/huggingface/tokenizers) | no, 30 crates | no use: Claude's tokenizer is not public, and each response reports its exact token counts |
| [fastembed](https://github.com/anush008/fastembed-rs) | no, 106 crates and ONNX Runtime | no use: `recall` searches one session with a regex. Come back to it for a search by meaning across sessions |
| [genai](https://github.com/jeremychone/rust-genai) | no, 9 crates | candidate for the second provider, next to rig (13 crates). It keeps reasoning signatures, and can return the raw response |
| [zerostack](https://github.com/gi-dellav/zerostack) | - | same idea as fi, inspired by pi. GPL-3.0, so its code cannot be copied into fi. About 30,000 lines by its own count |
| [blessed.rs](https://blessed.rs/crates) | - | confirms `thiserror`, `tracing`, `toml`, `rustix`, `rusqlite`. Taken from it: `clap` for arguments (its `derive` adds one crate) and `tempfile` for atomic writes |

**Compressing stored JSON.** Measured on your 495 pi sessions:

| Method | Size |
|---|---|
| none | 988 MB |
| gzip, each entry | 464 MB |
| zstd, each entry | 471 MB |
| zstd, each whole session | 301 MB |

Compression halves the size and is fast enough (6.8 s for everything). fi still stores plain JSON, because `open fi.db | query db` could no longer search the text. Reconsider when the database's size bothers you; `user_version` allows the migration.

## tree-sitter

Not in `fi-tools`. The obvious use is reporting a syntax error right after an edit. Measured:

| Question | Result |
|---|---|
| Do edits often break syntax? | in 494 pi sessions, 2,069 edits to code files, and 39 failed commands whose output mentions a syntax error, whatever the cause |
| Would outlines save tokens on large files? | whole reads of code files over 16 kB: 18 calls, 0.17% of all tool output |
| Is it reliable? | it reported errors in 4 of 1,903 Rust files of Nushell's own source, and none in 1,153 TypeScript files |
| Is it fast? | yes, under 1.5 ms per file on average |
| Cost | 6 MB for five grammar crates, each to keep up to date |

The compiler reports the same errors without false alarms. For structural search and rewriting, the model runs `ast-grep` through `nu`, and fi needs no code. You installed it, and `AGENTS.md` mentions it.

Reconsider if fi's own sessions show many turns lost to syntax errors.

## Rust rules and CI

**From foulwaf:** the `justfile` as the only entry point, the shared workflows of `foulsystem/.github`, one `required` job, a pinned toolchain, `#[expect]` with a reason, `cargo deny`, and adding CI as the code grows.

**Left out for now:**

| foulwaf has | Why fi waits |
|---|---|
| [Creusot](https://github.com/creusot-rs/creusot) | it proves annotated code correct, and needs a nightly compiler and OCaml's `opam`. fi's risks are in processes, files and the API, which it cannot model without writing their contracts by hand |
| [Flux](https://github.com/flux-rs/flux) | tried on 2026-12-29 with `nightly-2026-12-25`: 17 warnings, all false alarms, and crashes on ordinary iterator and async code in 5 of the 6 crates tried. One file at a time, 12 of the 24 files of `fi-tools` and `fi-tui` pass. It is fast, 4 to 13 s per crate, and its annotations need no dependency behind `cfg(flux)`. But it proves arithmetic and bounds, while fi's risks are in processes, files and the API. It needs its own nightly compiler, and its dated builds are kept for 30 days. Try again once it no longer crashes on fi |
| Kani, Shuttle, Miri | fi has no `unsafe`, no lock-free code and few threads |
| `cargo vet` | about 470 crates to exempt by hand; `cargo deny` covers advisories, licences and sources |
| `cargo-shear` | Cargo 1.100 finds most unused dependencies itself; it misses one that another dependency also uses |

**Message format.** `--message-format=oneline` does not exist; Cargo's name for it is `short`. A borrow error takes 217 characters instead of 862. The lost part is the explanation, which is why the full form stays one command away.

**nextest.** First left out, because it prints compile errors in their long form and a failure in 873 characters against 425 for `cargo test -q`. Taken on 2026-12-28: `cargo test` runs one binary after another, 26.5 s for fi's 298 tests against 11 s, and that was most of `just check`. `just clippy` runs before the tests and still shows compile errors on one line. fi has no doctest, which nextest does not run.

**wild and Cranelift**, to build faster. [wild](https://github.com/wild-linker/wild) links for Linux and wasm only, and fi is developed on macOS. [Cranelift](https://github.com/rust-lang/rustc_codegen_cranelift) needs a nightly compiler, and passes all of fi's tests, but gains little: 5.5 s against 6.0 s to rebuild the tests after an edit of `fi-core`.

**Less debug information**, your change of 2026-12-28: a build of all tests takes 2.8 GB instead of 4.7. No gain in time was visible, from an empty directory (80 to 150 s on a busy machine) or after an edit (8 to 10 s).

**[sccache](https://github.com/mozilla/sccache)** keeps compiled dependencies for all directories: 32 s instead of about 100 s from an empty directory, once its cache is full. It does nothing after an edit, because it skips incremental crates and whatever is linked. It is a setting of each user, in `~/.cargo/config.toml`: in the repository, `rustc-wrapper` would break every machine without it.

**Lints.** All were run on a sample file with one violation each. Code using `serde`, `thiserror`, `#[tokio::main]` and `tokio::select!` passes them. Two limits:

- No lint demands a type on every `let`. The nearest ones cover `let _`, bare numbers and `as`.
- Method calls still dereference by themselves (`name.len()` on a `&String`). No lint forbids it, and Clippy's defaults ask for that style.

**Static Linux.** The shared workflows release Linux binaries for musl only. Nushell, SQLite and the SDK build and run there: a 42 MB static binary, tested on arm64 in Alpine. A clean build took 7 min 35 s in Docker on this Mac.

**Its time in CI.** On a pull request the x86_64 build took 19 minutes, all of it compiling without a cache. One clean arm64 build each, in Docker on this Mac with 4 cores:

| Build | Time |
|---|---|
| as before | 4 min 22 s |
| rustc on mimalloc instead of musl's allocator | 3 min 17 s |
| the same, without optimisation | 1 min 16 s |

In CI on 2026-12-28, the release build took 9 min on arm64 and 15 min on x86_64, and the one without optimisation about 4 min, which pull requests ran instead.

**zig instead of Docker**, your choice on 2026-12-28. `just musl` runs cargo-zigbuild on the host, so a Mac builds both architectures without a container:

| | Alpine in Docker | cargo-zigbuild |
|---|---|---|
| Clean arm64 build on this Mac | 3 min 17 s | 3 min 19 s |
| After an edit in `fi-core` | not measured without sccache | 15 s |
| Position-independent | x86_64 only | both |

- It is not faster by itself: the time goes into rustc.
- zig makes a program with a fixed address, even with `-static-pie`. `-C link-arg=-pie` with `relocation-model=pic` gives a static PIE, so the system can place the program at a random address.
- mold is gone, since zig brings its linker. It changed little here.
- **Which zig.** On a Mac, that of Homebrew. The one of PyPI needs more than 4 min there to compile musl's C library the first time, against 22 s; in Linux it takes 21 s, so CI uses it, with its hashes. `install-action` has no zig, and `setup-zig` downloads from random mirrors, which the blocked egress cannot allow.

**sccache for this job.** Clean release builds, arm64, still in Docker, on this Mac while it was busy:

| Cache of sccache | Time |
|---|---|
| empty | 9 min 11 s |
| full | 58 s |
| full, after a change in `fi-core` | 55 s |

So pull requests and `main` run the same release build, and the build without optimisation is gone. Only `main` saves the cache, about 450 MB for each architecture. A pull request that changes a dependency compiles it, and what uses it, each time.

The other jobs keep `rust-cache`: they restore their target directory in 30 to 50 s, then build and test in 50 to 80 s. sccache would add a second copy of the same dependencies to the 10 GB that GitHub gives.

## Terminal UI

Asked by you on 2026-12-28 and 29: it should look and behave like pi, whose default is fullscreen.

- **`ratatui`, fullscreen.** The earlier design drew inline, with finished text pushed into the terminal's own scrollback. Tried with tmux, that mode needs workarounds, and text that has scrolled away can no longer be folded or expanded. Fullscreen redraws all of it, but fi has to scroll, select and copy by itself.
- **`reedline`** would have added no package, but only gives a prompt.
- **Cost:** 19 packages, with `ratatui-textarea` for the prompt and `pulldown-cmark` for Markdown. Highlighting of code would add 8 more, among them Oniguruma, a C library.
- **Tree and pickers from the start:** 123 of your 496 pi sessions have more than one branch.

**Thinking.** The newest models hide it unless `display` is `summarized`, as pi asks. Tried live on Opus 5.6 on 2026-12-29: readable thinking came, the next request read all 5,215 tokens of the first from the cache, and so did a session started without the setting.

**Left out:** going back in the tree with the files restored, since it could overwrite your own edits, and a search across all sessions. Both were your choice.

## Claude Code and its SDK

Asked by you on 2026-12-28. The repository of Claude Code (`83819c4`) holds its built-in plugins and its changelog, not the program. Its changelog lists bugs that fi could share:

| Bug of Claude Code | fi |
|---|---|
| SIGTERM left the running command alive (2.1.212) | the same, also when the terminal closed: fixed |
| After a compaction, the model went on with its old task and not with the new prompt (2.1.347) | not seen, but the header could be read that way: reworded |
| Idle compaction repeated after every pause and freed almost nothing (2.1.353) | was possible in long sessions, whose view was about as large as `idle_limit`: [made smaller](#compaction-vcc-by-default) |
| Skills with Windows line endings lost their header (2.1.333) | not shared: a test covers it |
| A session killed in the middle of a call ran it again | the call gets `interrupted, outcome unknown` |

The SDK is the one fi uses, 0.5.0, the latest. A stream that sends nothing for 5 minutes fails, by its documentation. A refusal comes with a category and an explanation, which fi shows.

**Effort.** Anthropic recommends starting with `medium` on Opus 5.6, which is also the default of the API and of Claude Code. fi asked for `high` and now asks for `medium`, as you decided. That the quality holds is not measured.

**[core-foundation](https://github.com/servo/core-foundation-rs):** no use. It is already in the macOS binary, because the TLS library reads the system's certificates through it. fi has no macOS code of its own.

## opencode

[opencode](https://github.com/anomalyco/opencode) (MIT), read at `71b3473cb3` on 2026-12-28. It has a server, plugins, LSP and its own TUI, which fi does not want. Counts are from your pi sessions: 11,227 `edit` and 16,017 `read` calls.

| Idea | Verdict |
|---|---|
| A `read` adds the `AGENTS.md` of the directories above the file | taken in a simpler form: the system prompt names the files below the working directory, and the model reads the ones it needs. fi keeps no state. In your `images` repository that is 69 paths, 2.2 KB. A whole run of fi against a local server takes 0.25 s in `kubernetes` (29,209 files), 1.5 s the first time |
| Prompt: treat unfamiliar files as the user's work | taken, one line: fi does not ask before it acts |
| `edit` that ignores typographic quotes, dashes and trailing spaces when nothing matches exactly | not now. pi does it too, and 390 edits (3.5%) still missed. fi is exact, and shows the closest lines |
| `edit` that says the new text is already in the file | no: at most 9 of the 390 |
| `read` that suggests names for a missing file | no: 108 reads (0.7%) |
| Commands that go on in the background after their timeout | later, in the UI or `fi acp`: a process has to stay to report the end |
| Compact when the API refuses a request as too long | later: only for a model whose window is smaller than `compaction.limit` |
| Summary written ahead of time | no: fi's view needs no model call |
| Retry for an hour when the network is down | no: fi stops after 2 to 3 minutes, and `fi -c` resumes |
| Snapshot of the files at each step, to undo | later, with git |

## Dropped from the earlier notes

| Idea | Why not now |
|---|---|
| Hash-anchored edits | extra tokens on every line read; exact unique match works in pi |
| Command gating by syntax tree | not a security boundary; a container is |
| [cargo-hack](https://github.com/taiki-e/cargo-hack) in CI | it tests combinations of Cargo features, and fi has one, `subagents`: `just check` lints and tests `fi` with and without it. Add it with the second |
| Snapshot of the files before each turn, to undo with the conversation | fast enough with a separate git index: 0.04 s on fi, 0.05 s on Nushell's 2,640 files (0.4 s the first time). But it misses ignored files and anything outside the repository, and restoring would overwrite what the user changed meanwhile. `fi-tui` uses such an index to show what changed, and restores nothing |
| The same with [jj](https://github.com/jj-vcs/jj), asked on 2026-12-28 | later, and only where the user already uses jj. Its operation log does most of the work: fi would store the operation id with an entry, and `jj op restore` brings the files and commits back. Tested with jj 0.48 on a Git repository: 0.05 s a snapshot on Nushell's repository. It was not exact: an ignored file kept the agent's change, a 2 MB file was deleted because jj does not snapshot new files above 1 MiB, what was staged was no longer staged, and Git was left on a detached HEAD. `jj git init` also changes the repository, so fi must never run it by itself |
| `trust` as a list in `config.toml` | replaced on 2026-12-28 by `trust.json` and a question, as in pi, see [Configuration](../ARCHITECTURE.md#configuration). A list needs an edit by hand for each new project, and cannot say no to one below a trusted directory |
| zstd and MessagePack payloads | plain JSON can be queried by hand, see [Other projects reviewed](#other-projects-reviewed) |
| Full-text index for `recall` in one session | a regex over its entries is enough. `recall --all` and `fi search` have [one](#database) |
| `.nu` modules as tools | the model can already `use` a module inside `nu` |
| Rewriting earlier messages from a pi extension | breaks append-only, see [pi extensions](#pi-extensions) |
| Four manual cache breakpoints | automatic caching handles an append-only history |
