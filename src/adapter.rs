//! The thin stdio side: what Claude Code (or the live host) starts. It connects to the one engine of this Windows
//! session, starts it when there is none, and passes lines through unchanged. It holds no desktop state of its own.

use std::collections::HashSet;
use std::io::{self, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ipc::{self, Pipe, Reader};
use crate::mcp::{read_line_limited, MAX_LINE};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Starts a process that outlives us: no console, and out of the client's job object when the job allows that.
pub fn spawn_detached(cmd: &mut std::process::Command) -> io::Result<std::process::Child> {
    use std::process::Stdio;
    // diagnostics on request: what the engine says about itself (no contents), otherwise nothing is kept
    let log = std::env::var_os("CLAUDIVE_LIVE_ENGINE_LOG").and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(log.map(Stdio::from).unwrap_or_else(Stdio::null));
    match cmd.creation_flags(DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB).spawn() {
        Ok(c) => Ok(c),
        Err(_) => cmd.creation_flags(CREATE_NO_WINDOW).spawn(),
    }
}

fn start_engine() -> io::Result<()> {
    let mut c = std::process::Command::new(std::env::current_exe()?);
    c.arg("--engine");
    for (k, _) in std::env::vars_os() {
        // nothing of the starting session leaks into the engine, which serves every session
        let n = k.to_string_lossy().to_uppercase();
        // nor does it decide which claude.exe runs and with which settings (tests may)
        let decides = matches!(n.as_str(), "CLAUDIVE_LIVE_CLAUDE" | "CLAUDIVE_LIVE_SETTINGS" | "CLAUDIVE_LIVE_LOG") && !crate::broker::typed_control();
        if n.starts_with("CLAUDE") || n.starts_with("ANTHROPIC") || decides {
            c.env_remove(&k);
        }
    }
    spawn_detached(&mut c).map(|_| ())
}

type Connection = (Arc<Pipe>, BufReader<Reader>, Value);

/// Connects to an engine that is already there and says hello.
pub fn greet(role: &str) -> io::Result<Connection> {
    let (pipe, token) = ipc::connect()?;
    let hello = json!({"token": token, "role": role, "host_key": std::env::var("CLAUDIVE_LIVE_HOST_KEY").ok(), "exec_key": std::env::var("CLAUDIVE_LIVE_EXEC_KEY").ok()});
    pipe.write(format!("{hello}\n").as_bytes())?;
    let mut r = BufReader::new(Reader(pipe.clone()));
    let mut line = Vec::new();
    match read_line_limited(&mut r, &mut line, 4096)? {
        Some(true) => {}
        _ => return Err(io::ErrorKind::ConnectionRefused.into()),
    }
    let v: Value = serde_json::from_slice(&line).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    if v["ok"] != json!(true) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, v["error"].as_str().unwrap_or("refused").to_string()));
    }
    Ok((pipe, r, v))
}

/// A connection that has said hello, to an engine started for it when there is none. `role` is mcp, executor, host or control.
pub fn open(role: &str) -> io::Result<Connection> {
    let t0 = Instant::now();
    let (mut started, mut refused) = (false, 0);
    loop {
        match greet(role) {
            Ok(x) => return Ok(x),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                // an engine that has just taken the name may not have stored its token yet
                refused += 1;
                if refused > 5 {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                if !started {
                    start_engine()?;
                    started = true;
                } else if t0.elapsed() > Duration::from_secs(10) {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// `turn-ended` with the shared engine: which session's turn it was (the nearest Claude Code process above us). An engine
/// that is not running is not started for this.
pub fn notify_turn_ended() {
    let chain = crate::win::ancestor_chain();
    let Some((pid, _)) = chain.iter().find(|(_, n)| n == "claude.exe" || n == "node.exe") else { return };
    if let Ok((p, mut r, _)) = greet("control") {
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "live/turn_ended", "params": {"pid": pid}});
        if p.write(format!("{req}\n").as_bytes()).is_ok() {
            let _ = read_line_limited(&mut r, &mut Vec::new(), 4096);
        }
    }
}

fn out(line: &[u8]) {
    let so = io::stdout();
    let mut o = so.lock();
    let _ = o.write_all(line);
    let _ = o.write_all(b"\n");
    let _ = o.flush();
}

#[derive(Default)]
struct Shared {
    /// request ids (JSON text) sent on and not answered yet
    open: HashSet<String>,
    /// the client's `initialize` line, said again after a reconnect
    init: Option<Vec<u8>>,
    pipe: Option<Arc<Pipe>>,
}

fn rpc_error(id: &Value, message: &str) -> Vec<u8> {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": message}}).to_string().into_bytes()
}

const REINIT: &str = "adapter-reinitialize";

/// Copies engine -> stdout until the connection ends; then answers what was still open, so the client never waits.
fn pump(mut r: BufReader<Reader>, shared: Arc<Mutex<Shared>>, me: Arc<Pipe>, role: &str) {
    let mut line = Vec::new();
    while let Ok(Some(ok)) = read_line_limited(&mut r, &mut line, MAX_LINE * 2) {
        if !ok {
            continue;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&line) {
            if let Some(id) = v.get("id").filter(|_| v.get("method").is_none()) {
                if id == &json!(REINIT) {
                    continue;
                }
                shared.lock().unwrap().open.remove(&id.to_string());
            }
        }
        out(&line);
    }
    let mut s = shared.lock().unwrap();
    if s.pipe.as_ref().is_some_and(|p| Arc::ptr_eq(p, &me)) {
        s.pipe = None;
        for id in s.open.drain() {
            let id: Value = serde_json::from_str(&id).unwrap_or(Value::Null);
            out(&rpc_error(&id, "the desktop engine stopped while this was running. It may have been partly done: look at the screen before going on"));
        }
        if role != "mcp" {
            std::process::exit(0); // the live host belongs to that one engine; only an ordinary session gets a new one
        }
    }
}

/// Runs until the client closes stdin. Returns the exit code.
pub fn run(role: &str) -> i32 {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let attach = |shared: &Arc<Mutex<Shared>>| -> io::Result<Arc<Pipe>> {
        let (p, r, hello) = open(role)?;
        shared.lock().unwrap().pipe = Some(p.clone());
        if role == "host" {
            out(json!({"jsonrpc": "2.0", "method": "live/hello", "params": hello}).to_string().as_bytes());
        }
        if let Some(init) = shared.lock().unwrap().init.clone() {
            let _ = p.write(&init);
        }
        let (s, me, role) = (shared.clone(), p.clone(), role.to_string());
        let _ = std::thread::Builder::new().name("from-engine".into()).spawn(move || pump(r, s, me, &role));
        Ok(p)
    };
    if let Err(e) = attach(&shared) {
        eprintln!("adapter: {e}"); // tried again with the first request
        if role != "mcp" {
            return 1;
        }
    }
    let mut stdin = io::stdin().lock();
    let mut raw = Vec::new();
    loop {
        match read_line_limited(&mut stdin, &mut raw, MAX_LINE) {
            Ok(Some(true)) => {}
            Ok(Some(false)) => {
                out(&rpc_error(&Value::Null, "request too large"));
                continue;
            }
            _ => break,
        }
        let msg: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let id = msg.get("id").filter(|i| !i.is_null() && msg.get("method").is_some()).cloned();
        let p = shared.lock().unwrap().pipe.clone();
        let p = match p {
            Some(p) => p,
            None => match attach(&shared) {
                Ok(p) => p,
                Err(e) => {
                    if let Some(id) = id {
                        out(&rpc_error(&id, &format!("the desktop engine could not be started or reached: {e}")));
                    }
                    continue;
                }
            },
        };
        if let Some(id) = &id {
            let mut s = shared.lock().unwrap();
            s.open.insert(id.to_string());
            if msg["method"] == "initialize" {
                let mut again = msg.clone();
                again["id"] = json!(REINIT);
                s.init = Some(format!("{again}\n").into_bytes());
            }
        }
        raw.push(b'\n');
        if p.write(&raw).is_err() {
            let was_open = id.as_ref().is_some_and(|id| shared.lock().unwrap().open.remove(&id.to_string()));
            if was_open {
                out(&rpc_error(id.as_ref().unwrap(), "the desktop engine went away; try again"));
            }
            shared.lock().unwrap().pipe = None;
        }
    }
    let p = shared.lock().unwrap().pipe.take();
    if let Some(p) = p {
        p.abort();
    }
    0
}

/// `claudive.exe live <method> [json params]`: one request from the command line, the answer on stdout.
pub fn once(method: &str, params: Value) -> i32 {
    let (p, mut r, _) = match open("control") {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": format!("live/{method}"), "params": params});
    if p.write(format!("{req}\n").as_bytes()).is_err() {
        return 1;
    }
    let mut line = Vec::new();
    while let Ok(Some(true)) = read_line_limited(&mut r, &mut line, MAX_LINE) {
        let v: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
        if v["id"] == json!(1) {
            println!("{}", v.get("result").or_else(|| v.get("error")).unwrap_or(&Value::Null));
            return i32::from(v.get("error").is_some());
        }
    }
    1
}
