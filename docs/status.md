# Implementation status

This page is the short inventory. Syntax and examples live in
[the command language](language.md); compatibility details live in
[compatibility notes](compatibility.md).

## Working and covered by tests

The editor currently implements:

- `x` extraction, `y`/`z` splitting, `g` keep, and `v` reject selectors;
- `p` output and `=` byte-coordinate output;
- `s` substitution with global, case-insensitive, dot-all, and numeric
  occurrence flags;
- numbered, named, sed-style, and complete-match replacement references, and case
  conversion with `\U \L \u \l \E`;
- `c` change, groups, pattern binders, `m` map, `t` conditional block, `N` pair
  join, and `r` reduction;
- bracket-tree expansion and collapse with `+` and `-`;
- bounded Levenshtein selection with `~k/literal/`;
- static lexicon expansion with `:sem:/concept/`;
- the awk action, POSIX awk without I/O, documented in [awk.md](awk.md);
- mapped file input, buffered/spilled standard input, and atomic in-place
  replacement that follows symbolic links, keeps mode, owner, extended
  attributes, and ACLs, and refuses to overwrite a file that changed meanwhile;
- directory walks (`-r`) with ignore rules and globs, `FILE:LINE:` prefixes
  (`-H`), and unified diffs (`--diff`);
- an MCP server for AI agents (`--mcp`), documented in [mcp.md](mcp.md);
- program files (`-f`), awk variables (`-v`), and grep-like status
  (`--exit-status`);
- kqueue watch mode on macOS;
- vectorized literal search on AArch64 and x86-64.

The regular suite includes unit tests, CLI and edge-case tests, awk language
tests, 251 compatibility cases, grep/ripgrep parity data, the documentation
commands, and randomized property tests. `fuzz/` holds coverage-guided targets.

## Deliberate boundaries

`se` has its own command language. It does not dispatch on `argv[0]` or accept
grep/sed/awk option sets.

The regular-expression backend does not support look-around or pattern
backreferences. Replacement references work because they are expanded after a
match.

The awk action leaves out `getline`, redirection, pipes, `system()`, and GNU
extensions. Use full awk when a job needs them.

Concept matching is a small static lexicon, not a model or embedding index.
Tree navigation counts brackets; it does not parse strings, comments, JSON, or
a programming language.

Work on one file is sequential. Several files are processed in parallel with
`-r`, `-i`, and `--diff`, and output stays in file order. Programs that carry
state from file to file, which includes every awk action, run on one thread.

In-place editing replaces the file, so other hard links keep the old contents.

## Platform support

Normal search, selection, and rewriting compile on Linux and macOS. The
same code runs on every architecture; vector instructions are used where the
CPU has them.

`-w` is macOS-only. Linux builds return a clear error for that option until an
inotify backend exists.

Regular files are mapped and hinted with `madvise`. Pipes, FIFOs, and devices are
read into memory. If another process truncates a mapped file during a run, `se`
stops with an error and status 2. Files under 1 MiB are copied, not mapped.

## Known differences

Two of the 251 compatibility cases differ on purpose: pattern backreferences are
rejected, and `$$` in a replacement is one dollar sign. See
[compatibility notes](compatibility.md).

## Performance limits

Mapped input and view selection avoid copying source text, but not every
pipeline is allocation-free. Edits inside blocks are kept in a list until the
input has been processed, awk owns its state, and reduce owns its result. A lone
`s` writes as it goes and stores nothing.

A single file is processed on one thread. See [performance notes](performance.md) for
measured numbers and caveats.

## Stability

From 1.0, a program or option that works keeps its meaning until 2.0. The text of
diagnostics, the wording of MCP tool descriptions, and the Rust library API are
not covered; the library exists for the binary and its tests.

`-w` stays macOS-only in 1.x unless a Linux backend is contributed.

## Possible next steps

- select syntax nodes such as functions and calls with real parsers;
- split one large file between threads;
- a native Linux watch backend and prebuilt binaries.

The crates.io package is named `se-rs`; it installs a binary named `se`.
Publication to crates.io, GitHub Releases, and `lolt3under/homebrew-tap` is
performed by the guarded release workflow documented in [releasing.md](releasing.md).
