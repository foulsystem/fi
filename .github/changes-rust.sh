#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

# For GITHUB_OUTPUT: `rust=false` if nothing changed that the build or the tests read, and `check=false` if only
# documentation did, which `just ci` does not read either. Else true.
# Always true but on a pull request, whose checkout is the merge commit and its parents: the first is the base.
# A path no pattern names counts as Rust.
set -euo pipefail

rust=true
check=true
if [ "$GITHUB_EVENT_NAME" = pull_request ]; then
    # A moved file counts at both paths.
    paths=$(git diff --name-only --no-renames HEAD^1 HEAD)
    rust=false
    check=false
    while IFS= read -r path; do
        case "$path" in
        # First, since fi compiles its prompt and its guide, which are Markdown.
        apps/* | crates/* | .github/changes-rust.sh | .github/requirements.txt | .github/workflows/careful.yml | \
            .github/workflows/ci.yml)
            rust=true check=true ;;
        # What another workflow covers, or nothing.
        *.md | .github/* | docs/* | .betterleaksignore | .gitattributes | .gitignore | LICENSE | NOTICE | \
            renovate.json5 | security-insights.yml) ;;
        # What `just ci` alone reads.
        fuzz/* | supply-chain/* | deny.toml | rustfmt.toml) check=true ;;
        *) rust=true check=true ;;
        esac
    done <<< "$paths"
fi
echo "rust=$rust"
echo "check=$check"
