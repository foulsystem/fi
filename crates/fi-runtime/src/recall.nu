# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

# `recall`: the entries of this session, read through `fi entries`. fi-runtime puts in the path of
# fi and the number of the session.

# A value of the input of a call, its strings as they are.
def _recall_value [value: any] {
    match ($value | describe --detailed).type {
        "string" => $value
        "record" => ($value | items {|key, value| $"($key): (_recall_value $value)" } | str join "\n")
        "list" => ($value | each {|value| _recall_value $value } | str join "\n")
        _ => ($value | to nuon)
    }
}

def _recall_content [content: list] {
    $content | each {|piece| $piece.text? | default $"[($piece.media?.mime?)]" } | str join "\n"
}

# The number, role and text of an entry, without the calls in `skipped` and their results.
def _recall_entry [entry: record, skipped: list] {
    let shown = if $entry.user? != null {
        {role: "user", text: (_recall_content $entry.user)}
    } else if $entry.assistant? != null {
        let parts = $entry.assistant.parts | each {|part|
            if $part.call? == null {
                $part.text
            } else if $part.call.id not-in $skipped {
                $"($part.call.name)\n(_recall_value $part.call.input)"
            }
        }
        {role: "assistant", text: ($parts | str join "\n")}
    } else if $entry.results? != null {
        let results = $entry.results | where call not-in $skipped
        {role: "output", text: ($results | each {|result| _recall_content $result.content } | str join "\n")}
    } else if $entry.effort? != null {
        {role: "effort", text: $entry.effort}
    } else if $entry.report? != null {
        let report = $entry.report
        let ended = match $report.ended {
            {failed: $why} => $"failed \(($why)\)"
            $ended => $ended
        }
        {role: "report", text: $"session ($report.session), ($ended): ($report.task)\n($report.text)"}
    } else {
        {role: "compaction", text: ($entry.compaction.view? | default "[native]")}
    }
    {entry: $entry.id, ...$shown}
}

# Searches the earlier entries of this session for a regex, or shows the entry of a number. With
# --all, searches every session for words, and shows an entry of any.
def recall [query: any, --all] {
    let fi = @fi@
    let number = ($query | describe) == "int"
    if $all and not $number {
        let hits = ^$fi search --json -- $query | from json --objects
        if ($hits | is-empty) {
            return $"no entry matches ($query)"
        }
        return $hits
    }
    let session = if $all { [--entry $query] } else { [@session@] }
    # The first line is the session, and some move its head.
    let entries = ^$fi entries ...$session | from json --objects | skip 1 | where head? == null
    if $number {
        let found = $entries | where id == $query
        if ($found | is-empty) {
            error make {msg: $"no entry ($query) in this session"}
        }
        let entry = $found | first
        let shown = _recall_entry $entry []
        let text = if $entry.results? == null {
            $shown.text
        } else {
            # Each result under its call: several may be of one tool.
            let made = $entries | each {|entry|
                $entry.assistant?.parts? | default [] | each {|part| $part.call? } | compact
            } | flatten
            $entry.results | each {|result|
                let call = $made | where id == $result.call | get 0?
                let input = $call.input? | to json --raw | str substring --grapheme-clusters 0..<200
                $"[($call.name?) ($input)]\n(_recall_content $result.content)"
            } | str join "\n"
        }
        # Where the results of its calls are.
        let calls = $entry.assistant?.parts? | default [] | each {|part| $part.call?.id? } | compact
        let answers = $entries | where {|entry|
            $entry.results? | default [] | any {|result| $result.call in $calls }
        } | each {|entry| $"\n[results: #($entry.id)]" } | str join
        return $"#($query) ($shown.role)\n($text)($answers)"
    }
    # The calls of `recall`: else each search finds itself.
    let searches = $entries | each {|entry|
        $entry.assistant?.parts? | default [] | where {|part|
            # The input may be anything, one the tool refused too.
            $part.call?.name? == "nu" and (try {
                $part.call.input.command =~ '(?m)(^|[;|({=])\s*recall[ \t]+[^\s;|)}]'
            } catch { false })
        } | each {|part| $part.call.id }
    } | flatten
    let matches = $entries
        | each {|entry| _recall_entry $entry $searches }
        | where role in ["user" "assistant" "output" "report"]
        | where text =~ ('(?im)' + $query)
    if ($matches | is-empty) {
        return $"no entry matches ($query)"
    }
    $matches | each {|row|
        # 200 characters around the start of the first match.
        let at = $row.text | split row --regex ('(?im)' + $query) --number 2 | first
            | str length --grapheme-clusters
        let excerpt = $row.text
            | str substring --grapheme-clusters ([($at - 100) 0] | math max)..<($at + 100)
            | str replace --all --regex '\s+' ' '
        {entry: $row.entry, role: $row.role, excerpt: $excerpt}
    }
}
