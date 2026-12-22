//! A Model Context Protocol server over standard input and output.
//!
//! Messages are JSON-RPC, one per line. Two generations of the protocol are
//! served side by side: revision 2026-07-28, in which every request carries its
//! own protocol version, and the earlier ones that open with `initialize`.
//!
//! The specification is at <https://modelcontextprotocol.io/specification>.

mod tools;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tools::Tools;

/// Revision whose requests are self-contained.
const MODERN: &str = "2026-07-28";
/// Revisions that start with `initialize`, newest first.
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "\
Fast structural search and editing of files on this machine. \
Use `search` to find text and `replace` for plain find-and-replace across files. \
For anything a line-based tool cannot express (edit only inside matching blocks, \
fuzzy matches, sums and counts per column), write a short se program for `query` \
or `edit`; call `help` once first to learn the language. \
`edit` and `replace` return a diff, and change nothing when dry_run is true.";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const UNSUPPORTED_VERSION: i64 = -32022;

struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// Serve until standard input closes. Tools may touch files under `roots`
/// only, or under the current directory if there are none.
pub fn serve(roots: &[PathBuf], read_only: bool) -> Result<()> {
    let tools = Tools::new(roots, read_only)?;
    let running: Mutex<HashMap<String, Arc<AtomicBool>>> = Mutex::default();
    let output = Mutex::new(std::io::stdout());
    let send = |message: Value| {
        let mut line = message.to_string();
        line.push('\n');
        let mut output = output.lock().expect("no thread panics holding this");
        // A client that is gone cannot be told anything.
        let _ = output
            .write_all(line.as_bytes())
            .and_then(|()| output.flush());
    };
    let (running, tools, send) = (&running, &tools, &send);

    std::thread::scope(|scope| {
        for line in std::io::stdin().lock().split(b'\n') {
            let line = line.context("cannot read standard input")?;
            if line.trim_ascii().is_empty() {
                continue;
            }
            let message: Value = match serde_json::from_slice(&line) {
                Ok(message) => message,
                Err(error) => {
                    let error = RpcError::new(PARSE_ERROR, format!("invalid JSON: {error}"));
                    send(response(Value::Null, Err(error), false));
                    continue;
                }
            };
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            let Some(method) = message.get("method").and_then(Value::as_str) else {
                // A stray response needs no answer; anything else is malformed.
                if message.get("result").is_none() && message.get("error").is_none() {
                    let id = message.get("id").cloned().unwrap_or(Value::Null);
                    let error = RpcError::new(INVALID_REQUEST, "expected one request object");
                    send(response(id, Err(error), false));
                }
                continue;
            };
            let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
                if method == "notifications/cancelled" {
                    let id = params.get("requestId").unwrap_or(&Value::Null).to_string();
                    if let Some(cancelled) = running.lock().expect("not poisoned").get(&id) {
                        cancelled.store(true, Ordering::Relaxed);
                    }
                }
                continue;
            };

            let modern = match is_modern(method, &params) {
                Ok(modern) => modern,
                Err(error) => {
                    send(response(id, Err(error), true));
                    continue;
                }
            };
            if method != "tools/call" {
                send(response(id, answer(method, &params, modern, tools), modern));
                continue;
            }
            // Calls run beside this loop so that they can be cancelled.
            let cancelled = Arc::new(AtomicBool::new(false));
            let key = id.to_string();
            running
                .lock()
                .expect("not poisoned")
                .insert(key.clone(), Arc::clone(&cancelled));
            scope.spawn(move || {
                // A bug in one call must not leave the client waiting for ever.
                let run = || call(&params, tools, &cancelled);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
                    .unwrap_or_else(|_| Err(RpcError::new(INTERNAL_ERROR, "se panicked")));
                running.lock().expect("not poisoned").remove(&key);
                if !cancelled.load(Ordering::Relaxed) {
                    send(response(id, result, modern));
                }
            });
        }
        Ok(())
    })
}

/// Which generation a request belongs to, or why it is malformed.
fn is_modern(method: &str, params: &Value) -> Result<bool, RpcError> {
    let field = |name: &str| {
        params
            .get("_meta")?
            .get(format!("io.modelcontextprotocol/{name}"))
    };
    let Some(version) = field("protocolVersion") else {
        if method == "server/discover" {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "_meta must contain io.modelcontextprotocol/protocolVersion",
            ));
        }
        return Ok(false);
    };
    if version != MODERN {
        return Err(RpcError {
            code: UNSUPPORTED_VERSION,
            message: "Unsupported protocol version".into(),
            data: Some(json!({ "supported": [MODERN], "requested": version })),
        });
    }
    if !field("clientCapabilities").is_some_and(Value::is_object) {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "_meta must contain io.modelcontextprotocol/clientCapabilities",
        ));
    }
    Ok(true)
}

fn answer(method: &str, params: &Value, modern: bool, tools: &Tools) -> Result<Value, RpcError> {
    match method {
        "initialize" if !modern => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = LEGACY
                .into_iter()
                .find(|&v| Some(v) == requested)
                .unwrap_or(LEGACY[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": server_info(),
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" if !modern => Ok(json!({})),
        "server/discover" => Ok(json!({
            "supportedVersions": [MODERN],
            "capabilities": { "tools": {} },
            "instructions": INSTRUCTIONS,
            "ttlMs": 3_600_000,
            "cacheScope": "private",
        })),
        "tools/list" => {
            let mut result = json!({ "tools": tools.list() });
            if modern {
                result["ttlMs"] = json!(3_600_000);
                result["cacheScope"] = json!("private");
            }
            Ok(result)
        }
        _ => Err(RpcError::new(
            METHOD_NOT_FOUND,
            format!("unknown method '{method}'"),
        )),
    }
}

fn call(params: &Value, tools: &Tools, cancelled: &Arc<AtomicBool>) -> Result<Value, RpcError> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcError::new(INVALID_PARAMS, "missing tool name"));
    };
    let no_arguments = json!({});
    let arguments = params.get("arguments").unwrap_or(&no_arguments);
    let Some(result) = tools.call(name, arguments, cancelled) else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            format!("unknown tool '{name}'"),
        ));
    };
    // A failed tool is a result, not a protocol error, so that the model sees
    // the message and can correct itself.
    let (text, is_error) = match result {
        Ok(text) => (text, false),
        Err(error) => (format!("{error:#}"), true),
    };
    Ok(json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    }))
}

fn server_info() -> Value {
    json!({ "name": "se", "title": "se", "version": env!("CARGO_PKG_VERSION") })
}

fn response(id: Value, result: Result<Value, RpcError>, modern: bool) -> Value {
    match result {
        Ok(mut result) => {
            if modern {
                result["resultType"] = json!("complete");
                result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": server_info() });
            }
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        Err(error) => {
            let mut body = json!({ "code": error.code, "message": error.message });
            if let Some(data) = error.data {
                body["data"] = data;
            }
            json!({ "jsonrpc": "2.0", "id": id, "error": body })
        }
    }
}
