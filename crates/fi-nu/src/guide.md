Runs a Nushell command. This is not bash. Variables, `def`, `$env` and `cd` persist
between calls, but may be reset when the user sends a new message.

Output
- Only the last pipeline's value is shown. `print` the earlier ones.
- A failing external command stops the rest. To go on, use `try { ^cmd }`, or
  `^cmd | complete`, which returns stdout, stderr and exit_code.
- Commands have no terminal and no stdin.

Search
- `^rg 'a|b'` searches the contents of files, and leaves out those git ignores. Without rg:
  `idx init . --wait --no-watch | ignore; idx search --regex 'a|b' --limit 1000`. Run both
  each time: the index does not follow changes.

From bash
- `a && b`         a; b
- `a || b`         try { a } catch { b }
- `cmd 2>&1 | x`   ^cmd o+e>| x       (external commands only)
- `cmd > f`        cmd o> f           (a bare `>` compares and writes nothing)
- `$(cmd)`         (cmd)
- `$VAR`           $env.VAR, or $env.VAR? if it may be missing
- `export A=b`     $env.A = "b"
- `mkdir -p d`     mkdir d
- heredoc          r#'text'# | save -f file
- `^name` runs the external command when Nushell has its own: ls, find, sort, ps, du,
  date, which, open.

Strings
- '...' is literal. Use it for regexes, paths and anything with a backslash: "\." is an error.
- $"n = ($n)" interpolates. A literal parenthesis is \(.
- r#'...'# can hold any quote.

Data
- `open f.json` returns data, `open --raw f` returns text.
- The output of an external command is text: add `| lines` or `| from json`.
- A missing column is an error. Use `get name?`.
- `ls x*` fails when nothing matches. `glob x*` returns an empty list.
- Closures name their parameter: {|f| $f.name }
- Case-insensitive match: =~ '(?i)text'
