//! What every suite uses: a small stdio MCP client, checks, window helpers and the clipboard guard.
//!
//! Rules every test follows (a stray real-keyboard alt+F4 once closed the user's own terminal):
//!  * only windows the test created are ever closed, by their exact handle (WM_CLOSE), and only processes it started are killed;
//!  * a key press is only sent after checking that the window in front is the test's own;
//!  * finish / turn-ended is never relied on to bring the user's real terminal to the front before keyboard input.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const NO_WINDOW: u32 = 0x0800_0000;
pub const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub const CLIENT_KEY: &str = "io.modelcontextprotocol/clientInfo";
pub const MODERN: &str = "2026-07-28";

// ---------- checks ----------

static FAILS: AtomicUsize = AtomicUsize::new(0);
static DONE: AtomicUsize = AtomicUsize::new(0);

pub fn counts() -> (usize, usize) {
    (DONE.load(Ordering::Relaxed), FAILS.load(Ordering::Relaxed))
}

/// One check: a line of output, and a failed run when it does not hold. `detail` is shown on failure.
pub fn check(ok: bool, what: impl AsRef<str>, detail: impl AsRef<str>) -> bool {
    DONE.fetch_add(1, Ordering::Relaxed);
    if ok {
        println!("ok   {}", what.as_ref());
    } else {
        FAILS.fetch_add(1, Ordering::Relaxed);
        println!("FAIL {}  [{}]", what.as_ref(), cut(detail.as_ref(), 400));
    }
    ok
}

pub fn section(name: &str) {
    println!("--- {name}");
}

pub fn skip(what: &str) {
    println!("SKIP {what}");
}

/// The first `n` characters.
pub fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The last `n` characters.
pub fn tail(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    c[c.len().saturating_sub(n)..].iter().collect()
}

pub fn sleep(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds));
}

/// Asks again until there is an answer or the time is over.
pub fn wait_for<T>(seconds: f64, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= end {
            return None;
        }
        sleep(0.1);
    }
}

pub fn until(seconds: f64, mut f: impl FnMut() -> bool) -> bool {
    wait_for(seconds, || f().then_some(())).is_some()
}

// ---------- files ----------

/// The program under test: CLAUDIVE_EXE (for example the release build), else the one cargo has just built.
pub fn exe() -> PathBuf {
    std::env::var_os("CLAUDIVE_EXE").map(PathBuf::from).unwrap_or_else(|| env!("CARGO_BIN_EXE_claudive").into())
}

/// The build with the test hooks (a raised stop, a simulated touch ...). Only a debug build has them.
pub fn debug_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CLAUDIVE_DEBUG_EXE") {
        return Some(p.into());
    }
    cfg!(debug_assertions).then(|| env!("CARGO_BIN_EXE_claudive").into())
}

/// A folder of its own, removed at the end.
pub struct Temp(pub PathBuf);

impl Temp {
    pub fn new(tag: &str) -> Temp {
        static N: AtomicU64 = AtomicU64::new(0);
        // in the target folder, on the same volume, so that exe copies can be hard links
        let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let d = base.join(format!("{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&d).expect("a temporary folder");
        Temp(d)
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// `from` under another name in this folder.
    pub fn exe(&self, from: &Path, name: &str) -> PathBuf {
        let to = self.0.join(name);
        if !to.exists() {
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            if std::fs::hard_link(from, &to).is_err() {
                std::fs::copy(from, &to).expect("a copy of the program");
            }
        }
        to
    }

    /// A private copy of the server with its own config.json (and turn-ended file).
    pub fn server(&self, from: &Path, sub: &str, config: Option<Value>) -> PathBuf {
        let p = self.exe(from, &format!("{sub}/claudive.exe"));
        if let Some(c) = config {
            std::fs::write(p.with_file_name("config.json"), c.to_string()).unwrap();
        }
        p
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            sleep(0.15); // a program that has just ended still holds its file for a moment
        }
    }
}

pub fn read(p: &Path) -> String {
    std::fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

// ---------- the MCP client ----------

pub fn meta(client: &str) -> Value {
    json!({VERSION_KEY: MODERN, CLIENT_KEY: {"name": client, "version": "1"}, "io.modelcontextprotocol/clientCapabilities": {}})
}

/// What a tool call returned.
#[derive(Clone, Default, Debug)]
pub struct Reply {
    pub text: String,
    pub images: usize,
    pub err: bool,
    pub raw: Value,
}

impl Reply {
    pub fn of(m: Value) -> Reply {
        if m.get("error").is_some() {
            return Reply { text: m["error"].to_string(), images: 0, err: true, raw: m };
        }
        let content = m["result"]["content"].as_array().cloned().unwrap_or_default();
        let text = content.iter().filter(|c| c["type"] == "text").filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
        Reply { text, images: content.iter().filter(|c| c["type"] == "image").count(), err: m["result"]["isError"] == true, raw: m["result"].clone() }
    }

    pub fn has(&self, s: &str) -> bool {
        self.text.contains(s)
    }
}

type Waiting = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

/// An answer that is still to come.
pub struct Pending {
    pub id: u64,
    rx: Receiver<Value>,
}

impl Pending {
    pub fn get(&self, seconds: f64) -> Option<Value> {
        self.rx.recv_timeout(Duration::from_secs_f64(seconds)).ok()
    }

    pub fn reply(&self, seconds: f64) -> Reply {
        Reply::of(self.get(seconds).unwrap_or_else(|| json!({"error": {"message": format!("NO ANSWER within {seconds} s")}})))
    }
}

/// The server, started as an MCP client does.
pub struct Server {
    pub child: Child,
    stdin: Option<ChildStdin>,
    waiting: Waiting,
    /// everything that is not the answer to an open request
    notes: Receiver<Value>,
    pub errors: Arc<Mutex<Vec<String>>>,
    n: u64,
    /// `_meta` of every request; None: an old client after `initialize`
    pub meta: Option<Value>,
}

impl Server {
    pub fn start(exe: &Path) -> Server {
        Server::with(exe, &[], &[])
    }

    pub fn with(exe: &Path, args: &[&str], env: &[(&str, &str)]) -> Server {
        let mut c = Command::new(exe);
        c.args(args).envs(env.iter().copied());
        Server::spawn(c)
    }

    pub fn spawn(mut c: Command) -> Server {
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).creation_flags(NO_WINDOW).spawn().expect("the server starts");
        let waiting: Waiting = Default::default();
        let (tx, notes) = channel();
        let (out, w) = (child.stdout.take().unwrap(), waiting.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()) {
                let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
                let open = m.get("method").is_none().then(|| m["id"].as_u64()).flatten().and_then(|i| w.lock().unwrap().remove(&i));
                let _ = match open {
                    Some(t) => t.send(m),
                    None => tx.send(m),
                };
            }
            w.lock().unwrap().clear(); // the server has gone: nobody waits any longer
        });
        let errors: Arc<Mutex<Vec<String>>> = Default::default();
        let (err, e) = (child.stderr.take().unwrap(), errors.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(err).split(b'\n').map_while(Result::ok) {
                e.lock().unwrap().push(String::from_utf8_lossy(&line).trim().to_string());
            }
        });
        let stdin = child.stdin.take();
        Server { child, stdin, waiting, notes, errors, n: 0, meta: Some(meta("test")) }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn write(&mut self, bytes: &[u8]) {
        if let Some(i) = &mut self.stdin {
            let _ = i.write_all(bytes).and_then(|_| i.write_all(b"\n")).and_then(|_| i.flush());
        }
    }

    /// Sends a request exactly as given, without `_meta` of our own.
    pub fn raw(&mut self, method: &str, params: Value) -> Pending {
        self.n += 1;
        let (tx, rx) = channel();
        self.waiting.lock().unwrap().insert(self.n, tx);
        let line = json!({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}).to_string();
        self.write(line.as_bytes());
        Pending { id: self.n, rx }
    }

    /// A request with this client's `_meta`, plus `extra` keys in it.
    pub fn begin(&mut self, method: &str, mut params: Value, extra: Value) -> Pending {
        if let Some(mut m) = self.meta.clone() {
            for (k, v) in extra.as_object().into_iter().flatten() {
                m[k] = v.clone();
            }
            params["_meta"] = m;
        }
        self.raw(method, params)
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        self.begin(method, params, json!({})).get(60.0).unwrap_or_else(|| json!({"error": {"message": "NO ANSWER"}}))
    }

    pub fn start_call(&mut self, tool: &str, args: Value, extra: Value) -> Pending {
        self.begin("tools/call", json!({"name": tool, "arguments": args}), extra)
    }

    pub fn call(&mut self, tool: &str, args: Value) -> Reply {
        self.call_for(tool, args, 60.0)
    }

    pub fn call_for(&mut self, tool: &str, args: Value, seconds: f64) -> Reply {
        self.start_call(tool, args, json!({})).reply(seconds)
    }

    /// run_script without the final observation
    pub fn script(&mut self, script: &str) -> Reply {
        self.call_for("run_script", json!({"script": script, "observe": "none"}), 90.0)
    }

    /// run_actions with these steps, without the final observation
    pub fn steps(&mut self, actions: Value) -> Reply {
        self.call("run_actions", json!({"actions": actions, "observe": "none"}))
    }

    pub fn focus(&mut self, name: &str) -> Reply {
        self.call("focus_window", json!({"name": name, "observe": "none"}))
    }

    pub fn notify(&mut self, method: &str, params: Value) {
        self.write(json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string().as_bytes());
    }

    pub fn cancel(&mut self, id: u64) {
        self.notify("notifications/cancelled", json!({"requestId": id, "reason": "test"}));
    }

    /// The next message that is wanted; others on the way are dropped.
    pub fn note(&mut self, seconds: f64, want: impl Fn(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs_f64(seconds);
        loop {
            let m = self.notes.recv_timeout(end.saturating_duration_since(Instant::now())).ok()?;
            if want(&m) {
                return Some(m);
            }
        }
    }

    /// Everything that has come in and was no answer to an open request.
    pub fn notes(&mut self) -> Vec<Value> {
        self.notes.try_iter().collect()
    }

    /// The old handshake, as clients before 2026-07-28 do it.
    pub fn legacy(&mut self, version: &str, client: Option<&str>) -> Value {
        self.meta = None;
        let mut p = json!({"protocolVersion": version, "capabilities": {}});
        if let Some(c) = client {
            p["clientInfo"] = json!({"name": c, "version": "9.9"});
        }
        let r = self.request("initialize", p);
        self.notify("notifications/initialized", json!({}));
        r["result"].clone()
    }

    pub fn log(&self) -> Vec<String> {
        self.errors.lock().unwrap().clone()
    }

    /// Ends it the hard way, as a crash does.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Closes its stdin, as a client that leaves does.
    pub fn close(&mut self) {
        self.stdin = None;
        if !until(5.0, || !matches!(self.child.try_wait(), Ok(None))) {
            self.kill();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.close();
    }
}

/// Runs a program to its end: exit code, stdout, stderr. Killed after `seconds`.
pub fn run(exe: &Path, args: &[&str], env: &[(&str, &str)], seconds: f64) -> (i32, String, String) {
    let mut c = Command::new(exe);
    c.args(args).envs(env.iter().copied()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).creation_flags(NO_WINDOW);
    let mut p = c.spawn().expect("the program starts");
    let (mut o, mut e) = (p.stdout.take().unwrap(), p.stderr.take().unwrap());
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = e.read_to_end(&mut b);
        b
    });
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = o.read_to_end(&mut b);
        b
    });
    if !until(seconds, || !matches!(p.try_wait(), Ok(None))) {
        let _ = p.kill();
    }
    let code = p.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
    (code, text(out.join().unwrap_or_default()), text(reader.join().unwrap_or_default()))
}

// ---------- windows ----------

pub type Hwnd = isize;

pub fn h(w: Hwnd) -> HWND {
    HWND(w as *mut _)
}

pub fn fg() -> Hwnd {
    unsafe { GetForegroundWindow() }.0 as isize
}

pub fn title_of(w: Hwnd) -> String {
    let mut b = [0u16; 512];
    let n = unsafe { GetWindowTextW(h(w), &mut b) };
    String::from_utf16_lossy(&b[..n as usize])
}

pub fn fg_title() -> String {
    title_of(fg())
}

pub fn class_of(w: Hwnd) -> String {
    let mut b = [0u16; 256];
    let n = unsafe { GetClassNameW(h(w), &mut b) };
    String::from_utf16_lossy(&b[..n as usize])
}

pub fn pid_of(w: Hwnd) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h(w), Some(&mut pid)) };
    pid
}

/// The exe name (lower case) of a window's process.
pub fn exe_of(w: Hwnd) -> String {
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid_of(w)) else { return String::new() };
        let mut b = [0u16; 1024];
        let mut n = b.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        if !ok {
            return String::new();
        }
        String::from_utf16_lossy(&b[..n as usize]).rsplit('\\').next().unwrap_or("").to_lowercase()
    }
}

pub fn is_window(w: Hwnd) -> bool {
    w != 0 && unsafe { IsWindow(Some(h(w))) }.as_bool()
}

unsafe extern "system" fn collect(w: HWND, lp: LPARAM) -> BOOL {
    (*(lp.0 as *mut Vec<Hwnd>)).push(w.0 as isize);
    BOOL(1)
}

pub fn all_windows() -> Vec<Hwnd> {
    let mut v: Vec<Hwnd> = Vec::new();
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut v as *mut _ as isize)) };
    v
}

pub fn children(w: Hwnd) -> Vec<Hwnd> {
    let mut v: Vec<Hwnd> = Vec::new();
    let _ = unsafe { EnumChildWindows(Some(h(w)), Some(collect), LPARAM(&mut v as *mut _ as isize)) };
    v
}

/// Visible top-level windows with a title.
pub fn titled_windows() -> Vec<Hwnd> {
    all_windows().into_iter().filter(|w| unsafe { IsWindowVisible(h(*w)) }.as_bool() && !title_of(*w).is_empty()).collect()
}

pub fn windows_of_exe(exe: &str) -> Vec<Hwnd> {
    let mut v: Vec<Hwnd> = titled_windows().into_iter().filter(|w| title_of(*w) != "PopupHost" && exe_of(*w) == exe).collect();
    v.sort();
    v
}

pub fn find(title: &str) -> Option<Hwnd> {
    unsafe { FindWindowW(PCWSTR::null(), &HSTRING::from(title)) }.ok().map(|w| w.0 as isize).filter(|w| *w != 0)
}

pub fn rect_of(w: Hwnd) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(h(w), &mut r) };
    r
}

/// WM_CLOSE to one exact window (never a key press).
pub fn post_close(w: Hwnd) {
    let _ = unsafe { PostMessageW(Some(h(w)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

/// A lone F24 tap: injected input that means nothing to any program (it also lifts the foreground lock; Alt would open a menu).
pub fn tap_f24() {
    unsafe {
        keybd_event(0x87, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(0x87, 0, KEYEVENTF_KEYUP, 0);
    }
}

pub fn activate(w: Hwnd) -> bool {
    for _ in 0..8 {
        if fg() == w {
            return true;
        }
        tap_f24();
        unsafe {
            let _ = ShowWindow(h(w), SW_RESTORE);
            let _ = SetForegroundWindow(h(w));
        }
        sleep(0.3);
    }
    fg() == w
}

/// Ends the suite unless the window in front is the expected one: no key goes anywhere else.
pub fn require_fg(w: Hwnd) {
    let cur = fg();
    assert!(cur == w && w != 0, "ABORT: in front is {:?} (#{cur}), not the test's window #{w}; refusing to send keys", title_of(cur));
}

pub fn press(s: &mut Server, keys: &[&str], w: Hwnd) -> Reply {
    require_fg(w);
    s.call("press_keys", json!({"keys": keys, "observe": "none"}))
}

pub fn send(w: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    unsafe { SendMessageW(h(w), msg, Some(WPARAM(wp)), Some(LPARAM(lp))) }.0
}

/// A window message as another program posts it.
pub fn post(w: Hwnd, msg: u32, wp: usize) {
    let _ = unsafe { PostMessageW(Some(h(w)), msg, WPARAM(wp), LPARAM(0)) };
}

pub fn window_text(w: Hwnd) -> String {
    let mut b = vec![0u16; 8192];
    let n = send(w, 0x0D, b.len(), b.as_mut_ptr() as isize); // WM_GETTEXT
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

pub fn set_text_of(w: Hwnd, text: &str) {
    let t: Vec<u16> = text.encode_utf16().chain([0]).collect();
    send(w, 0x0C, 0, t.as_ptr() as isize);
}

/// Keys as a program injects them (SendInput).
pub fn type_injected(text: &str) {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    for c in text.encode_utf16() {
        for up in [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP] {
            let i = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wScan: c, dwFlags: KEYEVENTF_UNICODE | up, ..Default::default() } } };
            unsafe { SendInput(&[i], std::mem::size_of::<INPUT>() as i32) };
        }
    }
}

/// Runs `f` and gives the user their clipboard back.
pub fn clip_guarded(f: impl FnOnce()) {
    let _user = ClipGuard::new();
    f();
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

pub fn set_cursor(x: i32, y: i32) {
    let _ = unsafe { SetCursorPos(x, y) };
}

/// (pointer showing, where)
pub fn cursor_info() -> (bool, (i32, i32)) {
    let mut c = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetCursorInfo(&mut c) };
    (c.flags.0 & 1 == 1, (c.ptScreenPos.x, c.ptScreenPos.y))
}

// ---------- processes ----------

/// (process, parent, exe name) of everything that runs.
pub fn processes() -> Vec<(u32, u32, String)> {
    let mut v = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return v };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            v.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase()));
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    v
}

/// Ends one exact process; only ever used on processes a test started.
pub fn terminate(pid: u32) {
    unsafe {
        if let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(p, 9);
            let _ = CloseHandle(p);
        }
    }
}

// ---------- the test's own windows (window.rs draws them) ----------

/// A window of this program started again as `--window <kind> <args>`, under any exe name.
pub struct Window {
    child: Child,
    pub hwnd: Hwnd,
    pub title: String,
}

impl Window {
    pub fn open(kind: &str, title: &str, args: &[&str]) -> Window {
        Window::from(&std::env::current_exe().unwrap(), kind, title, args, &[])
    }

    pub fn from(exe: &Path, kind: &str, title: &str, args: &[&str], env: &[(&str, &str)]) -> Window {
        let child = Command::new(exe).args(["--window", kind, title]).args(args).envs(env.iter().copied()).stdin(Stdio::null()).creation_flags(NO_WINDOW).spawn().expect("the test window starts");
        let mut w = Window { child, hwnd: 0, title: title.into() };
        w.hwnd = wait_for(20.0, || find(title)).unwrap_or_else(|| panic!("window {title:?} did not appear"));
        sleep(0.4); // painted, and known to UI Automation
        w
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Its handle as tools take it.
    pub fn id(&self) -> String {
        format!("#{}", self.hwnd)
    }

    pub fn front(&self) -> bool {
        activate(self.hwnd)
    }

    pub fn is_front(&self) -> bool {
        fg() == self.hwnd
    }

    pub fn title_now(&self) -> String {
        title_of(self.hwnd)
    }

    pub fn rect(&self) -> RECT {
        rect_of(self.hwnd)
    }

    pub fn edit(&self) -> Hwnd {
        children(self.hwnd).into_iter().find(|c| class_of(*c).eq_ignore_ascii_case("edit")).unwrap_or(0)
    }

    pub fn text(&self) -> String {
        let e = self.edit();
        let n = send(e, WM_GETTEXTLENGTH, 0, 0) as usize;
        let mut b = vec![0u16; n + 2];
        let got = send(e, WM_GETTEXT, n + 1, b.as_mut_ptr() as isize) as usize;
        String::from_utf16_lossy(&b[..got])
    }

    /// The text of a window of the kind password, which tells it itself.
    pub fn password(&self) -> String {
        let c: Vec<u16> = (0..).map(|i| send(self.hwnd, WM_APP, i, 0) as u16).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&c)
    }

    pub fn set_text(&self, text: &str) {
        let t = HSTRING::from(text);
        send(self.edit(), WM_SETTEXT, 0, t.as_ptr() as isize);
    }

    pub fn close(&mut self) {
        post_close(self.hwnd);
        if !until(4.0, || !matches!(self.child.try_wait(), Ok(None))) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.close();
    }
}

// ---------- Notepad ----------

/// Notepad windows that exist before the test starts are the user's and are never touched.
pub struct Notepad {
    before: Vec<Hwnd>,
}

impl Notepad {
    pub fn new() -> Notepad {
        let before = windows_of_exe("notepad.exe");
        // Windows 11 Notepad reopens the tabs of the last session with its first window: a "new" window would then hold the
        // user's own tabs, and the tests type into it and empty it
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(r"Packages\Microsoft.WindowsNotepad_8wekyb3d8bbwe\LocalState\TabState");
        let restores = std::fs::read_dir(dir).map(|d| d.flatten().any(|f| { let n = f.file_name().to_string_lossy().into_owned(); n.ends_with(".bin") && n.matches('.').count() == 1 })).unwrap_or(false);
        assert!(
            !(before.is_empty() && restores),
            "NOT RUN: Notepad would reopen the user's own tabs in the test's window. Close those tabs, or switch off 'Continue previous session' in Notepad's settings, then run this again"
        );
        Notepad { before }
    }

    pub fn mine(&self) -> Option<Hwnd> {
        windows_of_exe("notepad.exe").into_iter().find(|w| !self.before.contains(w))
    }

    /// Opens Notepad through the server and returns the new window.
    pub fn open(&self, s: &mut Server) -> Hwnd {
        let r = s.call("open_app", json!({"name": "Notepad", "observe": "none"}));
        assert!(!r.err, "{}", r.text);
        let w = wait_for(8.0, || self.mine()).expect("a new Notepad window");
        sleep(1.0);
        w
    }

    /// Empties and closes the windows this test opened: handle-checked keys, then WM_CLOSE, then "Don't save".
    pub fn close(&self, s: &mut Server) -> bool {
        for _ in 0..8 {
            let Some(w) = self.mine() else { return true };
            s.focus(&format!("#{w}"));
            sleep(0.5);
            if fg() == w {
                press(s, &["ctrl+a"], w);
                press(s, &["delete"], w);
                sleep(3.0); // Notepad saves its tab state a moment after an edit; close only once the emptied state is stored
            }
            post_close(w);
            sleep(1.2);
            if is_window(w) && fg() == w {
                s.call("click_element", json!({"target": "Don't save", "observe": "none"}));
                sleep(1.0);
            }
        }
        self.mine().is_none()
    }
}

// ---------- the clipboard ----------

/// (format, bytes) of every format that is plain memory. Bitmaps, metafiles and GDI objects cannot be saved this way.
pub type Clip = Vec<(u32, Vec<u8>)>;

fn open_clip() -> bool {
    until(5.0, || unsafe { OpenClipboard(None) }.is_ok())
}

pub fn clip_read() -> Clip {
    assert!(open_clip(), "cannot open the clipboard");
    let mut v = Vec::new();
    unsafe {
        let mut f = EnumClipboardFormats(0);
        while f != 0 {
            if ![2, 3, 9, 14, 0x82, 0x83, 0x8E].contains(&f) && !(0x200..=0x3FF).contains(&f) {
                if let Ok(d) = GetClipboardData(f) {
                    let g = HGLOBAL(d.0);
                    let p = GlobalLock(g);
                    if !p.is_null() {
                        v.push((f, std::slice::from_raw_parts(p as *const u8, GlobalSize(g)).to_vec()));
                        let _ = GlobalUnlock(g);
                    }
                }
            }
            f = EnumClipboardFormats(f);
        }
        let _ = CloseClipboard();
    }
    v.sort();
    v
}

pub fn clip_write(items: &Clip) {
    assert!(open_clip(), "cannot open the clipboard");
    unsafe {
        let _ = EmptyClipboard();
        for (f, data) in items {
            let Ok(g) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len().max(1)) else { continue };
            let p = GlobalLock(g);
            std::ptr::copy_nonoverlapping(data.as_ptr(), p as *mut u8, data.len());
            let _ = GlobalUnlock(g);
            if SetClipboardData(*f, Some(HANDLE(g.0))).is_err() {
                let _ = GlobalFree(Some(g));
            }
        }
        let _ = CloseClipboard();
    }
}

pub fn clip_put(text: &str, private: bool) {
    let bytes = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let mut items = vec![(13, bytes)];
    if private {
        items.push((unsafe { RegisterClipboardFormatW(&HSTRING::from("ExcludeClipboardContentFromMonitorProcessing")) }, vec![1, 0, 0, 0]));
    }
    clip_write(&items);
}

pub fn clip_text() -> String {
    let c = clip_read();
    let Some((_, b)) = c.iter().find(|(f, _)| *f == 13) else { return String::new() };
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    String::from_utf16_lossy(&w)
}

pub fn clip_seq() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// The user's clipboard, put back when this goes out of scope (also when a test fails).
pub struct ClipGuard(Clip);

impl ClipGuard {
    pub fn new() -> ClipGuard {
        ClipGuard(clip_read())
    }
}

impl Drop for ClipGuard {
    fn drop(&mut self) {
        if clip_read() != self.0 {
            clip_write(&self.0);
            // Windows adds formats of its own to a text (CF_TEXT, CF_LOCALE ...), so what was there has to be there again
            let now = clip_read();
            check(self.0.iter().all(|i| now.contains(i)), "the user's clipboard is as it was before", "");
        }
    }
}
