# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

# The only entry point, for people, agents and CI. `cargo lint` and `cargo tests` are aliases of .cargo/config.toml.

set shell := ["bash", "-euo", "pipefail", "-c"]

toolchain := `grep -m1 '^channel' rust-toolchain.toml | cut -d'"' -f2`

# cargo-careful and cargo-fuzz need a nightly, and RAPx its own.
nightly := "nightly-2026-11-17"
rapx_nightly := "nightly-2026-10-26"
rapx_rev := "8d9d0a2f0389f48891b9e8bd3321a70a932e2e90"

# The digest of `rust:<toolchain>-slim-trixie`, which `just gungraun` and `just tui` run in.
trixie_digest := "sha256:80ef3a39857119e38e07dec5b547e64e0834a0454a94786fd3b4addf82d18f97"

# List the recipes.
default:
    @just --list

# What a change must pass, with the tests of what the branch changed.
check: fmt-check clippy lifetimes test-branch deny

# The same with every test, and what needs a tool that only CI installs.
ci: fmt-check clippy lifetimes test deny vet

# Format the code.
fmt:
    cargo fmt --all

# Fail on unformatted code.
fmt-check:
    cargo fmt --all --check

# Lint every target, `fi` with each of its features and with both, and the fuzz crate, which is a workspace of its own.
clippy:
    cargo lint
    for features in mcp subagents mcp,subagents; do \
        cargo clippy -q -p fi --all-targets --features $features --locked --message-format=short -- -D warnings || exit 1; \
    done
    cargo clippy -q --manifest-path fuzz/Cargo.toml --target-dir target --locked --message-format=short -- -D warnings

# Fail on lifetime bounds (`'b: 'a`) and `for<'a>`, which no lint covers.
lifetimes:
    ! grep -rnE --include='*.rs' "for<'|'[a-z_]+: *'" apps crates

# Run every test, and those of `fi` with its features too.
test:
    cargo tests
    cargo tests --features fi/mcp,fi/subagents -E 'package(=fi)'

# Run the tests of the crates with uncommitted changes, and of the crates that use them.
test-changed: (_test-since "HEAD")

# The same for all that changed since the branch left `base`, uncommitted changes included.
test-branch base="origin/main": (_test-since "--merge-base" base)

[positional-arguments]
_test-since *rev:
    #!/usr/bin/env bash
    set -euo pipefail
    # Without renames, a file that moved to another crate counts for both.
    files="$(git diff --name-only --no-renames "$@"; git ls-files --others --exclude-standard)"
    filter=
    if grep -qE '^(Cargo\.(toml|lock)|rust-toolchain\.toml|\.(cargo|config)/)' <<< "$files"; then
        filter='all()'
    else
        # A folder has the name of its package. That of a removed crate has no manifest left.
        for folder in $(sed -nE 's#^((apps|crates)/[^/]+)/.*#\1#p' <<< "$files" | sort -u); do
            if [[ -f "$folder/Cargo.toml" ]]; then filter+="${filter:+ | }rdeps(=${folder##*/})"; fi
        done
    fi
    if [[ -z "$filter" ]]; then echo "No crate changed: nothing to test."; exit 0; fi
    echo "Tests of: $filter"
    cargo tests --no-tests pass -E "$filter"
    cargo tests --no-tests pass --features fi/mcp,fi/subagents -E "($filter) & package(=fi)"

# Check licences, bans and sources. Advisories have their own workflow: a new one must not fail an unrelated change.
deny *checks="licenses bans sources":
    cargo deny check {{ checks }}

# Run the tests that call the real API, with the login of fi when there is one. They cost money, so `check` leaves them out.
live:
    FI_DATA="${XDG_DATA_HOME:-$HOME/.local/share}/fi" cargo tests --run-ignored only

# Run the official conformance suite of MCP against `fi-mcp`. It needs Node and the network. Left out: what asks the
# client for input, which fi declines, and the extensions for logins without a user.
conformance:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --locked -p fi-mcp --example conformance
    suite() {
        npx -y @modelcontextprotocol/conformance@0.2.0 client --spec-version "$1" --scenario "$2" \
            --command "cargo run -q --locked -p fi-mcp --example conformance --"
    }
    suite 2025-11-25 tools_call
    for scenario in tools_call request-metadata http-standard-headers http-custom-headers http-invalid-tool-headers \
        json-schema-ref-no-deref \
        auth/{metadata-default,metadata-var1,metadata-var2,metadata-var3,metadata-issuer-mismatch} \
        auth/{basic-cimd,pre-registration,resource-mismatch,authorization-server-migration} \
        auth/{scope-from-www-authenticate,scope-from-scopes-supported,scope-omitted-when-undefined} \
        auth/{scope-step-up,scope-retry-limit,offline-access-scope,offline-access-not-supported} \
        auth/token-endpoint-auth-{basic,post,none} \
        auth/iss-{supported,not-advertised,supported-missing,wrong-issuer,unexpected,normalized}; do
        suite 2026-07-28 "$scenario"
    done

# Build the static release binary of a Linux target, from any host, with cargo-zigbuild and zig. Homebrew has both.
# `rustup run` and RUSTC, since the first cargo on the PATH may be Homebrew's, which only builds for the host. sccache is
# for CI, which sets SCCACHE_DIR.
musl target:
    #!/usr/bin/env bash
    set -euo pipefail
    rustup toolchain install "{{ toolchain }}" --profile minimal --target "{{ target }}"
    RUSTC="$(rustup which --toolchain "{{ toolchain }}" rustc)"
    export RUSTC
    if [[ -n "${SCCACHE_DIR:-}" ]]; then export RUSTC_WRAPPER=sccache SCCACHE_CACHE_SIZE=700M; fi
    rustup run "{{ toolchain }}" cargo zigbuild --release --locked -p fi --target "{{ target }}"
    if [[ -n "${SCCACHE_DIR:-}" ]]; then sccache --show-stats; fi
    bin="${CARGO_TARGET_DIR:-target}/{{ target }}/release/fi"
    file "$bin" | tee /dev/stderr | grep -q "static-pie linked" || { echo "musl: not a static PIE" >&2; exit 1; }
    grep -aq mimalloc "$bin" || { echo "musl: no mimalloc in the binary" >&2; exit 1; }
    if [[ "$(uname -s)-{{ target }}" == "Linux-{{ arch() }}-unknown-linux-musl" ]]; then "$bin" --help; fi

# Fail unless each dependency is audited, trusted or exempted in supply-chain/. The second run explains a failure.
vet:
    cargo vet --locked || cargo vet

# Exempt the dependencies that nobody has audited, after a change of Cargo.lock.
vet-exempt:
    cargo vet regenerate exemptions
    cargo vet prune

# Install the pinned stable toolchain.
toolchains:
    rustup toolchain install

# Check that the workspace builds with its `rust-version`.
msrv:
    #!/usr/bin/env bash
    set -euo pipefail
    msrv="$(sed -n 's/^rust-version = "\(.*\)"$/\1/p' Cargo.toml)"
    rustup toolchain install "$msrv" --profile minimal
    rustup run "$msrv" cargo check --workspace --all-targets --locked

# Measure the line coverage. `report` is passed to `cargo llvm-cov report`.
[positional-arguments]
cov *report:
    #!/usr/bin/env bash
    set -euo pipefail
    # The pinned toolchain's own cargo first in PATH: llvm-tools belongs to it, not to Homebrew's.
    export PATH="$(dirname "$(rustup which rustc)"):$PATH"
    cargo llvm-cov nextest --no-report --workspace --locked
    cargo llvm-cov report --summary-only --fail-under-lines 80
    if [[ $# -gt 0 ]]; then cargo llvm-cov report "$@"; fi

# Run the property tests with more cases than the 256 of `just test`.
properties cases="65536":
    PROPTEST_CASES={{ cases }} cargo tests --profile properties --lib properties::

# Test the mutants of the code. Settings in .cargo/mutants.toml.
[positional-arguments]
mutants *args:
    mkdir -p target/mutants
    cargo mutants "$@"

# Test the mutants of the code changed since `base`.
[positional-arguments]
mutants-diff base="origin/main" *args:
    #!/usr/bin/env bash
    set -euo pipefail
    base="${1:-origin/main}"
    shift || true
    mkdir -p target/mutants
    git diff "$base..." > target/mutants/branch.diff
    just mutants --in-diff target/mutants/branch.diff "$@"

# Install the nightly of cargo-careful and cargo-fuzz.
nightly-toolchain:
    rustup toolchain install {{ nightly }} --profile minimal --component rust-src

# Run the tests on a checked standard library under AddressSanitizer. Linux with glibc only.
[positional-arguments]
careful *args="--workspace": nightly-toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="$(dirname "$(rustup which --toolchain {{ nightly }} rustc)"):$PATH" CARGO_TARGET_DIR=target/careful
    host="$(rustc -vV | sed -n 's/^host: //p')"
    # A leak is no memory error, and the threads still alive at exit would report some.
    export ASAN_OPTIONS="${ASAN_OPTIONS:-detect_leaks=0}"
    if [[ $# -eq 0 ]]; then set -- --workspace; fi
    cargo careful nextest run --target "$host" -Zcareful-sanitizer=address --locked "$@"

# No sanitizer: fi has no `unsafe`. With it, and in one unit, `nu-command` alone takes over 20 minutes to build.
fuzz_build := "--sanitizer none --codegen-units 16"

# Fuzz a target of fuzz/fuzz_targets/ from its corpus. `fork` is the number of processes.
fuzz target seconds="300" fork="0": nightly-toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="$(dirname "$(rustup which --toolchain {{ nightly }} rustc)"):$PATH"
    host="$(rustc -vV | sed -n 's/^host: //p')"
    cd fuzz
    mkdir -p "corpus/{{ target }}"
    cargo fuzz run {{ fuzz_build }} --target "$host" {{ target }} "corpus/{{ target }}" "seeds/{{ target }}" \
        -- -max_total_time={{ seconds }} -fork={{ fork }}

# Keep only the inputs of a corpus that add coverage.
fuzz-cmin target: nightly-toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="$(dirname "$(rustup which --toolchain {{ nightly }} rustc)"):$PATH"
    host="$(rustc -vV | sed -n 's/^host: //p')"
    cd fuzz
    cargo fuzz cmin {{ fuzz_build }} --target "$host" {{ target }} "corpus/{{ target }}"

# Run the tests of the store under Valgrind, for SQLite. Linux only.
valgrind:
    #!/usr/bin/env bash
    set -euo pipefail
    export CARGO_TARGET_DIR=target/valgrind
    test="$(cargo test --locked -p fi-store --lib --no-run --message-format=json \
        | jq -r 'select(.profile.test == true and .executable != null) | .executable')"
    valgrind --leak-check=full --show-leak-kinds=definite --errors-for-leak-kinds=definite --error-exitcode=1 "$test"

# Test the UI in a terminal: tmux drives an example program, in a container.
tui:
    #!/usr/bin/env bash
    set -euo pipefail
    docker build --quiet --tag fi-tui --build-arg RUST="{{ toolchain }}-slim-trixie@{{ trixie_digest }}" - >/dev/null <<'EOF'
    ARG RUST
    FROM rust:${RUST}
    RUN apt-get update && apt-get install -y --no-install-recommends python3 tmux && rm -rf /var/lib/apt/lists/*
    EOF
    mkdir -p target/tui
    docker run --rm -v "$(pwd):/src:ro" -w /src -v fi-registry:/usr/local/cargo/registry \
        -v "$(pwd)/target/tui:/target" -e CARGO_TARGET_DIR=/target -e RUSTUP_TOOLCHAIN="{{ toolchain }}" \
        fi-tui sh -c 'cargo build --locked -p fi-tui --example scripted \
            && python3 crates/fi-tui/tests/drive.py /target/debug/examples/scripted'

# Count the instructions and allocations of the benchmarks, in a container.
gungraun: (_gungraun "." "head")

# Compare the benchmarks with those of `base`, as a Markdown table.
gungraun-diff base="origin/main":
    #!/usr/bin/env bash
    set -euo pipefail
    tree=target/gungraun/base
    rm -rf target/gungraun/results "$tree"
    mkdir -p "$tree"
    rev="$(git rev-parse --verify "{{ base }}^{commit}")"
    # `-m`: newer than any build of an earlier base, which cargo would otherwise take as fresh.
    git archive "$rev" | tar -x -m -C "$tree"
    baseline=
    if [[ -f "$tree/crates/fi-store/benches/context.rs" ]]; then
        {{ just_executable() }} _gungraun "$tree" base --save-baseline=base >&2
        baseline=--baseline=base
    fi
    {{ just_executable() }} _gungraun . head ${baseline:+"$baseline"} --save-summary=json >&2
    echo "| Benchmark | Instructions | Δ | Bytes allocated | Δ | Blocks allocated | Δ |"
    echo "| --- | ---: | ---: | ---: | ---: | ---: | ---: |"
    find target/gungraun/results -name summary.json | sort | xargs jq -r -f crates/fi-store/benches/diff.jq

[positional-arguments]
_gungraun tree build *args:
    #!/usr/bin/env bash
    set -euo pipefail
    shift 2
    runner="$(grep -A1 '^name = "gungraun"$' Cargo.lock | sed -n 's/^version = "\(.*\)"$/\1/p')"
    valgrind="$(grep -m1 'VALGRIND_VERSION:' .github/workflows/deep.yml | cut -d'"' -f2)"
    docker build --quiet --tag fi-gungraun --build-arg RUST="{{ toolchain }}-slim-trixie@{{ trixie_digest }}" \
        --build-arg VALGRIND="$valgrind" --build-arg RUNNER="$runner" - >/dev/null <<'EOF'
    ARG RUST VALGRIND
    FROM ghcr.io/spnngl/images/valgrind:${VALGRIND} AS valgrind
    FROM rust:${RUST}
    ARG RUNNER
    RUN apt-get update && apt-get install -y --no-install-recommends libc6-dbg && rm -rf /var/lib/apt/lists/*
    COPY --from=valgrind /usr/bin/valgrind /usr/bin/vgdb /usr/bin/
    COPY --from=valgrind /usr/libexec/valgrind /usr/libexec/valgrind
    RUN cargo install --locked "gungraun-runner@${RUNNER}" && rm -rf /usr/local/cargo/registry
    EOF
    mkdir -p target/gungraun/results
    # Valgrind needs `personality`, which Docker's seccomp profile refuses.
    docker run --rm --security-opt seccomp=unconfined \
        -v "$(cd "{{ tree }}" && pwd):/src:ro" -w /src -v "$(pwd)/target/gungraun/results:/results" \
        -v fi-registry:/usr/local/cargo/registry -v "fi-gungraun-{{ arch() }}-{{ build }}:/target" \
        -e CARGO_TARGET_DIR=/target -e RUSTUP_TOOLCHAIN="{{ toolchain }}" -e GUNGRAUN_HOME=/results \
        fi-gungraun cargo bench --locked --workspace --bench '*' -- "$@"

# Install RAPx and its nightly. Needs Z3.
rapx-install:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v brew >/dev/null; then
        z3="$(brew --prefix z3)"
        export Z3_SYS_Z3_HEADER="$z3/include/z3.h" LIBRARY_PATH="$z3/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
    fi
    rustup toolchain install {{ rapx_nightly }} --profile minimal --component rustc-dev,rust-src,llvm-tools-preview
    rustc="$(rustup which --toolchain {{ rapx_nightly }} rustc)"
    RUSTC="$rustc" rustup run {{ rapx_nightly }} cargo install --git https://github.com/safer-rust/RAPx --rev {{ rapx_rev }} rapx --locked

# Look for use-after-free, double free and leaks with RAPx.
rapx *args="check -f -m":
    #!/usr/bin/env bash
    set -euo pipefail
    # The nightly's own cargo first in PATH: RAPx cannot load what another one builds.
    rustc="$(rustup which --toolchain {{ rapx_nightly }} rustc)"
    export PATH="$(dirname "$rustc"):$PATH"
    CARGO_TARGET_DIR=target/rapx RUSTC="$rustc" rustup run {{ rapx_nightly }} cargo rapx {{ args }}
