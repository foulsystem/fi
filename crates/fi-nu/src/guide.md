Runs a Nushell command. This is not bash. Variables, `def`, `$env` and `cd` persist
between calls, but may be reset when the user sends a new message.

Output
- Only the last pipeline's value is shown. `print` the earlier ones.
- A failing external command stops the rest. To go on, use `try { ^cmd }`, or
  `^cmd | complete`, which returns stdout, stderr and exit_code. `rg` without a match does not fail.
- Commands have no terminal and no stdin.

Search
- `^rg 'a|b'` searches the contents of files, and leaves out those git ignores. Without rg:
  `idx init . --wait --no-watch | ignore; idx search --regex 'a|b' --limit 1000`. Run both
  each time: the index does not follow changes.
- For a part of a file, find its lines with `^rg -n`, then `read` that range, instead of
  `open --raw` on all of it.

Redirects and pipes: `o>`, `e>`, `o+e>`, then `>>` to append, after an external command.
- `^cmd o> f`, `^cmd e> /dev/null`, `^cmd o+e> f`, `^cmd o>> f`.
- `^cmd o+e>| lines` pipes both streams, `^cmd e>| x` only stderr.
- `&>`, `1>`, `2>`, `>>` and `2>&1` are bash: `2>` and `2>&1` fail, the others become arguments of the command.
  A bare `>` compares and writes nothing.

Sequence and variables
- `a; b`. `try { a } catch { b }` replaces `a || b`; `&&` does not exist.
- `let a = 1`. `mut a = 1` then `$a = 2`. `$env.A = "b"` is for the next calls and commands,
  `with-env {A: b} { cmd }` for one block.
- `$env.VAR`, or `$env.VAR?` if it may be missing, replaces `$VAR`. A command's value is
  `(cmd)`, not `$(cmd)`.
- A path from a variable is `$"($dir)/src"`: `$dir/src` is an error.
- Blocks, with no `then` or `done`: `if $x > 1 { a } else { b }`, `for f in [a b] { print $f }`.
  `let`, `mut` and `for` are statements: `let x = (a | b)`, or `each` for a pipeline.
- A list is `[a b c]`, a range `1..3`, a heredoc `r#'text'# | save -f file`.

Commands
- Nushell's own `ls`, `find`, `sort`, `ps`, `du`, `date`, `which` and `open` take their
  own flags and return tables. `^name` runs the external one.
- `head -n 3` is `first 3`, `wc -l` is `lines | length`, `cat f` is `open --raw f`,
  `mkdir -p d` is `mkdir d`. `help <cmd>` lists the flags.

Strings
- '...' is literal. Use it for regexes, paths and anything with a backslash: "\." is an error.
- $"n = ($n) \(x)" interpolates. A literal parenthesis is \(.
- r#'...'# can hold any quote.

Data
- `open f.json` returns data, `open --raw f` returns text.
- The output of an external command is text: add `| lines` or `| from json`.
- A missing column is an error. Use `get name?`.
- `ls x*` fails when nothing matches. `glob x*` returns an empty list.
- Closures name their parameter: {|f| $f.name }
- Case-insensitive match: =~ '(?i)text'
