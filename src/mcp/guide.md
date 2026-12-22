# se in one page

A program is a pipeline of commands. It starts with the whole file as one view
(a range of bytes). Each command narrows, splits, prints, or edits views.

| Command | Effect |
|---|---|
| `x/re/` | replace each view with its matches |
| `y/re/` | replace each view with the text between matches |
| `g/re/`, `v/re/` | keep views that contain a match / that do not |
| `+`, `-` | widen to the enclosing `()[]{}` block / go inside the first one |
| `~2/text/` | keep views containing text within 2 typos |
| `p`, `=` | print the view / its byte offsets as start,end,length |
| `s/re/new/g` | substitute; without `g`, only the first match in each view |
| `c/text/` | replace the whole view; `c//` deletes it |
| `{ ... }` | run a pipeline on each view |
| `/re/ { ... }` | run it only on views that match; others pass through |
| `@{ ... }` | run awk, with each view as one record |

`x/.*\n?/` splits into lines. A program that starts with `/re/` does so by
itself, so `/re/` alone is grep.

Regexes use Rust syntax: no backreferences or look-around. `^` and `$` match at
line breaks; `.` stops at them unless the `s` flag is given: `x/BEGIN.*?END/s`.
Flags go after the last delimiter: `i` ignore case, `s` dot matches newline. Any
character can be the delimiter: `s#/usr#/opt#g`. In replacements `$1` is a group,
`$0` the match, `$$` a dollar sign, and `\U$1\E` upper case.

## Examples

Print

- lines with a match: `/TODO/`
- only the matches: `x/[A-Z]+-[0-9]+/ p`
- lines with A but not B: `x/.*\n?/ g/A/ v/B/ p`
- the block around a match: `x/timeout/ + p`
- multi-line functions that contain unwrap: `x/^fn .*?^\}/s g/unwrap/ p`
- likely misspellings: `x/\w+/ ~1/receive/ v/^receive$/ p`

Count and sum

- `x/.*\n?/ @{ n[$1]++ END { for (k in n) print k, n[k] } }`
- `x/.*\n?/ @{ sum += $3 END { print sum, sum / NR } }`
- CSV-like: `x/.*\n?/ @{ BEGIN { FS = "," } $2 > 100 { print $1 } }`

Edit

- everywhere: `s/old_name/new_name/g`
- only on matching lines: `/^import / { s/foo/bar/g }`
- only inside matching functions: `x/^fn test_.*?^\}/s { s/unwrap\(\)/expect("test")/g }`
- delete lines: `x/.*\n?/ g/DEBUG/ c//`
- reorder: `s/(\w+), (\w+)/$2 $1/g`
- insert after a line: `s/^mod a;\n/$0mod b;\n/`

## Common mistakes

- Nothing printed: selectors are silent, so end with `p`.
- `p` after an edit prints the old text; edits need no `p`.
- `x/.*\n?/ s/a/b/` replaces the first match on every line; add `g` for all.
- `+` counts brackets; ones inside strings and comments count too.
- awk here has no `getline`, redirection, or `system`.
