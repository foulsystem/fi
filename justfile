# The only entry point, for people, agents and CI.

set shell := ["bash", "-euo", "pipefail", "-c"]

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
    ! grep -rnE --include='*.rs' "for<'|'[a-z_]+: *'" crates

# Run the tests.
test:
    cargo test -q --workspace --locked --message-format=short

# Check licences, bans and sources. Advisories have their own workflow: a new one must not fail an unrelated change.
deny *checks="licenses bans sources":
    cargo deny check {{ checks }}
