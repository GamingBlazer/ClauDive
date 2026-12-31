//! The one engine of a Windows session, shared by every client: who may use the desktop, the direct stop, pause, live
//! tasks handed over by an ordinary Claude Code session, and the event stream the live host narrates from.
//!
//! Rules:
//!  * One owner at a time. Input and everything that changes what the engine looks at needs the desktop; a second client
//!    is refused (never queued: by the time it ran, what it was based on would be stale).
//!  * The live host and its Claude session are one owner ("live").
//!  * A stop works from any thread at any moment, without the model: it raises the user's stop, cancels everything
//!    running or waiting, and moves the generation on, so requests made before it are refused.
//!  * A client that goes away takes its own work with it and frees the desktop.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ipc::Pipe;
use crate::overlay::{PointerStyle, UiAction, UiState};
use crate::sync::Mutex;
use crate::{hooks, session};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// an ordinary MCP client (a Claude Code session)
    Mcp,
    /// the live assistant's own Claude session
    Executor,
    /// the live assistant's host process
    Host,
    /// a command-line request (stop, status)
    Control,
    /// the task box: the user hands over tasks there, without an AI app
    App,
}

enum Sink {
    Stdout,
    Pipe { tx: SyncSender<Vec<u8>>, pipe: Arc<Pipe> },
}

pub struct Client {
    pub id: u64,
    pub role: Role,
    pub initialized: AtomicBool,
    sink: Sink,
}

impl Client {
    pub fn stdio() -> Arc<Client> {
        Arc::new(Client { id: 0, role: Role::Mcp, initialized: AtomicBool::new(false), sink: Sink::Stdout })
    }

    fn piped(role: Role, pipe: Arc<Pipe>) -> Arc<Client> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (tx, rx): (_, Receiver<Vec<u8>>) = sync_channel(256);
        let p = pipe.clone();
        // a client that does not read its pipe must never hold the engine up: its own thread writes
        let _ = std::thread::Builder::new().name("pipe-writer".into()).spawn(move || {
            for line in rx {
                if p.write(&line).is_err() {
                    break;
                }
            }
            p.abort();
        });
        Arc::new(Client { id: NEXT.fetch_add(1, Ordering::Relaxed), role, initialized: AtomicBool::new(false), sink: Sink::Pipe { tx, pipe } })
    }

    /// Sends an answer. A client whose queue is full is hung: it is disconnected.
    pub fn send(&self, msg: &Value) {
        self.push(msg, true);
    }

    fn push(&self, msg: &Value, must: bool) {
        match &self.sink {
            Sink::Stdout => crate::mcp::write_stdout(msg),
            Sink::Pipe { tx, pipe } => {
                let mut b = serde_json::to_vec(msg).unwrap_or_default();
                b.push(b'\n');
                if let Err(TrySendError::Full(_)) = tx.try_send(b) {
                    if must {
                        eprintln!("broker: client {} does not read its answers; disconnected", self.id);
                        pipe.abort();
                    }
                }
            }
        }
    }

    /// Ends the connection; its reader notices and cleans up.
    fn abort(&self) {
        if let Sink::Pipe { pipe, .. } = &self.sink {
            pipe.abort();
        }
    }

    /// Who this client acts for: the live host and its executor are one.
    fn owner(&self) -> String {
        match self.role {
            Role::Host | Role::Executor => LIVE.into(),
            _ => format!("c{}", self.id),
        }
    }
}

const LIVE: &str = "live";

/// A desktop task an ordinary session handed to the live assistant; answered when the host reports the result.
struct LiveTask {
    id: String,
    key: String,
    client: Arc<Client>,
    rpc_id: Value,
    modern: bool,
    progress_token: Option<Value>,
    request: Value,
    sent: bool,
    created: Instant,
    progress: u64,
}

#[derive(Default)]
struct State {
    clients: HashMap<u64, Arc<Client>>,
    owner: Option<String>,
    task: Option<LiveTask>,
    task_no: u64,
    host_key: Option<String>,
    exec_key: Option<String>,
    host_started: Option<Instant>,
    alone_since: Option<Instant>,
    /// said while the host was still starting
    early: Vec<String>,
}

static S: Mutex<Option<State>> = Mutex::new(None);
/// This process is the shared engine (not a plain stdio server).
static ENGINE: AtomicBool = AtomicBool::new(false);
/// Moves on at every stop; a request made for an older generation is refused.
pub static GENERATION: AtomicU64 = AtomicU64::new(1);
static SEQ: AtomicU64 = AtomicU64::new(0);
static PAUSED: AtomicBool = AtomicBool::new(false);
// what the session code asks while it holds its own lock (atomics, so no lock order can go wrong)
static OWNER_IS_LIVE: AtomicBool = AtomicBool::new(false);
static LIVE_BUSY: AtomicBool = AtomicBool::new(false);
static LIVE_IDLE_S: AtomicU64 = AtomicU64::new(600);
static OWNER_TURN_OVER: AtomicBool = AtomicBool::new(false);
/// the session that handed over the latest live task
static ORIGIN: AtomicU64 = AtomicU64::new(0);
static MCP_CLIENTS: AtomicUsize = AtomicUsize::new(0);
/// The session the desktop works for (for the live assistant: the one that handed the task over), 0: none.
static WORKS_FOR: AtomicU64 = AtomicU64::new(0);
/// Whose work the user stopped, and when that session's turn ended after it (unix ms, 0: not yet).
static STOPPED_FOR: AtomicU64 = AtomicU64::new(0);
static STOPPED_TURN_ENDED_MS: AtomicU64 = AtomicU64::new(0);
/// The live task was cancelled or its session has gone: the executor may not act until there is new work from the user.
static LIVE_BLOCKED: AtomicBool = AtomicBool::new(false);
/// The live assistant has acted since the user last asked for something: from then on the user's mouse and keyboard pause it.
static LIVE_ACTED: AtomicBool = AtomicBool::new(false);

fn set_busy(on: bool) {
    LIVE_BUSY.store(on, Ordering::Relaxed);
    hooks::LIVE.store(on, Ordering::Relaxed);
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(S.lock().unwrap().get_or_insert_with(State::default))
}

pub fn is_engine() -> bool {
    ENGINE.load(Ordering::Relaxed)
}

fn setting(path: &str) -> Option<&'static Value> {
    crate::config().pointer(&format!("/live/{path}"))
}

/// The live assistant is switched on in config.json (`live.enabled`).
pub fn live_enabled() -> bool {
    setting("enabled").and_then(Value::as_bool).unwrap_or(false)
}

/// Development and tests only: the command line may speak for the user (`live say`, `live resume`) and start a host by hand.
/// Off by default, because an agent with a shell could otherwise lift the user's own stop.
pub fn typed_control() -> bool {
    setting("allowTypedControl").and_then(Value::as_bool).unwrap_or(false)
}

/// The live assistant may be started by itself (`live.assistant`).
fn assistant_on() -> bool {
    setting("assistant").and_then(Value::as_bool).unwrap_or(false)
}

/// Ordinary sessions are offered `live_task`: only when it can work.
pub fn offers_live_task() -> bool {
    live_enabled() && (assistant_on() || typed_control())
}

// ---------- what the session code asks ----------

/// The desktop works for the live assistant.
pub fn for_live() -> bool {
    is_engine() && OWNER_IS_LIVE.load(Ordering::Relaxed)
}

/// How long a task may go without a call before it ends.
pub fn idle_limit(normal: Duration) -> Duration {
    if OWNER_IS_LIVE.load(Ordering::Relaxed) && LIVE_BUSY.load(Ordering::Relaxed) {
        Duration::from_secs(LIVE_IDLE_S.load(Ordering::Relaxed))
    } else {
        normal
    }
}

/// Does the shared turn-ended file end the task running now? It names no session, so with the shared engine it only counts
/// when there is exactly one ordinary client and that one owns the desktop.
pub fn file_ends_task() -> bool {
    !is_engine() || (!OWNER_IS_LIVE.load(Ordering::Relaxed) && MCP_CLIENTS.load(Ordering::Relaxed) == 1)
}

/// The owner's own turn ended (`live/turn_ended`, matched by process): asked once per task.
pub fn take_turn_over() -> bool {
    OWNER_TURN_OVER.swap(false, Ordering::Relaxed)
}

/// A task starts: an earlier turn end has nothing to do with it.
pub fn forget_turn_over() {
    OWNER_TURN_OVER.store(false, Ordering::Relaxed);
}

/// The user stops: requests made until now are void. Called from the hooks, so atomics only.
pub fn note_stop() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    STOPPED_FOR.store(WORKS_FOR.load(Ordering::Relaxed), Ordering::Relaxed);
    STOPPED_TURN_ENDED_MS.store(0, Ordering::Relaxed);
}

/// When the turn of the session that was stopped ended, if it did after the stop at `since_ms`. With several sessions the
/// shared file says nothing about which one it was.
pub fn stopped_turn_ended_ms(since_ms: u64) -> Option<u64> {
    if !is_engine() || MCP_CLIENTS.load(Ordering::Relaxed) <= 1 {
        return session::turn_ended_at_ms(since_ms);
    }
    Some(STOPPED_TURN_ENDED_MS.load(Ordering::Relaxed)).filter(|t| *t > since_ms)
}

/// The session whose window counts for "the user came back to the AI app" (None: any).
pub fn stopped_for() -> Option<u64> {
    Some(STOPPED_FOR.load(Ordering::Relaxed)).filter(|c| is_engine() && *c != 0 && hooks::STOP.load(Ordering::Relaxed))
}

// ---------- ownership ----------

/// The desktop has a new owner: whose turn, home window and idle time count from now on.
fn took(live: bool, client: u64) {
    OWNER_IS_LIVE.store(live, Ordering::Relaxed);
    OWNER_TURN_OVER.store(false, Ordering::Relaxed);
    let home = if live { ORIGIN.load(Ordering::Relaxed) } else { client };
    WORKS_FOR.store(home, Ordering::Relaxed);
    crate::home::use_client(home, live);
}

/// Tools that neither act nor change what the engine looks at: open to everyone.
fn needs_desktop(tool: &str) -> bool {
    !matches!(tool, "status" | "list_apps")
}

/// Pure rule: may `who` act now? `held` is the present owner, `active` whether its task is still running.
pub fn may_take(who: &str, held: Option<&str>, active: bool) -> bool {
    match held {
        None => true,
        Some(h) => h == who || !active,
    }
}

/// Is an engine of an older build (one per session, no ownership) working on the desktop right now? From v0.4.0 on
/// its indicator windows are mapped only while its task runs; v0.3.x keeps them mapped all the time, so an open session of
/// that version counts as busy until it is closed or updated. The window classes keep their names from before ClauDive had
/// its own on purpose: servers of that time are recognised here, and the two respect each other.
fn older_engine_active() -> bool {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, IsWindowVisible};
    // debug builds only: processes whose windows do not count, comma separated (tests beside the user's own older servers)
    #[cfg(debug_assertions)]
    let ignored: Vec<u32> = std::env::var("CLAUDIVE_TEST_IGNORE_PIDS").unwrap_or_default().split(',').filter_map(|p| p.trim().parse().ok()).collect();
    #[cfg(not(debug_assertions))]
    let ignored: [u32; 0] = [];
    [w!("ClaudeDesktopControlOverlay"), w!("ClaudeDesktopControlPanel")].iter().any(|class| {
        let mut after = None;
        unsafe {
            while let Ok(h) = FindWindowExW(None, after, *class, None) {
                if h.0.is_null() {
                    break;
                }
                let pid = crate::win::pid_of(h);
                if pid != std::process::id() && !ignored.contains(&pid) && IsWindowVisible(h).as_bool() {
                    return true;
                }
                after = Some(h);
            }
        }
        false
    })
}

/// Asked on the main thread right before a tool runs.
pub fn admit(client: &Arc<Client>, tool: &str, params: &Value) -> Result<(), String> {
    if !is_engine() || !needs_desktop(tool) {
        return Ok(());
    }
    if matches!(client.role, Role::Control | Role::App) {
        return Err("this connection may not use the desktop".into());
    }
    if let Some(g) = params.pointer("/_meta/live~1generation").and_then(Value::as_u64) {
        if g < GENERATION.load(Ordering::Relaxed) {
            return Err("this request was made before the user's stop and is no longer valid; nothing was done".into());
        }
    }
    let who = client.owner();
    if who == LIVE && LIVE_BLOCKED.load(Ordering::Relaxed) && tool != "finish" {
        return Err("this task is over, so nothing was done".into());
    }
    let running = session::TASK.lock().unwrap().active;
    let (ok, changed) = with(|s| {
        // the live assistant keeps the desktop between two actions; a session that has finished does not
        let active = running || (LIVE_BUSY.load(Ordering::Relaxed) && s.owner.as_deref() == Some(LIVE));
        let ok = may_take(&who, s.owner.as_deref(), active);
        let changed = ok && s.owner.as_deref() != Some(who.as_str());
        if changed && tool != "finish" {
            s.owner = Some(who.clone());
        }
        (ok, changed)
    });
    if tool == "finish" && (!ok || changed) {
        // finish from someone who owns nothing must not end another session's task
        return Err("nothing to finish: this session is not using the desktop".into());
    }
    if !ok {
        return Err("the desktop is in use by another Claude session, so nothing was done. Wait for it to finish, or ask the user which one should go on".into());
    }
    if who == LIVE && PAUSED.load(Ordering::Relaxed) && tool != "finish" {
        return Err("paused by the user, so nothing was done. Wait: they will say when to go on".into());
    }
    if older_engine_active() {
        // it cannot know about us, so we are the one to step back, at any moment
        if changed {
            with(|s| s.owner = None);
        }
        return Err("an older version of this server in another session is using the desktop, so nothing was done. Try again when it has finished".into());
    }
    if changed {
        took(who == LIVE, client.id);
    }
    if who == LIVE && tool != "finish" {
        if LIVE_ACTED.swap(true, Ordering::Relaxed) && crate::guards::taken_over() {
            PAUSED.store(true, Ordering::Relaxed);
            let n = crate::mcp::stop_all();
            event("paused", json!({"source": "takeover", "cancelled": n}));
            return Err("the user has used the mouse or the keyboard, so the work is paused and nothing was done. Wait: they will say when to go on".into());
        }
    }
    Ok(())
}

// ---------- events ----------

/// Tells the live host something that has happened. Bounded: a host that does not keep up loses events, never delays input.
pub fn event(kind: &str, mut data: Value) {
    if !is_engine() {
        return;
    }
    data["seq"] = json!(SEQ.fetch_add(1, Ordering::Relaxed) + 1);
    data["generation"] = json!(GENERATION.load(Ordering::Relaxed));
    data["ts"] = json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0));
    data["event"] = json!(kind);
    let hosts: Vec<Arc<Client>> = with(|s| s.clients.values().filter(|c| c.role == Role::Host).cloned().collect());
    let msg = json!({"jsonrpc": "2.0", "method": "live/event", "params": data});
    for h in hosts {
        h.push(&msg, false);
    }
}

/// What an action is about, without anything that was typed or read.
pub fn action_target(tool: &str, args: &Value) -> String {
    let pick = |k: &str| args.get(k).and_then(Value::as_str).map(|s| s.chars().take(60).collect::<String>());
    match tool {
        "click_element" | "find" => pick("target"),
        "set_value" | "read_text" => pick("target").or_else(|| pick("name")),
        "element_action" => pick("element").or_else(|| pick("target")),
        "open_app" | "focus_window" | "move_window" => pick("name"),
        "screenshot" => pick("window"),
        "run_actions" => args.get("actions").and_then(Value::as_array).map(|a| format!("{} steps", a.len())),
        _ => None,
    }
    .unwrap_or_default()
}

pub fn action_event(client: &Arc<Client>, tool: &str, args: &Value, phase: &str, ms: u128, detail: &str) {
    if is_engine() {
        event("action", json!({"owner": client.owner(), "tool": tool, "target": action_target(tool, args), "phase": phase, "ms": ms as u64, "detail": detail}));
    }
}

// ---------- stop, pause, resume ----------

/// The direct stop: works while a tool runs, from any thread, without the model or the network.
pub fn emergency_stop(source: &str) {
    if source != "esc" {
        hooks::raise_stop(); // the hook has done it for Esc
    }
    PAUSED.store(false, Ordering::Relaxed);
    let n = crate::mcp::stop_all();
    // a task the assistant has not heard of yet: it must not begin with it after the stop
    let waiting = with(|s| s.task.as_ref().filter(|t| !t.sent).map(|t| t.id.clone()));
    if let Some(t) = waiting.and_then(|id| end_live_task(&id)) {
        LIVE_BLOCKED.store(true, Ordering::Relaxed);
        free_live();
        task_reply(&t, "The user stopped the task before it began. Nothing was done. Do not go on until the user says so.", false);
    }
    if n == 0 {
        // nothing is running that would notice: take the indicator down now
        if session::TASK.lock().unwrap().active {
            session::end();
            crate::overlay::end(crate::overlay::STOPPED_TEXT, crate::overlay::STOP_COLOR);
        }
    }
    event("stopped", json!({"source": source, "cancelled": n}));
}

fn pause(on: bool) {
    PAUSED.store(on, Ordering::Relaxed);
    let n = if on { crate::mcp::stop_all() } else { 0 };
    event(if on { "paused" } else { "resumed" }, json!({"cancelled": n}));
}

// ---------- live tasks ----------

fn task_reply(t: &LiveTask, text: &str, is_error: bool) {
    let r = crate::mcp::tool_result(t.modern, text, is_error);
    t.client.send(&json!({"jsonrpc": "2.0", "id": t.rpc_id, "result": r}));
}

fn end_live_task(id: &str) -> Option<LiveTask> {
    let t = with(|s| if s.task.as_ref().is_some_and(|t| t.id == id) { s.task.take() } else { None });
    if t.is_some() {
        set_busy(false);
        with(|s| s.early.clear());
    }
    t
}

/// The tool `live_task`, taken on the reader thread: it is answered when the live host reports a result.
pub fn start_task(client: &Arc<Client>, key: String, rpc_id: Value, modern: bool, args: &Value, progress_token: Option<Value>) {
    let refuse = |text: &str| client.send(&json!({"jsonrpc": "2.0", "id": rpc_id, "result": crate::mcp::tool_result(modern, text, true)}));
    let objective = args.get("objective").and_then(Value::as_str).unwrap_or("").trim();
    if objective.is_empty() {
        return refuse("objective is required");
    }
    if crate::home::unknown(client.id) {
        return refuse("the window of this session could not be identified, so the live assistant could not keep off it; use the ordinary desktop tools, or ask the user to set homeApp in config.json");
    }
    if client.role == Role::App {
        // typed and sent by the user's own hand: that is the go-ahead itself
        hooks::user_go_ahead();
        PAUSED.store(false, Ordering::Relaxed);
    } else if hooks::STOP.load(Ordering::Relaxed) && !hooks::try_clear_stop() {
        return refuse(crate::guards::STOP_MESSAGE);
    } else if PAUSED.load(Ordering::Relaxed) {
        return refuse("the user has paused the live assistant, so the task was not started; they go on with the Resume button of its panel");
    }
    let host_known = with(|s| s.clients.values().any(|c| c.role == Role::Host));
    let task = LiveTask {
        id: String::new(),
        key,
        client: client.clone(),
        rpc_id: rpc_id.clone(),
        modern,
        progress_token,
        request: json!({"objective": objective, "context": args.get("context"), "constraints": args.get("constraints"), "reply_to": args.get("reply_to"), "origin": client.id}),
        sent: false,
        created: Instant::now(),
        progress: 0,
    };
    let running = session::TASK.lock().unwrap().active;
    let taken = with(|s| {
        if s.task.is_some() {
            return Err("the live assistant is already working on another task; wait for it or ask the user to stop it");
        }
        if running && s.owner.as_deref().is_some_and(|o| o != LIVE && o != client.owner()) {
            return Err("the desktop is in use by another Claude session, so the task was not started. Wait for it to finish, or ask the user which one should go on");
        }
        s.task_no += 1;
        let mut task = task;
        task.id = format!("t{}", s.task_no);
        s.task = Some(task);
        // from here on the desktop is the live assistant's: neither this session nor another gets in between
        s.owner = Some(LIVE.into());
        LIVE_BLOCKED.store(true, Ordering::Relaxed); // until the host says that an earlier turn is over (live/ready)
        LIVE_ACTED.store(false, Ordering::Relaxed);
        set_busy(true);
        Ok(())
    });
    if let Err(why) = taken {
        return refuse(why);
    }
    ORIGIN.store(client.id, Ordering::Relaxed);
    took(true, client.id);
    if host_known {
        deliver_task();
    } else if let Err(e) = start_host(client.role == Role::App) {
        let id = with(|s| s.task.as_ref().map(|t| t.id.clone())).unwrap_or_default();
        if let Some(t) = end_live_task(&id) {
            free_live();
            task_reply(&t, &format!("the live assistant could not be started ({e}); use the ordinary desktop tools for this task instead"), true);
        }
    }
}

/// The live assistant never came: the desktop is free again.
fn free_live() {
    with(|s| {
        if s.owner.as_deref() == Some(LIVE) {
            s.owner = None;
        }
    });
}

fn deliver_task() {
    let msg = with(|s| {
        s.task.as_mut().filter(|t| !t.sent).map(|t| {
            t.sent = true;
            let mut m = t.request.clone();
            m["task"] = json!(t.id);
            m
        })
    });
    if let Some(m) = msg {
        event("task.start", m);
        for t in with(|s| std::mem::take(&mut s.early)) {
            event("user.text", json!({"text": t, "final": true, "source": "typed"}));
        }
    }
}

/// The parent gave up on its request.
pub fn cancel_task(key: &str) -> bool {
    let id = with(|s| s.task.as_ref().filter(|t| t.key == key).map(|t| t.id.clone()));
    let Some(id) = id else { return false };
    LIVE_BLOCKED.store(true, Ordering::Relaxed); // also for what the model sends before it hears of this
    PAUSED.store(false, Ordering::Relaxed); // nothing is left that waits
    end_live_task(&id);
    crate::mcp::stop_all();
    event("task.cancel", json!({"task": id, "reason": "cancelled by the session that asked"}));
    true
}

/// Starts the live assistant (`--live-host`), when config.json asks for it with `live.assistant` or the user does (`asked`).
fn start_host(asked: bool) -> Result<(), String> {
    if with(|s| s.host_started.is_some_and(|t| t.elapsed() < Duration::from_secs(15))) {
        return Ok(()); // on its way
    }
    if !asked && !assistant_on() {
        return Err("live.assistant is not switched on in config.json".into());
    }
    if crate::live::claude::find().is_none() {
        return Err("Claude Code was not found; live.claude in config.json can name its claude.exe".into());
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let (key, exec_key) = (crate::ipc::random_token(), crate::ipc::random_token());
    let mut c = std::process::Command::new(&me);
    c.arg("--live-host").env("CLAUDIVE_LIVE_HOST_KEY", &key).env("CLAUDIVE_LIVE_EXEC_KEY", &exec_key).env("CLAUDIVE_LIVE_ENGINE", &me);
    if let Some(d) = me.parent() {
        c.current_dir(d);
    }
    with(|s| {
        s.host_key = Some(key);
        s.exec_key = Some(exec_key);
        s.host_started = Some(Instant::now());
    });
    crate::adapter::spawn_detached(&mut c).map(|_| ()).map_err(|e| e.to_string())
}

// ---------- connections ----------

/// The key this engine gave out; where it gave none, only the development setting lets a hand-started host in.
fn key_fits(expected: Option<String>, given: &str) -> bool {
    match expected {
        Some(k) => crate::ipc::same_token(given, &k),
        None => typed_control(),
    }
}

/// One pipe client, from its hello to its end (its own thread).
fn serve_client(pipe: Arc<Pipe>, token: &str, tx: std::sync::mpsc::Sender<crate::mcp::Job>) {
    use std::io::BufReader;
    let refuse = |why: &str| {
        let _ = pipe.write(format!("{}\n", json!({"ok": false, "error": why})).as_bytes());
        std::thread::sleep(Duration::from_millis(100)); // let it be read before the pipe closes
    };
    let pid = pipe.client_pid();
    let mut r = BufReader::new(crate::ipc::Reader(pipe.clone()));
    // a client that connects and says nothing must not keep a pipe instance for ever
    let said = Arc::new(AtomicBool::new(false));
    let (s2, p2) = (said.clone(), pipe.clone());
    let _ = std::thread::Builder::new().name("hello-timer".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs(5));
        if !s2.load(Ordering::Relaxed) {
            p2.abort();
        }
    });
    let mut line = Vec::new();
    let Ok(Some(true)) = crate::mcp::read_line_limited(&mut r, &mut line, 4096) else { return };
    said.store(true, Ordering::Relaxed);
    let hello: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
    if !crate::ipc::same_token(hello["token"].as_str().unwrap_or(""), token) || !crate::ipc::is_own_exe(pid) {
        return refuse("not allowed");
    }
    let role = match hello["role"].as_str() {
        Some("mcp") => Role::Mcp,
        Some("executor") => Role::Executor,
        Some("host") => Role::Host,
        Some("control") => Role::Control,
        Some("app") => Role::App,
        _ => return refuse("unknown role"),
    };
    if role == Role::Host {
        // only the host this engine started (or, for development, one started by hand)
        let given = hello["host_key"].as_str().unwrap_or("");
        if with(|s| s.clients.values().any(|c| c.role == Role::Host)) {
            return refuse("a live host is already connected");
        }
        if !key_fits(with(|s| s.host_key.clone()), given) {
            return refuse("not the host this engine started");
        }
        with(|s| s.host_key = None); // good for one connection
    }
    if role == Role::Executor {
        if !with(|s| s.clients.values().any(|c| c.role == Role::Host)) {
            return refuse("there is no live host");
        }
        if !key_fits(with(|s| s.exec_key.clone()), hello["exec_key"].as_str().unwrap_or("")) {
            return refuse("not the session of the live host");
        }
    }
    let client = Client::piped(role, pipe.clone());
    if matches!(role, Role::Mcp | Role::App) {
        crate::home::add_client(client.id, pid, role == Role::App);
        MCP_CLIENTS.fetch_add(1, Ordering::Relaxed);
    }
    with(|s| {
        s.clients.insert(client.id, client.clone());
        if role == Role::Host {
            s.host_started = None;
        }
    });
    client.send(&json!({"ok": true, "client": client.id, "generation": GENERATION.load(Ordering::Relaxed), "version": env!("CARGO_PKG_VERSION")}));
    if role == Role::Host {
        deliver_task();
    }
    crate::mcp::read_loop(&mut r, &client, &tx);
    // gone: its running and waiting work goes with it, then the desktop is free
    crate::mcp::drop_client(client.id);
    let me = client.owner();
    let held = with(|s| {
        s.clients.remove(&client.id);
        matches!(role, Role::Host | Role::Mcp | Role::App) && s.owner.as_deref() == Some(me.as_str())
    });
    match role {
        Role::Mcp | Role::App => {
            MCP_CLIENTS.fetch_sub(1, Ordering::Relaxed);
            crate::home::remove_client(client.id);
            let mine = with(|s| s.task.as_ref().filter(|t| t.client.id == client.id).map(|t| t.key.clone()));
            if let Some(key) = mine {
                cancel_task(&key);
            }
            if MCP_CLIENTS.load(Ordering::Relaxed) == 0 {
                // the user's last session has closed: the live assistant does not go on by itself
                LIVE_BLOCKED.store(true, Ordering::Relaxed);
                set_busy(false);
                crate::mcp::stop_all();
                event("alone", json!({}));
                eprintln!("engine: the last session has gone; task active: {}", session::TASK.lock().unwrap().active);
                give_back(LIVE);
            }
        }
        Role::Host => {
            LIVE_BLOCKED.store(true, Ordering::Relaxed);
            set_busy(false);
            PAUSED.store(false, Ordering::Relaxed);
            hooks::set_voice_key(0);
            // its Claude session has lost the one it works for
            with(|s| s.clients.values().filter(|c| c.role == Role::Executor).for_each(|c| c.abort()));
            crate::overlay::ui(UiState::default());
            let id = with(|s| s.task.as_ref().map(|t| t.id.clone()));
            if let Some(t) = id.and_then(|id| end_live_task(&id)) {
                task_reply(&t, "the live assistant stopped unexpectedly. The task may be partly done: look at the screen before going on", true);
            }
        }
        _ => {}
    }
    if held {
        give_back(&me); // before the desktop is free: nobody else's task can be meant
        with(|s| {
            if s.owner.as_deref() == Some(me.as_str()) {
                s.owner = None;
            }
        });
    }
}

/// The owner `who` has gone: end its desktop task and take the user back. A task that is running can't change hands, so
/// when `who` still owns it here it is theirs.
fn give_back(who: &str) {
    wait_until_free();
    if session::TASK.lock().unwrap().active && with(|s| s.owner.as_deref() == Some(who)) {
        let ended = session::end_task(session::Reason::Idle);
        session::complete(ended, None);
    }
}

/// After a client's work was cancelled: until its last action has let go of keys and buttons (at most 3 s).
fn wait_until_free() {
    let t = Instant::now();
    while session::TASK.lock().unwrap().busy != 0 && t.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `live/...` requests, answered on the reader thread so that they work while a tool runs.
pub fn control(client: &Arc<Client>, method: &str, p: &Value) -> Result<Value, String> {
    let host = client.role == Role::Host;
    let user = host || client.role == Role::App || (client.role == Role::Control && typed_control());
    let text = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match method {
        "live/status" => Ok(with(|s| {
            json!({"pid": std::process::id(), "owner": s.owner, "generation": GENERATION.load(Ordering::Relaxed), "paused": PAUSED.load(Ordering::Relaxed),
                "stopped": hooks::STOP.load(Ordering::Relaxed), "host": s.clients.values().any(|c| c.role == Role::Host),
                "clients": s.clients.len(), "task": s.task.as_ref().map(|t| t.id.clone())})
        })),
        // stopping is always safe, so any client may
        "live/stop" => {
            emergency_stop(if host { "voice" } else { "command" });
            Ok(json!({"stopped": true, "generation": GENERATION.load(Ordering::Relaxed)}))
        }
        "live/turn_ended" => {
            let pid = p.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
            let from = crate::home::client_of_process(pid);
            if from.is_some_and(|c| c == STOPPED_FOR.load(Ordering::Relaxed)) {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                STOPPED_TURN_ENDED_MS.store(now, Ordering::Relaxed);
            }
            let running = session::TASK.lock().unwrap().active;
            let hit = running && with(|s| s.owner.clone()).is_some_and(|o| from.is_some_and(|c| o == format!("c{c}")));
            if hit {
                OWNER_TURN_OVER.store(true, Ordering::Relaxed);
            }
            Ok(json!({"ended": hit}))
        }
        "live/pause" if user => {
            pause(true);
            Ok(json!({"paused": true}))
        }
        // `generation`: the newest stop the user knew of when they said "go on"; a later one stays
        "live/resume" if user => {
            let late = || p.get("generation").and_then(Value::as_u64).is_some_and(|g| g < GENERATION.load(Ordering::SeqCst));
            if late() {
                return Err("the user has stopped since then".into());
            }
            hooks::user_go_ahead();
            crate::guards::user_says_go();
            if late() {
                hooks::STOP.store(true, Ordering::SeqCst); // stopped in this very moment
                return Err("the user has stopped since then".into());
            }
            pause(false);
            Ok(json!({"paused": false, "generation": GENERATION.load(Ordering::Relaxed)}))
        }
        "live/say" if user => {
            let t: String = text("text").chars().take(2000).collect();
            crate::guards::user_says_go();
            let host_there = with(|s| {
                let there = s.clients.values().any(|c| c.role == Role::Host);
                if !there && s.task.is_some() && s.early.len() < 10 {
                    s.early.push(t.clone());
                }
                there
            });
            if host_there {
                event("user.text", json!({"text": t, "final": true, "source": "typed"}));
            } else if with(|s| s.task.is_none()) {
                return Err("no live task is running".into());
            }
            Ok(json!({"sent": true}))
        }
        "live/config" if host => {
            if let Some(v) = p.get("idleSeconds").and_then(Value::as_u64) {
                LIVE_IDLE_S.store(v.clamp(30, 3600), Ordering::Relaxed);
            }
            if let Some(v) = p.get("voiceKey").and_then(Value::as_u64) {
                hooks::set_voice_key(v as u32);
            }
            if let Some(v) = p.get("pointer").filter(|v| v.is_object()) {
                let d = PointerStyle::default();
                let num = |k: &str, or: f32| v.get(k).and_then(Value::as_f64).map(|n| n as f32).unwrap_or(or);
                let flag = |k: &str, or: bool| v.get(k).and_then(Value::as_bool).unwrap_or(or);
                let word = |k: &str, or: &str| v.get(k).and_then(Value::as_str).unwrap_or(or).to_string();
                crate::overlay::set_pointer_style(PointerStyle {
                    mode: word("mode", &d.mode),
                    color: word("color", &d.color),
                    size: num("size", d.size),
                    opacity: num("opacity", d.opacity),
                    label: flag("label", d.label),
                });
            }
            Ok(json!({}))
        }
        "live/ui" if host => {
            let on = |k: &str| p.get(k).and_then(Value::as_bool).unwrap_or(false);
            crate::overlay::ui(UiState {
                visible: on("visible"),
                listening: on("listening"),
                thinking: on("thinking"),
                executing: on("executing"),
                speaking: on("speaking"),
                paused: on("paused"),
                mic_muted: on("mic_muted"),
                speaker_muted: on("speaker_muted"),
                level: p.get("level").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                transcript: text("transcript"),
                partial: on("partial"),
                assistant: text("assistant"),
                task: text("task"),
                app: text("app"),
                error: text("error"),
            });
            Ok(json!({}))
        }
        "live/task_progress" if host => {
            with(|s| {
                if let Some(t) = s.task.as_mut().filter(|t| t.id == text("task")) {
                    t.progress += 1;
                    if let Some(tok) = &t.progress_token {
                        t.client.push(&json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": tok, "progress": t.progress, "message": text("message")}}), false);
                    }
                }
            });
            Ok(json!({}))
        }
        "live/task_result" if host => match end_live_task(&text("task")) {
            Some(t) => {
                task_reply(&t, &text("text"), p.get("error").and_then(Value::as_bool).unwrap_or(false));
                Ok(json!({"delivered": true}))
            }
            None => Ok(json!({"delivered": false})),
        },
        "live/ready" if host => {
            LIVE_BLOCKED.store(with(|s| s.task.is_none()), Ordering::Relaxed);
            Ok(json!({}))
        }
        // the conversation goes on after the task: keep (or drop) the desktop's long idle time
        "live/busy" if host => {
            let on = p.get("busy").and_then(Value::as_bool).unwrap_or(false);
            let running = session::TASK.lock().unwrap().active;
            let new = with(|s| {
                set_busy(on || s.task.is_some());
                let new = on && !running && s.owner.as_deref() != Some(LIVE);
                if new {
                    s.owner = Some(LIVE.into());
                }
                new
            });
            if on {
                LIVE_BLOCKED.store(false, Ordering::Relaxed); // the user has asked for something
                LIVE_ACTED.store(false, Ordering::Relaxed);
            }
            if new {
                took(true, 0);
            }
            Ok(json!({}))
        }
        _ => Err("not allowed or unknown".into()),
    }
}

// ---------- the engine process ----------

/// `--engine`: serve every client of this Windows session until none has been there for a while.
pub fn run(registry: crate::tools::Registry) -> i32 {
    let token = crate::ipc::random_token();
    ENGINE.store(true, Ordering::Relaxed);
    with(|s| s.alone_since = Some(Instant::now()));
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().name("pipe-listen".into()).spawn(move || {
        let t = token.clone();
        let e = crate::ipc::listen(&token, move |p| serve_client(p, &t, tx.clone()));
        // another engine owns the name (two started at once): the clients use that one
        eprintln!("engine: not listening: {e:?}");
        std::process::exit(3);
    });
    let _ = std::thread::Builder::new().name("signals".into()).spawn(|| {
        for s in hooks::signals() {
            match s {
                hooks::Signal::Stop => emergency_stop("esc"),
                hooks::Signal::Emergency => emergency_stop("shortcut"),
                hooks::Signal::Panel(UiAction::Stop) => emergency_stop("button"),
                hooks::Signal::Panel(a) => {
                    let name = match a {
                        UiAction::PauseResume => "pause",
                        UiAction::ToggleMic => "mic",
                        UiAction::ToggleSpeaker => "speaker",
                        _ => "settings",
                    };
                    event("ui.action", json!({"action": name}));
                }
                hooks::Signal::VoiceKey(down) => event("voice.key", json!({"down": down})),
            }
        }
    });
    crate::overlay::on_ui_action(hooks::panel_action);
    let _ = std::thread::Builder::new().name("housekeeping".into()).spawn(housekeeping);
    crate::mcp::serve_jobs(registry, rx);
    0
}

fn housekeeping() {
    let linger = Duration::from_secs(std::env::var("CLAUDIVE_LIVE_LINGER").ok().and_then(|v| v.parse().ok()).unwrap_or(120));
    let mut beat = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let active = session::TASK.lock().unwrap().active;
        let (quit, late) = with(|s| {
            // the live host and its session stay only for the sake of the others
            if !s.clients.values().any(|c| matches!(c.role, Role::Mcp | Role::Control | Role::App)) {
                let since = *s.alone_since.get_or_insert_with(Instant::now);
                (since.elapsed() > linger + if active { Duration::from_secs(30) } else { Duration::ZERO }, None)
            } else {
                s.alone_since = None;
                (false, s.task.as_ref().filter(|t| !t.sent && t.created.elapsed() > Duration::from_secs(20)).map(|t| t.id.clone()))
            }
        });
        if quit {
            eprintln!("engine: no client for {} s, leaving", linger.as_secs());
            std::process::exit(0);
        }
        hooks::release_lost_voice_key();
        if let Some(t) = late.and_then(|id| end_live_task(&id)) {
            free_live();
            task_reply(&t, "the live assistant did not start in time; use the ordinary desktop tools for this task instead", true);
        }
        if beat.elapsed() > Duration::from_secs(30) {
            beat = Instant::now();
            // keeps the waiting session from taking a long task for a dead one
            with(|s| {
                if let Some(t) = s.task.as_mut().filter(|t| t.sent) {
                    t.progress += 1;
                    if let Some(tok) = &t.progress_token {
                        t.client.push(&json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": tok, "progress": t.progress, "message": "still working"}}), false);
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_owner_at_a_time() {
        assert!(may_take("c1", None, false));
        assert!(may_take("c1", Some("c1"), true));
        assert!(!may_take("c2", Some("c1"), true));
        assert!(may_take("c2", Some("c1"), false)); // its task is over
        assert!(!may_take("c2", Some(LIVE), true));
    }

    #[test]
    fn events_never_carry_typed_text() {
        assert_eq!(action_target("type_text", &json!({"text": "my secret"})), "");
        assert_eq!(action_target("set_value", &json!({"target": "Name", "value": "secret"})), "Name");
        assert_eq!(action_target("run_script", &json!({"script": "type_text(\"x\")"})), "");
        assert_eq!(action_target("run_actions", &json!({"actions": [1, 2]})), "2 steps");
    }

    #[test]
    fn reading_the_status_needs_no_desktop() {
        assert!(!needs_desktop("status"));
        assert!(needs_desktop("screenshot"));
        assert!(needs_desktop("finish"));
    }
}
