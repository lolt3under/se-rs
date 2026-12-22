# Changelog

This file records user-visible changes. The project follows Semantic Versioning.

## Unreleased

## 1.0.0 - 2026-12-21

### Added

- `se --mcp`, a local Model Context Protocol server with `search`, `query`,
  `replace`, `edit`, and `help` tools for AI agents. `--read-only` leaves out the
  tools that write. See `docs/mcp.md`.
- `-r` walks directories, honoring `.gitignore`, with `-g`, `--hidden`, and
  `--no-ignore`.
- `-H` prefixes output with `FILE:LINE:`, and `--diff` shows edits as a unified
  diff without making them.
- Structural selectors, substitutions, blocks, tree navigation, fuzzy matching,
  concept matching, and the awk action language.
- Memory-mapped file input, buffered stdin, atomic in-place writes, and macOS
  kqueue watch mode.
- Compatibility suites derived from common grep, ripgrep, sed, and awk behavior.
- awk: regex matching (`~`, `!~`, `/re/`), `sub`, `gsub`, `match`, user functions,
  pattern-action rules and ranges, `do`, `exit`, `printf "%*d"`, and the variables
  `FNR`, `FILENAME`, `RSTART`, `RLENGTH`, `CONVFMT`, `OFMT`, and `ENVIRON`.
- `\U \L \u \l \E` in replacements, `\xNN` in `c` and `r`, and `#` comments.
- Options `-f`, `-v`, and `--exit-status`; `-` names standard input.
- Randomized property tests, coverage-guided fuzz targets, and a script that
  compares `se` with the installed grep, sed, and awk.

### Changed

- Errors exit with status 2 instead of 1.
- awk `BEGIN` and `END` run once per invocation instead of once per file.
- awk statements end at a newline. An expression on its own is a pattern that
  prints matching records; it used to be evaluated and ignored.
- awk `FS` longer than one character is a regular expression, and the default
  `FS` splits on blanks only, not on other Unicode whitespace.
- awk string constants compare as strings even if they look like numbers.
- A substitution sees the result of earlier ones on the same view.
- Unreadable files are reported and skipped; the remaining files are processed.
- `-i` on a symbolic link edits its target instead of replacing the link.
- Several times faster on line filters, per-line substitutions, regex searches,
  fuzzy matching, and awk; see `docs/performance.md`.
- Updated `anyhow` and `memmap2` to releases that address their current RustSec
  unsoundness advisories.

- With `-r`, `-i`, and `--diff`, several files are processed in parallel.

### Fixed

- `-i` no longer overwrites a file that another program changed during the edit,
  and keeps extended attributes and ACLs.
- A file truncated while it is read ends the run with an error instead of a
  "Bus error" crash.
- Repeated `sub` calls on one long record no longer copy it each time.
- Crashes on deeply nested programs, on `s`, `=`, or `+` after `c` or `r`, and on
  huge awk widths and field numbers.
- `s/x*/y/g` no longer matches the empty string right after a match.
- Lines with invalid UTF-8 are no longer split at the invalid bytes.
- Backups made by `-i=.bak` are not written through an existing symbolic link.
- FIFOs and process substitution can be read, and failed writes are reported.
- `se ... | head` stops as soon as `head` does.

### Known limitations

- Watch mode requires macOS.
- `se` is not a command-line-compatible replacement for grep, ripgrep, sed, or
  awk. It covers their common text-processing jobs with its own language.
