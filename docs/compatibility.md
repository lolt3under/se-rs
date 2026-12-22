# Compatibility notes

- Last audited: **2026-12-21**
- Corpus: [`tests/compatibility.rs`](../tests/compatibility.rs)
- Status: **251 static cases; 249 compatible; 2 permanent differences**

This file records every mismatch found by the static compatibility audit. It is
an inventory, not a claim that `se` should become a drop-in CLI replacement for
all four tools. The corpus translates behavior into `se` programs where the
operation is expressible. It also includes a focused set of important missing
semantics so that omissions remain visible and executable.

## How to run the corpus

The normal compatibility target is green. It checks all compatible cases
against the desired behavior and checks every known failure against `se`'s
currently observed behavior:

~~~sh
cargo test --test compatibility
~~~

The full audit compares all 251 cases with the desired grep/ripgrep/sed/awk
behavior. It reports the two permanent differences below and nothing else:

~~~sh
cargo test --test compatibility full_compatibility_audit -- --ignored --nocapture
~~~

When fixing a failure:

1. Change the implementation.
2. Run the full audit and confirm that the named case now passes.
3. Remove its `KnownFailure` entry from `tests/compatibility.rs`.
4. Remove its entry here.
5. Run `cargo test --all-targets`.

The known-failure test pins the current incorrect stdout, success/error status,
and a stable stderr fragment. An accidental behavior change therefore cannot
silently turn one known failure into a different failure.

## Upstream source snapshots

The test vectors were translated from or inspired by these exact upstream
snapshots:

| Family | Upstream snapshot | Main material consulted |
|---|---|---|
| GNU grep | [`79da8e07613966b9e53c7ef31b4765d39f98044d`](https://git.savannah.gnu.org/cgit/grep.git/commit/?id=79da8e07613966b9e53c7ef31b4765d39f98044d) | `tests/ere.tests`, empty-line, anchors, backrefs, UTF-8, NUL, long-pattern tests |
| ripgrep | [`3fce3b5bb0236da2df6d99672afb8a719642eca7`](https://github.com/BurntSushi/ripgrep/commit/3fce3b5bb0236da2df6d99672afb8a719642eca7) | `tests/misc.rs`, `multiline.rs`, `binary.rs`, `feature.rs`, `regression.rs` |
| GNU sed | [`1cfb077a6087b5e62efd727678fd6f11d3771c04`](https://git.savannah.gnu.org/cgit/sed.git/commit/?id=1cfb077a6087b5e62efd727678fd6f11d3771c04) | substitution replacement/options, addresses, regex errors, stdin and NUL tests |
| GNU awk | [`edcf238aaec147483d10bf2adfb030b17504a74f`](https://git.savannah.gnu.org/cgit/gawk.git/commit/?id=edcf238aaec147483d10bf2adfb030b17504a74f) | fields, scalar coercion, arrays, formatting, builtins, control flow |

Expected values were also spot-checked against locally installed BSD grep,
ripgrep 15.2.0, BSD sed, and One True Awk where their semantics overlap.

Two expectations in the corpus were wrong and were corrected on 2026-12-21
after checking installed tools: grep does terminate a final matching line that
had no newline, and awk prints `1e20` in full.

## Results

| Family | Cases | Passing | Failing |
|---|---:|---:|---:|
| grep | 63 | 62 | 1 |
| ripgrep | 28 | 28 | 0 |
| sed | 56 | 55 | 1 |
| awk | 104 | 104 | 0 |
| **Total** | **251** | **249** | **2** |

## Permanent differences

### `grep.ere_backreference`

- Program: `x/.*\n?/ g/^(a)\1$/ p`
- Input: `"aa\nab\n"`
- GNU grep prints `"aa\n"`. `se` exits 2 with `Invalid regex`.
- Reason: the regex engine guarantees linear-time matching, which rules out
  backreferences in patterns. References in replacements work.

### `sed.literal_dollar`

- Program: `x/.*\n?/ { s/x/$$/ }`
- Input: `"x\n"`
- GNU sed prints `"$$\n"`. `se` prints `"$\n"`.
- Reason: `se` uses the ripgrep replacement dialect, where `$` introduces a
  reference and `$$` is a literal dollar sign. sed's rule would break `$1`.

## Differences outside the corpus

- Regex alternation takes the first alternative that matches, not the longest
  as POSIX specifies.
- `[^a]` matches a newline when the view contains one. sed and grep never show
  the newline to the pattern. Write `[^a\n]` in a line view.
- `s/re/text/` on an empty document may insert text; sed has no line to edit.
  With `x/.*\n?/ { ... }` the two agree.
- The awk differences are listed in [the awk guide](awk.md#differences-from-other-awks).

## Comparing with the installed tools

`tests/scripts/differential.py` runs random filters, substitutions, and awk
programs through `se` and the system's grep, sed, and awk, and prints
disagreements:

~~~sh
tests/scripts/differential.py target/release/se --cases 5000
~~~

Some disagreement is expected where awks differ among themselves:
`index(s, "")`, comparing a field past `NF`, `%c` of zero, and locale collation.
