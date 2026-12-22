//! The MCP server, driven over its standard input and output.

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Send messages to a fresh server and return its answers by id.
fn exchange(root: &Path, args: &[&str], messages: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_se"))
        .arg("--mcp")
        .args(args)
        .current_dir(root)
        .env("SE_SECRET", "hunter2")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in messages {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let mut answers: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    answers.sort_by_key(|answer| answer["id"].as_u64());
    answers
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// Call one tool. Returns its text and whether it failed.
fn call(root: &Path, tool: &str, arguments: Value) -> (String, bool) {
    let params = json!({ "name": tool, "arguments": arguments });
    let answer = exchange(root, &[], &[request(1, "tools/call", params)]).remove(0);
    let result = &answer["result"];
    (
        result["content"][0]["text"]
            .as_str()
            .expect("text")
            .to_owned(),
        result["isError"].as_bool().unwrap(),
    )
}

#[track_caller]
fn ok(root: &Path, tool: &str, arguments: Value) -> String {
    let (text, failed) = call(root, tool, arguments);
    assert!(!failed, "{text}");
    text
}

#[track_caller]
fn fails(root: &Path, tool: &str, arguments: Value) -> String {
    let (text, failed) = call(root, tool, arguments);
    assert!(failed, "{text}");
    text
}

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, text: &str| {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    file(".git/config", "hello = x\n");
    file(".gitignore", "target/\n");
    file("target/out.txt", "hello\n");
    file("a.txt", "one\nhello world\nthree\nfour\nhello $1 & co\n");
    file("src/b.rs", "fn a() {\n    hello();\n}\n");
    file("bin.dat", "hello\0");
    dir
}

#[test]
fn handshake_based_clients() {
    let dir = project();
    let hello = |version: &str| json!({ "protocolVersion": version, "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } });
    let answers = exchange(
        dir.path(),
        &[],
        &[
            request(1, "initialize", hello("2025-06-18")),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            request(2, "ping", json!({})),
            request(3, "tools/list", json!({})),
            request(4, "initialize", hello("1999-01-01")),
            request(5, "resources/list", json!({})),
        ],
    );
    assert_eq!(answers.len(), 5, "notifications get no answer");
    assert_eq!(answers[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(answers[0]["result"]["serverInfo"]["name"], "se");
    assert_eq!(answers[1]["result"], json!({}));
    assert_eq!(answers[2]["result"]["tools"].as_array().unwrap().len(), 5);
    assert_eq!(answers[3]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(answers[4]["error"]["code"], -32601);
}

#[test]
fn stateless_clients() {
    let dir = project();
    let with_meta = |version: &str, mut params: Value| {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        params
    };
    let search = json!({ "name": "search", "arguments": { "pattern": "world" } });
    let answers = exchange(
        dir.path(),
        &[],
        &[
            request(1, "server/discover", with_meta("2026-07-28", json!({}))),
            request(2, "tools/list", with_meta("2026-07-28", json!({}))),
            request(3, "tools/call", with_meta("2026-07-28", search)),
            request(4, "server/discover", with_meta("2999-01-01", json!({}))),
            request(5, "server/discover", json!({})),
            request(
                6,
                "tools/list",
                json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28" } }),
            ),
        ],
    );
    assert_eq!(
        answers[0]["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    for answer in &answers[..3] {
        assert_eq!(answer["result"]["resultType"], "complete");
        assert_eq!(
            answer["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "se"
        );
    }
    for answer in &answers[..2] {
        assert!(answer["result"]["ttlMs"].is_u64() && answer["result"]["cacheScope"].is_string());
    }
    assert_eq!(answers[3]["error"]["code"], -32022);
    assert_eq!(
        answers[3]["error"]["data"]["supported"],
        json!(["2026-07-28"])
    );
    assert_eq!(answers[4]["error"]["code"], -32602);
    assert_eq!(answers[5]["error"]["code"], -32602);
}

#[test]
fn malformed_messages_do_not_stop_the_server() {
    let dir = project();
    let mut child = Command::new(env!("CARGO_BIN_EXE_se"))
        .arg("--mcp")
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = b"{oops\n\n[]\n\xff\n{\"id\":1}\n{\"id\":2,\"method\":\"tools/call\"}\n{\"id\":3,\"method\":\"ping\"}\n";
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    let codes: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .map(|a| a["error"]["code"].clone())
        .collect();
    assert_eq!(codes.len(), 6, "{codes:?}");
    assert_eq!(codes.iter().filter(|c| c.is_null()).count(), 1);
}

#[test]
fn search_groups_lines_by_file_and_skips_noise() {
    let dir = project();
    let found = ok(dir.path(), "search", json!({ "pattern": "hello" }));
    assert_eq!(
        found,
        "a.txt\n2:hello world\n5:hello $1 & co\n\nsrc/b.rs\n2:    hello();\n\n3 matches in 2 files.\n"
    );
    let found = ok(
        dir.path(),
        "search",
        json!({ "pattern": "THREE", "ignore_case": true, "context": 1, "glob": "*.txt" }),
    );
    assert_eq!(
        found,
        "a.txt\n2-hello world\n3:three\n4-four\n\n1 matches in 1 files.\n"
    );
    let found = ok(
        dir.path(),
        "search",
        json!({ "pattern": "o\nh", "literal": true }),
    );
    assert!(found.starts_with("No matches"), "{found}");
    let found = ok(dir.path(), "search", json!({ "pattern": "one\\nhello" }));
    assert!(found.contains("1:one\n2:hello world\n"), "{found}");
    let found = ok(
        dir.path(),
        "search",
        json!({ "pattern": "$1 &", "literal": true, "files_only": true }),
    );
    assert_eq!(found, "a.txt: 1\n1 matches in 1 files.\n");
    let found = ok(
        dir.path(),
        "search",
        json!({ "pattern": "hello", "max_results": 1 }),
    );
    assert!(found.contains("3 matches in 2 files; showing 1"), "{found}");
}

#[test]
fn context_does_not_repeat_or_skip_lines() {
    let dir = tempfile::tempdir().unwrap();
    let text: String = (1..=30).map(|n| format!("line {n}\n")).collect();
    fs::write(dir.path().join("f"), text).unwrap();
    let found = ok(
        dir.path(),
        "search",
        json!({ "pattern": "line (3|6|20)$", "context": 2 }),
    );
    let numbers: Vec<&str> = found
        .lines()
        .skip(1)
        .filter_map(|l| l.split([':', '-']).next())
        .collect();
    assert_eq!(numbers[..14].join(" "), "1 2 3 4 5 6 7 8  18 19 20 21 22");
    assert_eq!(found.lines().filter(|l| *l == "--").count(), 1);
}

#[test]
fn replace_writes_and_reports_a_diff() {
    let dir = project();
    let arguments = json!({ "pattern": "$1 & co", "replacement": "$2 \\ & more", "literal": true });
    let mut dry = arguments.clone();
    dry["dry_run"] = json!(true);
    let before = fs::read(dir.path().join("a.txt")).unwrap();
    let preview = ok(dir.path(), "replace", dry);
    assert!(
        preview.starts_with("Would make 1 edits in 1 files."),
        "{preview}"
    );
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), before);

    let result = ok(dir.path(), "replace", arguments);
    assert!(
        result.contains("-hello $1 & co\n+hello $2 \\ & more\n"),
        "{result}"
    );
    let after = fs::read_to_string(dir.path().join("a.txt")).unwrap();
    assert!(after.ends_with("hello $2 \\ & more\n"));

    ok(
        dir.path(),
        "replace",
        json!({ "pattern": "(\\w+) world", "replacement": "\\U$1", "paths": "a.txt" }),
    );
    assert!(
        fs::read_to_string(dir.path().join("a.txt"))
            .unwrap()
            .contains("\nHELLO\n")
    );
}

#[test]
fn a_wrong_expected_count_changes_nothing() {
    let dir = project();
    let arguments = json!({ "pattern": "hello", "replacement": "bye", "expected": 2 });
    let error = fails(dir.path(), "replace", arguments);
    assert!(
        error.contains("expected 2 edits but the program makes 3"),
        "{error}"
    );
    assert!(
        fs::read_to_string(dir.path().join("a.txt"))
            .unwrap()
            .contains("hello")
    );
}

#[test]
fn query_and_edit_run_programs() {
    let dir = project();
    let root = dir.path();
    let sum = json!({ "program": "x/.*\\n?/ @{ n += NF END { print n, FNR } }" });
    assert_eq!(ok(root, "query", sum), "14 3\n");
    let text = json!({ "program": "s/a/b/g", "text": "banana" });
    assert_eq!(ok(root, "query", text), "bbnbnb");
    assert_eq!(
        ok(root, "query", json!({ "program": "x/hello/ + p" })),
        "src/b.rs:1:{\n    hello();\n}\n"
            .to_owned()
            .replace("src/b.rs", "a.txt:2:hello\na.txt:5:hello\nsrc/b.rs")
    );
    let diff = ok(root, "query", json!({ "program": "s/three/3/" }));
    assert!(diff.contains("-three\n+3\n"), "{diff}");
    assert!(
        fs::read_to_string(root.join("a.txt"))
            .unwrap()
            .contains("three")
    );

    ok(
        root,
        "edit",
        json!({ "program": "x/hello/ + s/hello/bye/", "glob": ["*.rs"] }),
    );
    assert_eq!(
        fs::read_to_string(root.join("src/b.rs")).unwrap(),
        "fn a() {\n    bye();\n}\n"
    );
    let error = fails(root, "edit", json!({ "program": "/x/" }));
    assert!(error.contains("makes no edits"), "{error}");
    let error = fails(root, "query", json!({ "program": "x/(/ p" }));
    assert!(error.contains("regex"), "{error}");
}

#[cfg(unix)]
#[test]
fn tools_stay_inside_their_roots() {
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret"), "hello\n").unwrap();
    let dir = project();
    let root = dir.path();
    std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret"), root.join("s.txt")).unwrap();
    let secret = outside.path().join("secret");
    for path in [
        "../",
        "/etc/passwd",
        "link/secret",
        "s.txt",
        secret.to_str().unwrap(),
    ] {
        let error = fails(
            root,
            "search",
            json!({ "pattern": "hello", "paths": [path] }),
        );
        assert!(
            error.contains("outside") || error.contains("cannot use"),
            "{error}"
        );
        fails(
            root,
            "replace",
            json!({ "pattern": "hello", "replacement": "", "paths": [path] }),
        );
    }
    let found = ok(
        root,
        "search",
        json!({ "pattern": "hello", "files_only": true }),
    );
    assert!(
        !found.contains("s.txt") && !found.contains("link"),
        "{found}"
    );
    assert_eq!(fs::read(&secret).unwrap(), b"hello\n");
}

#[test]
fn git_metadata_cannot_be_edited() {
    let dir = project();
    // The second spelling names the same file on case-insensitive disks.
    for path in [".git/config", ".GIT/config"] {
        let arguments = json!({ "pattern": "hello", "replacement": "x", "paths": [path] });
        fails(dir.path(), "replace", arguments);
    }
    assert_eq!(
        fs::read(dir.path().join(".git/config")).unwrap(),
        b"hello = x\n"
    );
}

#[test]
fn environment_is_hidden_from_programs() {
    let dir = project();
    let arguments =
        json!({ "program": "@{ BEGIN { print length(ENVIRON), ENVIRON[\"SE_SECRET\"] \".\" } }" });
    assert_eq!(ok(dir.path(), "query", arguments), "0 .\n");
}

#[test]
fn read_only_server_has_no_writing_tools() {
    let dir = project();
    let replace = json!({ "name": "replace", "arguments": { "pattern": "a", "replacement": "b" } });
    let answers = exchange(
        dir.path(),
        &["--read-only"],
        &[
            request(1, "tools/list", json!({})),
            request(2, "tools/call", replace),
        ],
    );
    let tools = answers[0]["result"]["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    assert_eq!(answers[1]["error"]["code"], -32602);
}

#[test]
fn bad_arguments_are_explained() {
    let dir = project();
    let root = dir.path();
    assert!(fails(root, "search", json!({})).contains("`pattern` is required"));
    assert!(
        fails(root, "search", json!({ "pattern": "a", "regex": 1 }))
            .contains("unknown argument 'regex'")
    );
    assert!(
        fails(root, "search", json!({ "pattern": "a", "context": "lots" }))
            .contains("whole number")
    );
    assert!(fails(root, "search", json!({ "pattern": "a", "paths": ["nope"] })).contains("nope"));
}

#[test]
fn long_output_is_cut_and_endless_programs_end() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("long"), "a".repeat(100_000) + "\n").unwrap();
    fs::write(dir.path().join("many"), "a\n".repeat(100_000)).unwrap();
    let found = ok(
        dir.path(),
        "search",
        json!({ "pattern": "a", "max_results": 1000000 }),
    );
    assert!(found.len() < 80_000, "{}", found.len());
    let printed = ok(dir.path(), "query", json!({ "program": "p" }));
    assert!(printed.len() < 80_000 && printed.contains("truncated"));
}

#[test]
fn guide_programs_all_parse() {
    let guide = include_str!("../src/mcp/guide.md");
    let examples = guide.split("## Examples").nth(1).unwrap();
    let mut checked = 0;
    for line in examples.lines().filter(|l| l.starts_with("- ")) {
        let Some(program) = line.split('`').nth(1) else {
            continue;
        };
        if let Err(error) = se_rs::run(program, b"1 2 3\n") {
            // Mistakes are shown as fragments, e.g. "`p` after an edit".
            assert!(program.len() < 3, "{program}: {error}");
        }
        checked += 1;
    }
    assert!(checked > 15, "{checked}");
}

#[cfg(unix)]
#[test]
fn only_files_asked_for_by_name_block_an_edit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = project();
    let root = dir.path();
    let locked = root.join("locked");
    fs::write(&locked, "hello\n").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&locked).is_ok() {
        return; // running as root
    }
    let arguments =
        |paths: Value| json!({ "pattern": "hello", "replacement": "bye", "paths": paths });
    let error = fails(root, "replace", arguments(json!(["a.txt", "locked"])));
    assert!(error.contains("nothing was changed"), "{error}");
    assert!(
        fs::read_to_string(root.join("a.txt"))
            .unwrap()
            .contains("hello")
    );
    let done = ok(root, "replace", arguments(json!([])));
    assert!(
        done.contains("Made 3 edits") && done.contains("note: "),
        "{done}"
    );
}

#[test]
fn a_cancelled_call_is_not_answered() {
    let dir = project();
    let endless =
        json!({ "name": "query", "arguments": { "program": "@{ BEGIN { while (1) n++ } }" } });
    let started = std::time::Instant::now();
    let answers = exchange(
        dir.path(),
        &[],
        &[
            request(1, "tools/call", endless),
            json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1 } }),
            request(2, "ping", json!({})),
        ],
    );
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["id"], 2);
    // The step limit alone would take longer.
    assert!(started.elapsed().as_secs() < 2);
}
