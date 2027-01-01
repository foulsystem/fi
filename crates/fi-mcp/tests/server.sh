#!/bin/sh
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

# An MCP server for tests: `server.sh <folder> [new | ignores | mute]`. It knows the protocol of
# before 2026-07-28 only, or the one of that day only (`new`), or ignores a request it does not know
# (`ignores`), or every request (`mute`).
#
# In the folder it writes `started`, the number of each of its processes, `env`, its variables, and
# `got`, what it was sent. It reads `tools`, the names of its tools, if there is one. What it answers ends
# with the variable `MARK`.

folder=$1
mode=$2
env > "$folder/env"
echo "stderr of $mode" >&2
# A server that a launcher starts is such a process too.
sleep 300 < /dev/null > /dev/null 2>&1 &
echo "$$ $!" >> "$folder/started"

answer() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
unknown() { answer '"error":{"code":-32601,"message":"no such method"}'; }
text() { answer "\"result\":{\"resultType\":\"complete\",\"content\":[{\"type\":\"text\",\"text\":\"$1\"}]}"; }

while IFS= read -r line; do
    printf '%s\n' "$line" >> "$folder/got"
    id=$(printf '%s' "$line" | sed -n 's/^{"jsonrpc":"2.0","id":\([0-9]*\),.*/\1/p')
    case $mode$line in
    mute*) ;;
    new*'"method":"server/discover"'*)
        answer '"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"ttlMs":0,"cacheScope":"private"}' ;;
    ignores*'"method":"server/discover"'*) ;;
    new*'"method":"initialize"'*) unknown ;;
    *'"method":"initialize"'*)
        answer '"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}' ;;
    *'"method":"tools/list"'*)
        tools=
        for tool in $(cat "$folder/tools" 2> /dev/null || echo "hello fail slow exit"); do
            tools="$tools${tools:+,}{\"name\":\"$tool\",\"inputSchema\":{\"type\":\"object\"}}"
        done
        answer "\"result\":{\"resultType\":\"complete\",\"ttlMs\":0,\"cacheScope\":\"private\",\"tools\":[$tools]}" ;;
    *'"method":"tools/call"'*'"name":"hello"'*) text "hello$MARK" ;;
    *'"method":"tools/call"'*'"name":"fail"'*) answer "\"error\":{\"code\":-32603,\"message\":\"it failed$MARK\"}" ;;
    *'"method":"tools/call"'*'"name":"slow"'*) ;;
    *'"method":"tools/call"'*'"name":"exit"'*) exit 3 ;;
    *) [ -z "$id" ] || unknown ;;
    esac
done
