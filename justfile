# The only entry point, for people, agents and CI.

set shell := ["bash", "-euo", "pipefail", "-c"]

toolchain := `grep -m1 '^channel' rust-toolchain.toml | cut -d'"' -f2`

# List the recipes.
default:
    @just --list

# Everything a change must pass.
check: fmt-check clippy lifetimes test deny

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
musl target:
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
        -e RUSTUP_TOOLCHAIN="{{ toolchain }}" \
        "rust:{{ toolchain }}-alpine" sh -euc '
            apk add -q --no-cache musl-dev gcc g++ make file binutils mold
            cargo build --release --locked -p fi
            bin=$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release/fi
            file "$bin"
            file "$bin" | grep -qE "static-pie linked|statically linked"
            dynamic=$(readelf -d "$bin")
            case $dynamic in *NEEDED*) echo "musl: the binary needs a shared library" >&2; exit 1 ;; esac
            readelf -p .comment "$bin" | grep -q mold || { echo "musl: not linked with mold" >&2; exit 1; }
            strings "$bin" | grep -q mimalloc || { echo "musl: no mimalloc in the binary" >&2; exit 1; }
            "$bin" --help
        '
