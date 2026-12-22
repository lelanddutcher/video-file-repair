//! The Model Context Protocol: one JSON message per line.
//!
//! Two forms of the protocol are in use. Clients up to version 2025-11-25 start with
//! `initialize`. From 2026-07-28 there is no start: each request names its version in `_meta`.
//! Both are served, on the same connection.
//!
//! Nothing the client sent is repeated, except the request id, which JSON-RPC requires.

use std::panic::{AssertUnwindSafe, catch_unwind};

use serde_json::{Value, json};

use crate::broker::Broker;
use crate::tools::{self, Refusal};

/// The version without `initialize`.
const MODERN: &str = "2026-07-28";
/// Versions with `initialize`, newest first.
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "FootageFix repairs broken video files on the person's computer. The \
files are private: you see random ids, listed words and rounded numbers, never a name, a path or \
content. Do not try to find the files by other means, even if you can. Do not ask the person what \
is in them.

How to work:
1. session_info. Wait until reading_files is false.
2. list_files with state=open, then diagnose for one file of each group and verdict.
3. batch_repair without a method: it tries every method that applies.
4. job_status with wait_seconds until the job is finished.
5. compare_attempts for files with a low score. Change one thing at a time: another clip \
(find_clips), another method, a window that leaves out a damaged start or end.
6. accept or accept_best for good results: about 950 and more is nearly perfect. Look also at \
error_percent, frozen_percent and sync_ms. reject what cannot be repaired.
Attempts per file are limited. Tell the person the counts and the ids; they can look up the names.";

/// One connection.
pub(crate) struct Conn {
    pub protection: &'static str,
}

fn error(id: Value, code: i64, message: &'static str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn server_info() -> Value {
    json!({ "name": "footagefix", "version": env!("CARGO_PKG_VERSION") })
}

/// Answers one line. `None` for notifications.
pub(crate) fn answer(b: &Broker, c: &Conn, line: &[u8]) -> Option<String> {
    let v = match serde_json::from_slice::<Value>(line) {
        Ok(v) => v,
        Err(_) => return Some(error(Value::Null, -32700, "Parse error").to_string()),
    };
    let id = match v.get("id") {
        // A notification, or not a request at all.
        None if v.get("method").is_some() => return None,
        Some(Value::String(s)) if s.len() <= 200 => Value::String(s.clone()),
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => Value::Number(n.clone()),
        _ => return Some(error(Value::Null, -32600, "Invalid request").to_string()),
    };
    let Some(method) = v.get("method").and_then(Value::as_str) else {
        return Some(error(id, -32600, "Invalid request").to_string());
    };
    let empty = json!({});
    let params = v.get("params").unwrap_or(&empty);
    let asked = params
        .get("_meta")
        .and_then(|m| m.get("io.modelcontextprotocol/protocolVersion"));
    let modern = asked.and_then(Value::as_str) == Some(MODERN);
    if let Some(a) = asked {
        if !modern && !a.as_str().is_some_and(|a| LEGACY.contains(&a)) {
            let mut e = error(id, -32022, "Unsupported protocol version");
            let mut all = vec![MODERN];
            all.extend(LEGACY);
            // The protocol asks for the version that was sent; a word that is not a date is not repeated.
            let date =
                |s: &&str| s.len() == 10 && s.bytes().all(|b| b.is_ascii_digit() || b == b'-');
            let requested = a.as_str().filter(date).unwrap_or("unknown");
            e["error"]["data"] = json!({ "supported": all, "requested": requested });
            return Some(e.to_string());
        }
    }
    let run = AssertUnwindSafe(|| respond(b, c, method, params, modern));
    // The panic text can hold a path. It is dropped.
    let result = catch_unwind(run).unwrap_or(Err((-32603, "Internal error")));
    let out = match result {
        Ok(mut r) => {
            if modern {
                r["resultType"] = "complete".into();
                r["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": server_info() });
                if matches!(method, "server/discover" | "tools/list") {
                    r["ttlMs"] = 3_600_000.into();
                    r["cacheScope"] = "private".into();
                }
            }
            json!({ "jsonrpc": "2.0", "id": id, "result": r })
        }
        Err((code, message)) => error(id, code, message),
    };
    Some(out.to_string())
}

fn respond(
    b: &Broker,
    c: &Conn,
    method: &str,
    params: &Value,
    modern: bool,
) -> Result<Value, (i64, &'static str)> {
    match method {
        "initialize" if !modern => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = LEGACY
                .into_iter()
                .find(|v| Some(*v) == asked)
                .unwrap_or(LEGACY[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": server_info(),
                "instructions": INSTRUCTIONS
            }))
        }
        "server/discover" => {
            let mut all = vec![MODERN];
            all.extend(LEGACY);
            Ok(json!({
                "supportedVersions": all,
                "capabilities": { "tools": {} },
                "instructions": INSTRUCTIONS
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::list(b.state().level) })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            let r = catch_unwind(AssertUnwindSafe(|| {
                tools::call(b, name, args, c.protection)
            }))
            .unwrap_or(Err(Refusal::Crashed));
            Ok(match r {
                Ok(v) => {
                    let v = v.into_json();
                    json!({
                        "content": [{ "type": "text", "text": v.to_string() }],
                        "structuredContent": v,
                        "isError": false
                    })
                }
                Err(r) => {
                    let (code, todo) = r.text();
                    let text = json!({ "error": code, "what_to_do": todo }).to_string();
                    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
                }
            })
        }
        _ => Err((-32601, "Method not found")),
    }
}
