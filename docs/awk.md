# The awk action

## Name

`@{ ... }` runs a compact awk-like interpreter over the current `se` view
stream. It is meant for arithmetic, columns, counters, associative arrays, and
formatted reports after structural selection.

The language is POSIX awk without the parts that do their own input and output:
there is no `getline`, no redirection or pipes, and no `system()`. Use the shell
for files and pipes.

## Records come from the structural pipeline

Classic awk decides that one input line is one record. `se` decides records
before the awk action. Each incoming view becomes `$0` and increments `NR`.

For ordinary lines:

```text
x/.*\n?/ @{ AWK_PROGRAM }
```

For quoted strings:

```text
x/"[^"]*"/ @{ AWK_PROGRAM }
```

For matched blocks:

```text
x/marker/ + @{ AWK_PROGRAM }
```

This is the main reason the action exists inside `se`. Field processing no
longer decides the structure of the source.

## Program form

The text between `@{` and its matching `}` is parsed as awk source. It may
contain:

- `BEGIN { ... }` blocks, run before the first record;
- pattern-action rules such as `$3 > 10 { print $1 }` or `/start/, /end/`; a
  pattern without a block prints the record;
- plain statements outside any block, run once per record;
- `END { ... }` blocks, run after the last record;
- `function name(params) { ... }` definitions.

Statements end at a newline or semicolon. A line may continue after a comma,
`{`, `&&`, `||`, `do`, `else`, or a trailing backslash.

At the top level of a program, `BEGIN` and `END` run once per invocation, however
many files are named. Inside a `{ ... }` block they run once per execution of the
block, and variables keep their values between executions.

`-v name=value` on the `se` command line assigns a variable before `BEGIN`.

An expression on its own is a pattern, not a statement: `$1 > 5` prints matching
records, as in awk.

Braces in a double-quoted string, in a regex, or after an awk `#` comment do not close the
outer action. Quote the complete `se` program with single quotes in the shell.

## Records and fields

`$0` is the current record without its trailing LF or CRLF. `$1` through `$NF`
are one-based fields. `$(expression)` selects a computed field. A missing field
is the uninitialized value, which prints as an empty string and converts to
zero.

<!-- tested: awk.fields -->
```console
$ printf 'alpha beta gamma\none two\n' |
> se 'x/.*\n?/ @{ print NR, NF, $1, $NF }'
1 3 alpha gamma
2 2 one two
```

The predefined variables are:

| Variable | Value |
|---|---|
| `NR` | number of records received by this awk action |
| `FNR` | the same, restarting at each input file |
| `NF` | number of fields in the current record |
| `FILENAME` | current input; empty for standard input |
| `RSTART`, `RLENGTH` | position and length found by the last `match()` |
| `ENVIRON` | array of environment variables |

`NF` may be assigned. Shrinking it drops fields; growing it adds empty fields
and rebuilds `$0` with `OFS`. Assigning `$0` resplits the new record. Assigning
`$n` updates that field and rebuilds `$0`.

`ARGC` and `ARGV` are not provided. The outer CLI owns file iteration.

## Field splitting

`FS` controls how `$0` is split:

| `FS` value | Rule |
|---|---|
| one space, the default | split on runs of spaces, tabs, and newlines; trim ends |
| empty string | split into characters |
| one character | split at that character and keep empty interior/end fields |
| several characters | a regular expression; split at each match |

`FS="[,:]+"` therefore means "one or more comma or colon characters", and
`FS="|"` is a literal bar. A new `FS` applies from the next record on.

`OFS` is inserted between arguments to `print` and between fields when `$0` is
rebuilt. It defaults to one space. `ORS` follows every `print` and defaults to
one newline.

<!-- tested: awk.separator -->
```console
$ printf 'root:x:0:0\nnobody:x:65534:65534\n' |
> se 'x/.*\n?/ @{ BEGIN { FS=":"; OFS="\t" } print $1, $3 }'
root	0
nobody	65534
```

That example reads the user name and numeric UID from passwd-shaped text. It
does not consult NSS and should not replace `getent passwd` for account lookup.

`SUBSEP` joins the components of a multi-index array key. Its default is the
ASCII file-separator character.

## Values and conversion

Values are numbers, strings, or uninitialized. Strings are bytes: input that is
not valid UTF-8 passes through unchanged, and each invalid byte counts as one
character.

Arithmetic converts an operand to a number. Concatenation converts it to a
string. Input that looks like a number, such as a field, a `split` element, or a
`-v` value, compares as one: `$1 == 1` holds for `1.0`. A string constant never
does, so `"10" < "9"` is true. Strings compare by byte value, not by locale.

Uninitialized values are useful for counters:

```text
count[$1]++
total += $2
```

They are dangerous when initializing a minimum from data that may be positive
or negative. Use `NR == 1` for the first record rather than assuming zero is a
valid starting minimum.

Integers print in full. Other numbers are converted with `OFMT` by `print` and
with `CONVFMT` elsewhere; both default to `%.6g`.

## Operators

From high to low precedence, the useful families are:

- field selection `$expr` and calls `name(args)`;
- exponentiation `^`;
- unary `+`, `-`, `!`, and pre/post `++` or `--`;
- multiplication, division, and remainder: `* / %`;
- addition and subtraction: `+ -`;
- string concatenation by adjacency;
- comparisons `< <= > >= == !=`;
- regex match `~` and `!~`, whose right side is `/regex/` or a string;
- membership `key in array` and `(i, j) in array`;
- logical `&&` and `||`;
- ternary `condition ? yes : no`;
- assignment `= += -= *= /= %= ^=`.

Logical operators short-circuit. Division or remainder by zero is a runtime
error and makes `se` exit nonzero.

## Printing

`print` with no arguments writes `$0 ORS`. With arguments, it converts each
value, joins them with `OFS`, and writes `ORS`.

`printf` accepts a format followed by values and does not append `ORS`. The
implementation covers the common integer, radix, floating, string, character,
width, precision, sign, zero-fill, and left-alignment forms.

<!-- tested: awk.format -->
```console
$ printf 'cpu 7.5\nmemory 128\n' |
> se 'x/.*\n?/ @{ printf "%-10s %8.2f\n", $1, $2 }'
cpu            7.50
memory       128.00
```

Use `sprintf(format, values...)` to build the same formatted string without
printing it immediately.

## Arithmetic reports

### Sum a column

<!-- tested: awk.sum -->
```console
$ printf 'apples 12\npears 8\nplums 5\n' |
> se 'x/.*\n?/ @{ sum += $2 END { print sum } }'
25
```

### Compute an average

<!-- tested: awk.average -->
```console
$ printf 'a 10\nb 20\nc 25\n' |
> se 'x/.*\n?/ @{ sum += $2 END { printf "%.2f\n", sum/NR } }'
18.33
```

An empty input leaves `NR` at zero, so this exact formula would divide by zero.
For data that may be empty:

```text
END { if (NR) printf "%.2f\n", sum/NR; else print "no records" }
```

### Print rows passing a numeric condition

<!-- tested: awk.filter -->
```console
$ printf 'ada math 91\nlin math 72\ngrace math 88\n' |
> se 'x/.*\n?/ @{ if ($3 >= 80) print $1, $3 }'
ada 91
grace 88
```

For regex filtering, either select views before `@{ ... }`, which is faster, or
use a pattern:

<!-- tested: awk.pattern -->
```console
$ printf 'ada math 91\nlin art 72\ngrace math 88\n' |
> se 'x/.*\n?/ @{ $2 ~ /^ma/ { print $1 } }'
ada
grace
```

### Find minimum and maximum

<!-- tested: awk.minmax -->
```console
$ printf '%s\n' -4 12 3 -9 |
> se 'x/.*\n?/ @{ if (NR==1 || $1<min) min=$1; if (NR==1 || $1>max) max=$1 END { print min, max } }'
-9 12
```

The `NR==1` branch handles all-positive and all-negative data correctly.

### Compute a percentage

<!-- tested: awk.percent -->
```console
$ printf 'cache 30\ndb 20\ncache 50\n' |
> se 'x/.*\n?/ @{ total += $2; if ($1=="cache") cache += $2 END { printf "%.1f%%\n", 100*cache/total } }'
80.0%
```

Guard `total` when zero values or empty data are possible.

## Associative arrays

Arrays are created on first assignment and use string keys.

```text
count[$1]++
pair[$1, $2] = $3
```

Use `key in array` to test membership without creating the element. Use
`delete array[key]` for one element and `delete array` for the whole array.

### Count named categories

<!-- tested: awk.count -->
```console
$ printf 'GET /\nPOST /login\nGET /health\nGET /\n' |
> se 'x/.*\n?/ @{ count[$1]++ END { print count["GET"], count["POST"] } }'
3 1
```

### Count distinct values

<!-- tested: awk.unique -->
```console
$ printf 'red\nblue\nred\ngreen\n' |
> se 'x/.*\n?/ @{ seen[$1]=1 END { n=0; for (k in seen) n++; print n } }'
3
```

`for (key in array)` visits keys in the order they were first created. Other awks
do not promise any order, so do not rely on it in a program meant to be portable.

## Control flow

The interpreter supports:

```text
if (condition) statement
if (condition) statement else statement
while (condition) statement
do statement while (condition)
for (init; condition; post) statement
for (key in array) statement
break
continue
next
exit [status]
return [value]
```

A statement may be a brace block. `next` stops the current record and proceeds
to the next incoming view. `break` and `continue` outside a loop are errors.
`exit` stops reading input, runs `END`, and sets the exit status of `se`.

<!-- tested: awk.control -->
```console
$ printf 'ann 42\nbob 68\ncy 91\n' |
> se 'x/.*\n?/ @{ if ($2<50) grade="fail"; else if ($2<75) grade="pass"; else grade="distinction"; print $1, grade }'
ann fail
bob pass
cy distinction
```

## String functions

| Function | Result |
|---|---|
| `length()` or `length(value)` | number of characters; of an array, its elements |
| `substr(text, start)` | text from one-based character position |
| `substr(text, start, count)` | at most `count` characters |
| `index(text, needle)` | one-based character position, or zero |
| `tolower(text)` | Unicode lowercase conversion |
| `toupper(text)` | Unicode uppercase conversion |
| `split(text, array)` | split with `FS`, replace array, return field count |
| `split(text, array, separator)` | split with a separator or `/regex/`, by the rules for `FS` |
| `sprintf(format, values...)` | formatted string |
| `match(text, regex)` | position of the leftmost match, or zero |
| `sub(regex, text)`, `sub(regex, text, target)` | replace the first match in `$0` or `target` |
| `gsub(regex, text)`, `gsub(regex, text, target)` | replace all matches; return the count |

In the replacement text of `sub` and `gsub`, `&` is the match and `\\&` in a
string constant is a literal ampersand.

<!-- tested: awk.gsub -->
```console
$ printf 'a-b-c\n' | se 'x/.*\n?/ @{ n = gsub(/-/, "<&>"); print n, $0 }'
2 a<->b<->c
```

<!-- tested: awk.strings -->
```console
$ printf 'alice engineering\n' |
> se 'x/.*\n?/ @{ print toupper($1), substr($2, 1, 4), length($2) }'
ALICE engi 11
```

### Split a field again

<!-- tested: awk.split -->
```console
$ printf 'archive backup.2026.08.tar\n' |
> se 'x/.*\n?/ @{ n=split($2, part, "."); print $1, n, part[n] }'
archive 4 tar
```

A one-character separator is literal. A dot here means a dot, not regex "any
character".

## User functions

<!-- tested: awk.function -->
```console
$ printf '5\n10\n' |
> se 'x/.*\n?/ @{ function fact(n) { return n < 2 ? 1 : n * fact(n - 1) } { print fact($1) } }'
120
3628800
```

Scalars are passed by value and arrays by reference. Extra parameters serve as
local variables. Runaway recursion is an error, not a crash.

## Math functions

The numeric builtins are:

| Function | Meaning |
|---|---|
| `sin(x)`, `cos(x)` | radians |
| `atan2(y, x)` | angle in radians |
| `exp(x)`, `log(x)` | exponential and natural logarithm |
| `sqrt(x)` | square root |
| `int(x)` | truncate toward zero |
| `rand()` | pseudo-random number in `[0, 1)` |
| `srand()`, `srand(seed)` | reseed and return the previous seed |

The generator is deterministic until `srand` is called. Do not use it for
passwords, tokens, sampling that must resist manipulation, or cryptography.

## Differences from other awks

Not implemented:

- `getline`, `system()`, pipes, and file redirection;
- `ARGC`, `ARGV`, and `RS` (records are views);
- GNU extensions such as `gensub`, `strftime`, `asort`, and `length`-prefixed
  regex operators.

Behaves differently:

- where alternatives of a regex can match at the same position, the first one
  wins, as in Perl and ripgrep. POSIX picks the longest: `match("ab", /a|ab/)`
  sets `RLENGTH` to 1 here and 2 there. Put the longer alternative first;
- strings compare by byte value regardless of locale;
- a trailing CR is removed from the record along with the LF.

`tests/awk.rs` pins the language, and `tests/scripts/differential.py` compares
random programs with the awk installed on the machine.
