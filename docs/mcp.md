# Using se from AI agents

`se --mcp` runs a local [Model Context Protocol](https://modelcontextprotocol.io)
server on standard input and output. Any MCP client can use it to search and
edit files. It opens no network connection, needs no account, and stores nothing.

## Connect a client

The server may use the directory it is started in, or the directories you name:

```text
se --mcp [--read-only] [DIR...]
```

Claude Code, from the project directory:

```sh
claude mcp add se -- se --mcp
```

Most other clients take a JSON entry like this one. Give the full path of `se` if
the client does not inherit your shell's `PATH`, and name the directory, because
desktop applications start servers somewhere else:

```json
{
  "mcpServers": {
    "se": {
      "command": "/usr/local/bin/se",
      "args": ["--mcp", "/path/to/project"]
    }
  }
}
```

VS Code uses the key `servers` in `.vscode/mcp.json`. Codex uses
`~/.codex/config.toml`:

```toml
[mcp_servers.se]
command = "se"
args = ["--mcp", "/path/to/project"]
```

With `--read-only` the tools that change files do not exist for the client.

An agent that can run shell commands but does not speak MCP can use `se -r` and
`se -r --diff` directly.

## Tools

| Tool | Changes files | Purpose |
|---|---|---|
| `search` | no | Find lines by regex or plain text, with context, counts, and a result limit |
| `query` | no | Run any `se` program over files or given text; an editing program returns its diff |
| `help` | no | One-page language guide, or the full language, awk, and cookbook pages |
| `replace` | yes | Replace a regex or plain text across files |
| `edit` | yes | Apply an `se` program's edits to files |

All tools but `help` take `paths` (files or directories) and `glob` (such as
`["*.rs", "!*_test.rs"]`). Directories are walked as with `se -r`: `.gitignore`
is honored, and hidden and binary files are skipped.

`search` returns matches grouped by file:

```text
src/main.rs
18:fn main() -> ExitCode {

1 matches in 1 files.
```

`replace` and `edit` return a unified diff. Two arguments make them safer:

- `dry_run: true` returns the diff and changes nothing;
- `expected: 3` changes nothing unless the program makes exactly three edits.

This call renames a function, but only inside test functions:

```json
{
  "name": "edit",
  "arguments": {
    "program": "x/^fn test_.*?^\\}/s { s/old_name/new_name/g }",
    "glob": ["*.rs"],
    "dry_run": true
  }
}
```

## Limits and safety

- Paths are resolved, including symbolic links, and must be inside the allowed
  directories.
- Files under `.git` can be read when named but never changed.
- Every edit is computed before the first file is written. If a file named in
  `paths` cannot be read, nothing is changed. Writing several files is not one
  transaction: if a write fails midway, the error lists the files already changed.
- A file that something else changes during a call is not overwritten.
- awk programs cannot run commands, open files, or see environment variables, and
  stop after 100 million steps.
- Output is cut at about 60 KB, long lines in `search` at 400 bytes, and files
  over 256 MiB are not read.

The server does not ask before it writes; that is the client's part. `replace`
and `edit` are marked as destructive so that clients can prompt. A model that may
edit a project can also edit its build scripts and tool settings, so review
diffs, or use `--read-only`, if the model reads text you do not trust.

## Protocol

Messages are JSON-RPC 2.0, one per line. The server accepts protocol revision
2026-07-28, where each request names its own version, and the revisions from
2024-11-05 to 2025-11-25 that begin with `initialize`. It offers tools only: no
resources, prompts, or sampling.

Calls run concurrently, edits one at a time. `notifications/cancelled` stops a
call. A tool that fails returns a result with `isError: true` and a message that
says what to change; malformed requests get JSON-RPC errors.
