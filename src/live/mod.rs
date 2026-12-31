//! `claudive.exe --live-host`: the live assistant's own process. The desktop engine starts it with the first live task
//! (`live.assistant` in config.json) and it leaves by itself after a while without work.
//!
//! One thread runs the assistant; the engine, Claude, speech, the microphone and the settings file each have a small
//! thread that only reads and passes on.

mod assistant;
pub mod claude;
mod router;
mod settings;
mod voice;

use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use windows::Win32::System::SystemInformation::{GetSystemTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};

use self::assistant::{Assistant, Out};
use self::claude::{AgentEvent, Session};
use self::voice::Ear;
use crate::mcp::{read_line_limited, MAX_LINE};

enum Msg {
    /// a line of the engine; None: it has gone
    Engine(Option<Value>),
    Agent(u32, AgentEvent),
    /// a line of `--speak` or `--listen`; None: the process has gone
    Speech(Option<Value>),
    Ear(Option<Value>),
    /// the settings file has changed
    Settings,
}

/// A small rotating log (`CLAUDIVE_LIVE_LOG`): times and kinds of events, never what was said, typed or read.
fn log(m: &str) {
    let Some(file) = std::env::var_os("CLAUDIVE_LIVE_LOG").map(PathBuf::from) else { return };
    if std::fs::metadata(&file).is_ok_and(|f| f.len() > 1_000_000) {
        let mut old = file.as_os_str().to_owned();
        old.push(".1");
        let _ = std::fs::rename(&file, old);
    }
    let t = unsafe { GetSystemTime() };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
        let _ = writeln!(f, "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z {m}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds);
    }
}

/// One of our own helpers (`--speak`, `--listen`): one JSON object per line in both directions.
struct Helper {
    arg: &'static str,
    wrap: fn(Option<Value>) -> Msg,
    tx: Sender<Msg>,
    stdin: Option<ChildStdin>,
}

impl Helper {
    fn start(&mut self, exe: &Path) {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let p = Command::new(exe).arg(self.arg).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW).spawn();
        let (tx, wrap) = (self.tx.clone(), self.wrap);
        let Ok(mut p) = p else {
            let _ = tx.send(wrap(None));
            return;
        };
        self.stdin = p.stdin.take();
        let _ = std::thread::Builder::new().name("from-helper".into()).spawn(move || {
            for l in BufReader::new(p.stdout.take().unwrap()).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str(&l) {
                    let _ = tx.send(wrap(Some(v)));
                }
            }
            let _ = tx.send(wrap(None));
        });
    }

    fn write(&mut self, line: &Value) {
        if let Some(i) = self.stdin.as_mut() {
            let _ = i.write_all(format!("{line}\n").as_bytes()).and_then(|_| i.flush());
        }
    }
}

fn read_settings(file: &Path) -> Value {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let _ = unsafe { GlobalMemoryStatusEx(&mut m) };
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    settings::effective(settings::load(file), m.ullTotalPhys as f64 / (1u64 << 30) as f64, cores)
}

/// Tells when the file was written, made or removed. ponytail: a look per second; ReadDirectoryChangesW if that ever counts.
fn watch(file: PathBuf, tx: Sender<Msg>) {
    let look = move || std::fs::metadata(&file).ok().map(|m| (m.modified().ok(), m.len()));
    let _ = std::thread::Builder::new().name("settings".into()).spawn(move || {
        let mut last = look();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let seen = look();
            if seen != last {
                last = seen;
                std::thread::sleep(Duration::from_millis(300)); // until it is written to the end
                if tx.send(Msg::Settings).is_err() {
                    return;
                }
            }
        }
    });
}

/// The user's gear button: the settings file in Notepad; what is saved there counts at once.
fn open_settings(file: &Path) {
    if !file.exists() {
        let _ = settings::save(&settings::load(file), file);
    }
    let notepad = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("notepad.exe");
    let _ = Command::new(notepad).arg(file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

fn speech_config(s: &Value) -> Value {
    json!({"op": "config", "voice": s["narration"]["voice"], "rate": s["narration"]["rate"], "volume": s["narration"]["volume"]})
}

/// Runs until there is no work for a while or the engine goes. Returns the exit code.
pub fn run() -> i32 {
    if std::env::var_os("CLAUDIVE_LIVE_ENGINE").is_none() {
        eprintln!("CLAUDIVE_LIVE_ENGINE is not set: this process is started by the desktop engine");
        return 2;
    }
    let (Ok(exe), Some(claude)) = (std::env::current_exe(), claude::find()) else {
        log("Claude Code was not found");
        return 1;
    };
    // an empty folder of its own: no project is picked up by accident
    let cwd = std::env::temp_dir().join("claudive-live");
    let _ = std::fs::create_dir_all(&cwd);
    let (pipe, mut from_engine) = match crate::adapter::greet("host") {
        Ok((p, r, _)) => (p, r),
        Err(e) => {
            log(&format!("not connected: {e}"));
            return 1;
        }
    };
    let key = std::env::var_os("CLAUDIVE_LIVE_EXEC_KEY");
    for k in ["CLAUDIVE_LIVE_HOST_KEY", "CLAUDIVE_LIVE_EXEC_KEY"] {
        std::env::remove_var(k); // for nobody else we start
    }
    log("connected");

    let (tx, rx) = channel();
    let to = tx.clone();
    let _ = std::thread::Builder::new().name("from-engine".into()).spawn(move || {
        let mut line = Vec::new();
        while let Ok(Some(ok)) = read_line_limited(&mut from_engine, &mut line, MAX_LINE * 2) {
            if let Some(v) = serde_json::from_slice(&line).ok().filter(|_| ok) {
                let _ = to.send(Msg::Engine(Some(v)));
            }
        }
        let _ = to.send(Msg::Engine(None));
    });
    let file = settings::path();
    let mut settings = read_settings(&file);
    watch(file.clone(), tx.clone());
    // both processes start with the first use
    let mut speech = Helper { arg: "--speak", wrap: Msg::Speech, tx: tx.clone(), stdin: None };
    let mut ear = Helper { arg: "--listen", wrap: Msg::Ear, tx: tx.clone(), stdin: None };
    let mut session: Option<(u32, Session)> = None;
    let allow_overage = Arc::new(AtomicBool::new(settings["allowOverage"] == true));

    // unix time that never jumps
    let (t0, unix) = (Instant::now(), SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64));
    let clock = || unix + t0.elapsed().as_millis() as u64;
    let mut a = Assistant::new(settings.clone(), Some(Ear::new()), clock());
    let request = |id: u64, method: &str, params: &Value| {
        let _ = pipe.write(format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).as_bytes());
    };
    let introduce = |a: &Assistant, s: &Value| {
        let key = if a.may_listen() { settings::voice_key_code(s["pushToTalk"].as_str().unwrap_or("")) } else { 0 };
        request(0, "live/config", &json!({"idleSeconds": s["idleSeconds"], "voiceKey": key, "pointer": s["pointer"]}));
    };
    // (never so short that the first task finds nobody)
    let warm_for = |s: &Value| (s["keepWarmMinutes"].as_f64().unwrap_or(0.0) * 60_000.0).max(10_000.0) as u64;
    introduce(&a, &settings);
    a.warm();
    let mut leave = clock() + warm_for(&settings);
    let mut going = true;
    loop {
        for o in std::mem::take(&mut a.out) {
            match o {
                Out::Request { id, method, params } => request(id, method, &params),
                Out::NewAgent(n) => {
                    let to = tx.clone();
                    let on = move |e| {
                        let _ = to.send(Msg::Agent(n, e));
                    };
                    match Session::start(&claude, &settings, &exe, &cwd, key.as_deref(), allow_overage.clone(), on) {
                        Ok(s) => session = Some((n, s)),
                        Err(e) => {
                            let _ = tx.send(Msg::Agent(n, AgentEvent::End(format!("Claude Code could not be started: {e}"))));
                        }
                    }
                }
                Out::Send { agent, text, priority } => {
                    if let Some((_, s)) = session.as_ref().filter(|s| s.0 == agent) {
                        s.send(&text, priority);
                    }
                }
                Out::Interrupt(n) => {
                    if let Some((_, s)) = session.as_ref().filter(|s| s.0 == n) {
                        s.interrupt();
                    }
                }
                Out::Close(n) => {
                    session.take_if(|s| s.0 == n);
                }
                Out::Say(id, text) => {
                    if speech.stdin.is_none() {
                        speech.start(&exe);
                        speech.write(&speech_config(&settings));
                    }
                    speech.write(&json!({"op": "say", "id": id, "text": text}));
                }
                Out::Hush => speech.write(&json!({"op": "stop"})),
                Out::Ear(line) => {
                    if ear.stdin.is_none() && line["op"] == "config" {
                        ear.start(&exe);
                    }
                    ear.write(&line);
                }
                Out::Settings => open_settings(&file),
                Out::Log(m) => log(&m),
            }
        }
        if !going {
            return 0;
        }
        let next = a.due().map_or(leave, |d| d.min(leave));
        let msg = rx.recv_timeout(Duration::from_millis(next.saturating_sub(clock()))).ok();
        a.now = clock();
        match msg {
            Some(Msg::Engine(Some(m))) if m["method"] == "live/event" => {
                let e = &m["params"];
                let word = |k: &str| e[k].as_str().unwrap_or("").to_string();
                log(&format!("event {} {} {} {}", word("event"), word("phase"), word("tool"), e["ms"]));
                leave = a.now + warm_for(&settings);
                a.on_event(e);
            }
            Some(Msg::Engine(Some(m))) => {
                if let Some(id) = m["id"].as_u64() {
                    a.on_reply(id, match m.get("error") {
                        Some(e) => Err(e["message"].as_str().unwrap_or("refused").to_string()),
                        None => Ok(m["result"].clone()),
                    });
                }
            }
            Some(Msg::Engine(None)) => {
                log("the engine connection ended");
                going = false;
            }
            Some(Msg::Agent(n, e)) => {
                match &e {
                    AgentEvent::Text(_) | AgentEvent::TextEnd => {}
                    AgentEvent::Result { ok, .. } => log(&format!("claude result {ok}")),
                    e => log(&format!("claude {e:?}")),
                }
                if matches!(e, AgentEvent::Blocked(..) | AgentEvent::End(_)) {
                    session.take_if(|s| s.0 == n);
                }
                a.on_agent(n, e);
            }
            Some(Msg::Speech(Some(m))) => {
                if let (Some("end"), Some(id)) = (m["ev"].as_str(), m["id"].as_u64()) {
                    a.on_said(id);
                }
            }
            Some(Msg::Speech(None)) => {
                speech.stdin = None; // started again with the next sentence
                a.on_voice_gone();
            }
            Some(Msg::Ear(m)) => {
                if m.is_none() {
                    ear.stdin = None;
                }
                a.on_ear(m.as_ref());
            }
            Some(Msg::Settings) => {
                settings = read_settings(&file);
                allow_overage.store(settings["allowOverage"] == true, Ordering::Relaxed);
                a.configure(settings.clone());
                speech.write(&speech_config(&settings));
                introduce(&a, &settings);
                log("settings read again");
            }
            None => {}
        }
        a.tick();
        if leave <= a.now {
            going &= a.busy();
            leave = a.now + warm_for(&settings);
        }
        if !going {
            log("leaving");
            a.close();
        }
    }
}
