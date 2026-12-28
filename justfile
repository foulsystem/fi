# The only entry point, for people, agents and CI.

set shell := ["bash", "-euo", "pipefail", "-c"]

toolchain := `grep -m1 '^channel' rust-toolchain.toml | cut -d'"' -f2`

# cargo-careful and cargo-fuzz need a nightly, and RAPx its own.
nightly := "nightly-2026-11-17"
rapx_nightly := "nightly-2026-10-26"
rapx_rev := "8d9d0a2f0389f48891b9e8bd3321a70a932e2e90"

# The digest of `rust:<toolchain>-slim-trixie`, which `just gungraun` runs in.
trixie_digest := "sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819"

# List the recipes.
default:
    @just --list

# Everything a change must pass.
check: fmt-check clippy lifetimes test deny

# `check`, and what needs a tool that only CI installs.
ci: check vet

# Format the code.
fmt:
    cargo fmt --all

# Fail on unformatted code.
fmt-check:
    cargo fmt --all --check

# Lint every target. Drop `-q --message-format=short` by hand to read a full diagnostic.
clippy:
    cargo clippy -q --workspace --all-targets --locked --message-format=short -- -D warnings

# Fail on lifetime bounds (`'b: 'a`) and `for<'a>`, which no lint covers.
lifetimes:
    ! grep -rnE --include='*.rs' "for<'|'[a-z_]+: *'" apps crates

# Run the tests.
test:
    cargo test -q --workspace --locked --message-format=short

# Check licences, bans and sources. Advisories have their own workflow: a new one must not fail an unrelated change.
deny *checks="licenses bans sources":
    cargo deny check {{ checks }}

# Run the tests that call the real API, with the login of fi when there is one. They cost money, so `check` leaves them out.
live:
    FI_DATA="${XDG_DATA_HOME:-$HOME/.local/share}/fi" cargo test -q --workspace --locked --message-format=short -- --ignored

# Build the static release binary in Alpine, which needs Docker, and link it with mold. `target` must have the architecture of the host.
# rustc runs on mimalloc: musl's own allocator makes it a third slower.
musl target opt="3":
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ "{{ target }}" != "{{ arch() }}-unknown-linux-musl" ]]; then
        echo "musl: cannot build {{ target }} on a {{ arch() }} host" >&2
        exit 1
    fi
    docker run --rm \
        -v "$(pwd):/src:ro" -w /src \
        -v fi-registry:/usr/local/cargo/registry \
        -v "fi-musl-{{ arch() }}:/target" \
        -e CARGO_TARGET_DIR=/target \
        -e CARGO_BUILD_TARGET="{{ target }}" \
        -e RUSTFLAGS="-C link-arg=-fuse-ld=mold" \
        -e CARGO_PROFILE_RELEASE_OPT_LEVEL="{{ opt }}" \
        -e RUSTUP_TOOLCHAIN="{{ toolchain }}" \
        "rust:{{ toolchain }}-alpine" sh -euc '
            apk add -q --no-cache musl-dev gcc g++ make file binutils mold mimalloc2
            LD_PRELOAD=/usr/lib/libmimalloc.so.2 cargo build --release --locked -p fi
            bin=$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release/fi
            file "$bin"
            file "$bin" | grep -qE "static-pie linked|statically linked"
            dynamic=$(readelf -d "$bin")
            case $dynamic in *NEEDED*) echo "musl: the binary needs a shared library" >&2; exit 1 ;; esac
            readelf -p .comment "$bin" | grep -q mold || { echo "musl: not linked with mold" >&2; exit 1; }
            strings "$bin" | grep -q mimalloc || { echo "musl: no mimalloc in the binary" >&2; exit 1; }
            "$bin" --help
        '

# The checks of `musl` on a binary built without optimisation, which takes a third of the time. For pull requests.
musl-check target: (musl target "0")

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
    cargo llvm-cov test --no-report --workspace --locked
    cargo llvm-cov report --summary-only --fail-under-lines 80
    if [[ $# -gt 0 ]]; then cargo llvm-cov report "$@"; fi

# Run the property tests with more cases than the 256 of `just test`.
properties cases="65536":
    PROPTEST_CASES={{ cases }} cargo test -q --workspace --lib --locked properties::

# Test the mutants of the code. A mutant that hangs its test counts as noticed.
[positional-arguments]
mutants *args:
    mkdir -p target/mutants
    cargo mutants --output target/mutants --timeout 60 --cargo-arg=--locked "$@"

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
    cargo careful test --target "$host" -Zcareful-sanitizer=address --locked "$@"

# Fuzz a target of fuzz/fuzz_targets/ from its corpus. `fork` is the number of processes.
fuzz target seconds="300" fork="0": nightly-toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="$(dirname "$(rustup which --toolchain {{ nightly }} rustc)"):$PATH"
    host="$(rustc -vV | sed -n 's/^host: //p')"
    # Nushell keeps some lists for the whole process, which counts as a leak.
    export ASAN_OPTIONS="${ASAN_OPTIONS:-detect_leaks=0}"
    cd fuzz
    mkdir -p "corpus/{{ target }}"
    cargo fuzz run --target "$host" {{ target }} "corpus/{{ target }}" "seeds/{{ target }}" \
        -- -max_total_time={{ seconds }} -fork={{ fork }}

# Keep only the inputs of a corpus that add coverage.
fuzz-cmin target: nightly-toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="$(dirname "$(rustup which --toolchain {{ nightly }} rustc)"):$PATH"
    host="$(rustc -vV | sed -n 's/^host: //p')"
    cd fuzz
    cargo fuzz cmin --target "$host" {{ target }} "corpus/{{ target }}"

# Run the tests of the store under Valgrind, for SQLite. Linux only.
valgrind:
    #!/usr/bin/env bash
    set -euo pipefail
    export CARGO_TARGET_DIR=target/valgrind
    test="$(cargo test --locked -p fi-store --lib --no-run --message-format=json \
        | jq -r 'select(.profile.test == true and .executable != null) | .executable')"
    valgrind --leak-check=full --show-leak-kinds=definite --errors-for-leak-kinds=definite --error-exitcode=1 "$test"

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
        fi-gungraun cargo bench --locked -p fi-store --bench context -- "$@"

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
