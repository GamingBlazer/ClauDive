//! MCP (Model Context Protocol) server over stdio: newline-delimited JSON-RPC 2.0.
//!
//! Dual-era. The 2026-07-28 revision is stateless: no `initialize`, every request carries
//! `_meta["io.modelcontextprotocol/protocolVersion"]`, and `server/discover` advertises the
//! supported versions, capabilities, identity and instructions. A request that carries that
//! version is served on its own, with no dependency on any handshake. The legacy handshake
//! (`initialize` / `notifications/initialized`, protocol versions 2025-03-26, 2025-06-18 and
//! 2025-11-25) keeps working unchanged for older clients; a request without the version key is
//! only accepted after `initialize`.
//!
//! Deliberately not implemented in this revision:
//!  * Tasks (extension `io.modelcontextprotocol/tasks`): every tool call here is short or can be
//!    cancelled; a task handle would only add a polling round-trip.
//!  * Multi round-trip requests (MRTR, `input_required`): the server never needs mid-call input
//!    from the user; the screen is the only interface and the safety prompts live in Claude Code.
//!  * Streamable HTTP and `subscriptions/listen`: this is a local stdio server and the tool list
//!    is static, so there are no list-changed notifications to subscribe to.
//!
//! Threads: stdin is read on its own thread so a `notifications/cancelled` is seen while a tool
//! runs; tools still execute one at a time on the main thread (one mouse, one keyboard).

use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use crate::broker::{self, Client, Role};
use crate::sync::Mutex;

use serde_json::{json, Value};

use crate::tools::{Content, Registry};

/// The revision this server is written for.
pub const PROTOCOL: &str = "2026-07-28";
/// Everything it serves: the modern revision first, then the legacy ones with an initialize handshake.
pub const SUPPORTED: [&str; 4] = ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"];
pub const INSTRUCTIONS: &str = include_str!("instructions.txt");

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
/// error codes: -32602 invalid params; -32022 UnsupportedProtocolVersion (reserved by the 2026-07-28 spec)
const INVALID_PARAMS: i64 = -32602;
const UNSUPPORTED_VERSION: i64 = -32022;
/// The tool list never changes while the process runs; one hour is a conservative hint.
const LIST_TTL_MS: u64 = 3_600_000;

/// One request on its way to the main thread, with the client that made it.
pub struct Job {
    client: Arc<Client>,
    msg: Value,
}

/// Requests (`key`: client and id) received and not yet answered.
static PENDING: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// Requests their own client cancelled while pending: they get no answer.
static CANCELLED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// Requests interrupted by the user (stop or pause) or by another part of the engine: they end early but are answered.
static INTERRUPTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// The request being executed, and who made it.
static CURRENT: Mutex<Option<(String, Arc<Client>)>> = Mutex::new(None);
/// progressToken of the request being executed.
static PROGRESS: Mutex<Option<Value>> = Mutex::new(None);

static REGISTRY: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();

type Keys = Mutex<Option<HashSet<String>>>;

fn has(set: &Keys, key: &str) -> bool {
    set.lock().unwrap().as_ref().is_some_and(|s| s.contains(key))
}

fn add(set: &Keys, key: String) {
    set.lock().unwrap().get_or_insert_with(HashSet::new).insert(key);
}

fn remove(set: &Keys, key: &str) {
    if let Some(s) = set.lock().unwrap().as_mut() {
        s.remove(key);
    }
}

fn key(client: &Client, id: &Value) -> String {
    format!("{}:{id}", client.id)
}

/// Interrupts everything running or waiting, of every client; how many requests that was.
pub fn stop_all() -> usize {
    let all: Vec<String> = PENDING.lock().unwrap().as_ref().map(|s| s.iter().cloned().collect()).unwrap_or_default();
    let n = all.len();
    all.into_iter().for_each(|k| add(&INTERRUPTED, k));
    n
}

/// A client has gone: its running and waiting requests are cancelled.
pub fn drop_client(id: u64) {
    let prefix = format!("{id}:");
    let mine: Vec<String> = PENDING.lock().unwrap().as_ref().map(|s| s.iter().filter(|k| k.starts_with(&prefix)).cloned().collect()).unwrap_or_default();
    mine.into_iter().for_each(|k| add(&CANCELLED, k));
}

fn server_info() -> Value {
    json!({"name": "claudive", "version": env!("CARGO_PKG_VERSION")})
}

/// True when the request that is executing was cancelled or interrupted; long operations poll this.
pub fn cancelled() -> bool {
    let cur = CURRENT.lock().unwrap();
    cur.as_ref().is_some_and(|(key, _)| has(&CANCELLED, key) || has(&INTERRUPTED, key))
}

fn to_current(msg: &Value) {
    let client = CURRENT.lock().unwrap().as_ref().map(|(_, c)| c.clone());
    if let Some(c) = client {
        c.send(msg);
    }
}

/// `notifications/progress` for the request being executed, when it carried a progressToken.
pub fn progress(done: f64, total: f64, message: &str) {
    let Some(token) = PROGRESS.lock().unwrap().clone() else { return };
    to_current(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {"progressToken": token, "progress": done, "total": total, "message": message}
    }));
}

/// `notifications/progress` without a known total (a script: the number of steps so far).
pub fn progress_count(done: f64, message: &str) {
    let Some(token) = PROGRESS.lock().unwrap().clone() else { return };
    to_current(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {"progressToken": token, "progress": done, "message": message}
    }));
}

/// The longest request line accepted (bytes). A longer one is skipped and answered with an error, so a
/// broken or hostile client can't make the server buffer without limit.
pub const MAX_LINE: usize = 32 * 1024 * 1024;

/// Read one line (without its newline) into `buf`, keeping at most `max` bytes. Some(true): a line is in
/// `buf`; Some(false): the line was longer than `max` and has been skipped; None: end of input.
pub fn read_line_limited<R: BufRead>(r: &mut R, buf: &mut Vec<u8>, max: usize) -> io::Result<Option<bool>> {
    buf.clear();
    let mut seen = 0usize;
    let mut too_long = false;
    loop {
        let chunk = r.fill_buf()?;
        if chunk.is_empty() {
            return Ok(if seen == 0 { None } else { Some(!too_long) });
        }
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        if !too_long {
            if buf.len() + take > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        seen += take + usize::from(done);
        r.consume(take + usize::from(done));
        if done {
            return Ok(Some(!too_long));
        }
    }
}

/// Reads one client's requests until its input ends. Cancellations and everything that must work while a tool runs are
/// handled here; the rest goes to the main thread.
pub fn read_loop<R: BufRead>(input: &mut R, client: &Arc<Client>, tx: &mpsc::Sender<Job>) {
    let mut raw: Vec<u8> = Vec::new();
    loop {
        match read_line_limited(input, &mut raw, MAX_LINE) {
            Ok(Some(true)) => {}
            Ok(Some(false)) => {
                client.send(&error(Value::Null, -32600, &format!("request too large: a line is limited to {} MB and was skipped", MAX_LINE / (1024 * 1024)), None));
                continue;
            }
            _ => break,
        }
        let Ok(line) = std::str::from_utf8(&raw) else {
            client.send(&error(Value::Null, -32700, "parse error: the line is not valid UTF-8", None));
            continue;
        };
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                client.send(&error(Value::Null, -32700, &format!("parse error: {e}"), None));
                continue;
            }
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "notifications/cancelled" {
            // only a request still pending can be cancelled; anything else is ignored
            if let Some(rid) = msg.pointer("/params/requestId") {
                let key = key(client, rid);
                if has(&PENDING, &key) {
                    let reason = msg.pointer("/params/reason").and_then(Value::as_str).unwrap_or("");
                    eprintln!("mcp: request {key} cancelled by the client {reason}");
                    add(&CANCELLED, key);
                } else {
                    broker::cancel_task(&key);
                }
            }
            continue;
        }
        let id = msg.get("id").filter(|i| !i.is_null()).cloned();
        if broker::is_engine() {
            let none = Value::Null;
            let params = msg.get("params").unwrap_or(&none);
            if method.starts_with("live/") {
                let r = broker::control(client, method, params);
                if let Some(id) = id {
                    client.send(&match r {
                        Ok(v) => result(id, v),
                        Err(e) => error(id, INVALID_PARAMS, &e, None),
                    });
                }
                continue;
            }
            if let Some(id) = id.as_ref().filter(|_| method == "tools/call" && params["name"] == LIVE_TASK && offers_live_task(client)) {
                match era(client, id, params) {
                    Err(e) => client.send(&e),
                    Ok(era) => {
                        let token = params.pointer("/_meta/progressToken").filter(|t| t.is_string() || t.is_number()).cloned();
                        broker::start_task(client, key(client, id), id.clone(), era == Era::Modern, &params["arguments"], token);
                    }
                }
                continue;
            }
        }
        // everything but a tool call is answered at once, so a session can connect while another one's long call runs
        if let Some(id) = id.as_ref().filter(|_| broker::is_engine() && method != "tools/call") {
            if let Some(registry) = REGISTRY.get() {
                client.send(&dispatch(registry, client, id.clone(), method, msg.get("params").unwrap_or(&Value::Null)));
                continue;
            }
        }
        if let Some(id) = &id {
            add(&PENDING, key(client, id));
        }
        if tx.send(Job { client: client.clone(), msg }).is_err() {
            break;
        }
    }
}

/// The plain stdio server: one client, for as long as its stdin is open.
pub fn serve(registry: Registry) {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("stdin".into())
        // stdin closed: the client is gone; dropping tx ends serve_jobs()
        .spawn(move || read_loop(&mut io::stdin().lock(), &Client::stdio(), &tx))
        .expect("stdin thread");
    serve_jobs(registry, rx);
}

/// Runs requests one at a time (one mouse, one keyboard) on the calling thread.
pub fn serve_jobs(registry: Registry, rx: mpsc::Receiver<Job>) {
    let registry = REGISTRY.get_or_init(|| registry);
    for job in rx {
        handle(registry, job);
    }
}

fn handle(registry: &Registry, Job { client, msg }: Job) {
    let Some(id) = msg.get("id").filter(|i| !i.is_null()).cloned() else {
        return; // notification (initialized, ...): nothing to answer
    };
    let key = key(&client, &id);
    let finish_request = |key: &str| {
        remove(&PENDING, key);
        remove(&CANCELLED, key);
        remove(&INTERRUPTED, key);
        *CURRENT.lock().unwrap() = None;
        *PROGRESS.lock().unwrap() = None;
    };
    // cancelled before it started
    if has(&CANCELLED, &key) {
        finish_request(&key);
        return;
    }
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("").to_string();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    if method == "tools/call" && has(&INTERRUPTED, &key) {
        // stopped or paused while it waited: what it was based on is no longer true
        finish_request(&key);
        let modern = matches!(era(&client, &id, &params), Ok(Era::Modern));
        client.send(&result(id, tool_result(modern, "interrupted by the user before it started, so nothing was done", true)));
        return;
    }
    *CURRENT.lock().unwrap() = Some((key.clone(), client.clone()));
    *PROGRESS.lock().unwrap() = params.pointer("/_meta/progressToken").filter(|t| t.is_string() || t.is_number()).cloned();
    let reply = dispatch(registry, &client, id, &method, &params);
    let silent = has(&CANCELLED, &key);
    finish_request(&key);
    if silent {
        return; // per spec: no response for a request its client cancelled
    }
    client.send(&reply);
}

/// How a request identifies its protocol era.
#[derive(Clone, Copy, PartialEq)]
enum Era {
    Modern,
    Legacy,
}

/// Version handling per request: the `_meta` key decides; without it the request must follow a
/// legacy `initialize`.
fn era(client: &Client, id: &Value, params: &Value) -> Result<Era, Value> {
    match params.pointer("/_meta").and_then(|m| m.get(META_VERSION)) {
        Some(Value::String(v)) => {
            if !SUPPORTED.contains(&v.as_str()) {
                return Err(error(
                    id.clone(),
                    UNSUPPORTED_VERSION,
                    "Unsupported protocol version",
                    Some(json!({"supported": SUPPORTED, "requested": v})),
                ));
            }
            Ok(if v == PROTOCOL { Era::Modern } else { Era::Legacy })
        }
        Some(_) => Err(error(id.clone(), INVALID_PARAMS, &format!("_meta[{META_VERSION}] must be a string"), None)),
        None if client.initialized.load(Ordering::Relaxed) => Ok(Era::Legacy),
        None => Err(error(
            id.clone(),
            INVALID_PARAMS,
            &format!("missing _meta[{META_VERSION}] (e.g. \"{PROTOCOL}\"); legacy clients must call initialize first"),
            Some(json!({"supported": SUPPORTED})),
        )),
    }
}

/// Modern results carry `resultType` and the server's identity in `_meta`.
fn finish_result(era: Era, mut result: Value) -> Value {
    if era == Era::Modern {
        result["resultType"] = json!("complete");
        let meta = result.as_object_mut().unwrap().entry("_meta").or_insert_with(|| json!({}));
        meta[META_SERVER_INFO] = server_info();
    }
    result
}

fn dispatch(registry: &Registry, client: &Arc<Client>, id: Value, method: &str, params: &Value) -> Value {
    crate::client::note(params); // who is connected: the indicator's colour and name follow the client
    match method {
        "initialize" => {
            // legacy handshake (2025-11-25 and earlier): echo a version we serve, else our newest legacy one
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = if SUPPORTED[1..].contains(&asked) { asked } else { SUPPORTED[1] };
            client.initialized.store(true, Ordering::Relaxed);
            result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": server_info(),
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "server/discover" => {
            // answered even without _meta (it is the probe); an unsupported version is still reported
            if let Some(Value::String(v)) = params.pointer("/_meta").and_then(|m| m.get(META_VERSION)) {
                if !SUPPORTED.contains(&v.as_str()) {
                    return error(id, UNSUPPORTED_VERSION, "Unsupported protocol version", Some(json!({"supported": SUPPORTED, "requested": v})));
                }
            }
            result(
                id,
                finish_result(
                    Era::Modern,
                    json!({
                        "supportedVersions": SUPPORTED,
                        "capabilities": {"tools": {"listChanged": false}},
                        "instructions": INSTRUCTIONS,
                        "ttlMs": LIST_TTL_MS,
                        "cacheScope": "public",
                    }),
                ),
            )
        }
        "ping" => result(id, json!({})),
        "tools/list" => match era(client, &id, params) {
            Err(e) => e,
            Ok(era) => result(
                id,
                finish_result(era, json!({"tools": tool_list(registry, client), "ttlMs": LIST_TTL_MS, "cacheScope": "public"})),
            ),
        },
        "tools/call" => match era(client, &id, params) {
            Err(e) => e,
            Ok(era) => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return error(id, INVALID_PARAMS, "tools/call needs a tool name", None);
                };
                if !registry.has(name) {
                    return error(id, INVALID_PARAMS, &format!("Unknown tool: {name}"), None);
                }
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let t0 = std::time::Instant::now();
                let done = broker::admit(client, name, params).and_then(|_| {
                    broker::action_event(client, name, &args, "pending", 0, "");
                    let r = registry.call(name, args.clone());
                    let phase = match &r {
                        Ok(_) => "completed",
                        Err(_) if cancelled() => "cancelled",
                        Err(_) => "failed",
                    };
                    let why = r.as_ref().err().map(|e| e.chars().take(200).collect::<String>()).unwrap_or_default();
                    broker::action_event(client, name, &args, phase, t0.elapsed().as_millis(), &why);
                    r
                });
                let body = match done {
                    Ok(out) => {
                        let mut r = json!({"content": out.content, "isError": false});
                        if let Some(sc) = out.structured {
                            r["structuredContent"] = sc;
                        }
                        r
                    }
                    Err(e) => json!({"content": [Content::text(e)], "isError": true}),
                };
                result(id, finish_result(era, body))
            }
        },
        _ => error(id, -32601, &format!("method not found: {method}"), None),
    }
}

fn result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut e = json!({"code": code, "message": message});
    if let Some(d) = data {
        e["data"] = d;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": e})
}

/// A plain text tool result.
pub fn tool_result(modern: bool, text: &str, is_error: bool) -> Value {
    finish_result(if modern { Era::Modern } else { Era::Legacy }, json!({"content": [Content::text(text)], "isError": is_error}))
}

const LIVE_TASK: &str = "live_task";

/// The live assistant's own session never sees the tool: it cannot hand its work to itself.
fn offers_live_task(client: &Client) -> bool {
    client.role == Role::App || client.role == Role::Mcp && broker::offers_live_task()
}

fn tool_list(registry: &Registry, client: &Client) -> Vec<Value> {
    let mut tools = registry.list();
    if broker::is_engine() && offers_live_task(client) {
        tools.push(json!({
            "name": LIVE_TASK,
            "title": "Live desktop assistant",
            "description": "Hand a desktop task to the live assistant: it works on the screen, says what it is doing and takes the user's questions and corrections by voice or typing while it works. Use it for a task on the screen that the user follows live; use the other tools for a single quick step. Returns when the task is done, was stopped, or needs an answer (then ask the user and call again with reply_to). While it runs, do not use the other desktop tools.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "objective": {"type": "string", "description": "What the user wants, in their words, complete"},
                    "context": {"type": "string", "description": "What the assistant must know from this conversation: names, paths, decisions, what is already open or done"},
                    "constraints": {"type": "string", "description": "What it must not do, and which steps the user has already approved"},
                    "reply_to": {"type": "string", "description": "The task id of an earlier call that asked something; objective is then the user's answer"}
                },
                "required": ["objective"]
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": true}
        }));
    }
    tools
}

/// One message per line, written atomically (the reader thread and the main thread both write).
pub fn write_stdout(msg: &Value) {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let _ = serde_json::to_writer(&mut out, msg);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_are_skipped_and_the_next_one_is_read() {
        let data = b"short\n0123456789ABCDEF\nok\r\nlast".to_vec();
        let mut r = io::Cursor::new(data);
        let mut buf = Vec::new();
        assert_eq!(read_line_limited(&mut r, &mut buf, 8).unwrap(), Some(true));
        assert_eq!(buf, b"short");
        assert_eq!(read_line_limited(&mut r, &mut buf, 8).unwrap(), Some(false)); // 16 bytes > 8
        assert!(buf.is_empty());
        assert_eq!(read_line_limited(&mut r, &mut buf, 8).unwrap(), Some(true));
        assert_eq!(buf, b"ok\r");
        assert_eq!(read_line_limited(&mut r, &mut buf, 8).unwrap(), Some(true)); // no trailing newline
        assert_eq!(buf, b"last");
        assert_eq!(read_line_limited(&mut r, &mut buf, 8).unwrap(), None);
    }
}
