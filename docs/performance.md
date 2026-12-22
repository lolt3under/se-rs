# Performance notes

These are measurements from one laptop, against the BSD tools shipped with
macOS. They describe the tested workloads; they are not a blanket promise that
`se` beats every sed, grep, awk, or ripgrep build.

Run `scripts/bench.sh` to repeat the comparison on the same machine or collect a
new set of results elsewhere.

## Results of 2026-12-21

CPU seconds (user + system), best of three, on a 294 MiB synthetic log of the
kind `scripts/bench.sh` generates, output to `/dev/null`. Apple silicon, macOS
(Darwin 24.6.0), default release profile without `target-cpu=native`. "Before"
is commit `26da79d`. The machine was busy with other work, so CPU time is given
instead of wall time, and differences under about 20% mean nothing.

| Workload | Before | Now | macOS tool |
|---|---:|---:|---:|
| `s/foo/bar/g` | 0.56 | 0.36 | sed 4.66 |
| `x/.*\n?/ { s/foo/bar/ }` | 4.23 | 0.41 | sed 4.95 |
| `s/pid ([0-9]+)/P$1/g` | 1.80 | 1.10 | sed 5.51 |
| `/ERROR/` | 0.09 | 0.10 | grep 1.31 |
| `/error/i` | 4.65 | 0.20 | grep 9.84 |
| `/ERROR.*peer/` | 4.00 | 0.18 | grep 1.36 |
| `x/.*\n/ v/ERROR/ p` | 0.20 | 0.24 | grep 1.93 |
| `x/.*\n?/ ~1/connection/ p` | 3.26 | 0.24 | |
| `x/.*\n?/ @{ s += $3 END { print s } }` | 9.78 | 1.07 | awk 18.84 |

Plain literal searches were already fast and did not improve. GNU grep, gawk,
mawk, and ripgrep were not measured and may narrow or reverse these results. Do
not repeat these ratios without naming the macOS versions.

Searching a directory of 20,000 small files (156 MiB on disk) for a word that
occurs in 100 of them, on the same busy 8-core machine, best of three wall times:

| Command | Seconds |
|---|---:|
| `se -r '/needle_here/' .` | 0.62 |
| `se -r --diff 's/needle_here/x/g' .` | 0.82 |
| `grep -rnE needle_here .` (macOS) | 3.05 |

An MCP `search` over that tree took 725 ms, over a 400-file part of it 17 ms, and
a `query` on given text 0.5 ms (medians of 20 calls to a running server).

## Where the time goes

Literal patterns use the `memchr` crate's vectorized substring search. Other
patterns use `regex-automata`, which extracts literals of its own.

The optimizer recognizes pipelines that split a buffer into lines only to test
or edit each one, and searches the whole buffer instead:

- `x/.*\n?/ g/re/` and `v/re/`, and the short form `/re/`, find a match and then
  extend it to the ends of its line;
- `x/.*\n?/ { s/re/text/ }` substitutes across the buffer, counting matches
  per line.

This is valid only if no match of `re` can cross a newline, which is decided from
the parsed pattern. `/[^a]+/` can match a newline, so it takes the slower path;
`/[^a\n]+/` does not. A property test compares optimized and unoptimized runs.

The awk action splits fields only when one is used and reads numbers and text
from the input without copying.

## Memory behavior

Memory depends on the program:

- read-only selectors over a mapped file borrow input ranges;
- stdin uses a 4 MiB anonymous mapping and spills larger input to a temporary
  file that is then mapped;
- a lone `s` writes its result as it goes and stores nothing;
- `s` in a block or with other commands, and `c`, store one record per edit,
  plus the rendered text when the replacement has references;
- `r//` allocates the full reduced result;
- awk stores variables, fields, and associative arrays in owned memory.

Dense substitution in a block, or with `-i`, therefore needs memory proportional
to the number of matches.

## Reproduce the benchmark

The script is macOS-oriented because its baselines and file-size command are
the BSD versions:

```sh
scripts/bench.sh 1
```

The argument is the requested size in GiB. The generator writes a deterministic
seed log under `${TMPDIR:-/tmp}/se_bench.log` and doubles it until it reaches
the requested size. Existing data at or above that size is reused.

Before publishing a new table:

1. record the exact commit, compiler, machine, OS, and power mode;
2. state whether `target-cpu=native` was used;
3. include GNU grep and ripgrep if the claim mentions them;
4. report all samples or at least a dispersion measure, not only the best run;
5. verify command outputs before timing them;
6. keep the generated input or its generator stable.
