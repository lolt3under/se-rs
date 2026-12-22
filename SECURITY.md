# Security policy

## Supported versions

| Version | Fixes |
|---|---|
| 1.x, latest release | yes |
| 0.x | no |

## Reporting a vulnerability

Do not open a public issue for a vulnerability that could expose files, corrupt
data during an in-place edit, or execute unintended input as a program. Use
GitHub's private vulnerability reporting feature in the `se-rs` repository.
Include:

- the operating system and `se --version` output;
- the smallest input and program that reproduce the problem;
- the expected and actual result;
- whether `-i`, `-w`, or `--mcp` was involved;
- any crash log or sanitizer output you already have.

You should receive an acknowledgement within seven days. A fix, test, and
release timeline will follow once the report is reproduced. Please allow time
for a release before publishing details.

The MCP server (`se --mcp`) treats its client as untrusted within limits: a way
to read or write outside the allowed directories, to change files under `.git`
or on a `--read-only` server, or to run a command is a vulnerability. See
[docs/mcp.md](docs/mcp.md).

Text supplied to `se` is data, but the `PROGRAM` argument is code in se's own
language. Do not pass an untrusted string as the program. In-place editing also
deserves the same care as `sed -i`: test the transformation without `-i` first,
then use `-i=.bak` when the original matters.
