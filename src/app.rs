//! `claudive.exe app`: ClauDive as a program of its own. An icon in the tray and a small box where the user types a task,
//! reads the result and answers questions. The work itself is done by the shared engine and its live assistant.
//!
//! What is sent from here counts as the user's word (it lifts a stop), so the box takes only a real keyboard and mouse:
//! input made by software is ignored, and so is text another program puts into the field. The engine refuses to use any
//! window of this exe besides.

use std::cell::{Cell, RefCell};
use std::io::{self, BufReader};
use std::sync::Arc;

use serde_json::{json, Value};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, GetDC, InvalidateRect, ReleaseDC, SelectObject, SetBkColor, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX, DT_WORDBREAK, HBRUSH, HDC, HFONT, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT,
};
use windows::Win32::System::Console::GetConsoleWindow;
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};
use windows::Win32::UI::Controls::{SetWindowTheme, DRAWITEMSTRUCT, EM_LIMITTEXT, EM_REPLACESEL, EM_SETSEL, ODS_FOCUS, ODS_SELECTED, ShowScrollBar};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, RegisterHotKey, SetFocus, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT};
use windows::Win32::UI::Input::{GetCurrentInputMessageSource, IMO_HARDWARE, INPUT_MESSAGE_SOURCE};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ipc::{Pipe, Reader};
use crate::overlay::{self, color, rgb, Font, STOP_COLOR};
use crate::sync::Mutex;

const WM_NEWS: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_OPEN: u32 = WM_APP + 3;

const SEND: i32 = 1; // IDOK
const CLOSE: i32 = 2; // IDCANCEL
const STOP: i32 = 10;
const GO_ON: i32 = 11;
const BODY: i32 = 20;
const INPUT: i32 = 21;
const OPEN: usize = 30;
const AUTOSTART: usize = 31;
const QUIT: usize = 32;

const BACK: &str = "#17181b";
const FIELD: &str = "#26272c";
const HOTKEY: &str = "Ctrl+Alt+D";

// DIPs
const WIDTH: f32 = 440.0;
const PAD: f32 = 16.0;
const FIELD_H: f32 = 72.0;
const BTN: f32 = 30.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Idle,
    Working,
    Ask,
    Done,
}

/// The windows and what they are drawn with.
#[derive(Clone, Copy)]
struct Ui {
    wnd: HWND,
    title: HWND,
    body: HWND,
    input: HWND,
    hint: HWND,
    buttons: [(i32, HWND); 4],
    back: HBRUSH,
    field: HBRUSH,
}

thread_local! {
    static UI: Cell<Option<Ui>> = const { Cell::new(None) };
    static FONTS: Cell<[HFONT; 3]> = const { Cell::new([HFONT(std::ptr::null_mut()); 3]) };
    static PHASE: Cell<Phase> = const { Cell::new(Phase::Idle) };
    /// the message being handled comes from a real keyboard or mouse
    static HARDWARE: Cell<bool> = const { Cell::new(false) };
    static TASK: RefCell<String> = const { RefCell::new(String::new()) };
    /// the question that waits for an answer, and the task's id
    static OPEN_QUESTION: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

// ---------- the task (its own thread waits for the answer) ----------

/// The connection of the running task; it stays open while a question is.
static PIPE: Mutex<Option<Arc<Pipe>>> = Mutex::new(None);
static READER: Mutex<Option<BufReader<Reader>>> = Mutex::new(None);
static NEWS: Mutex<Vec<News>> = Mutex::new(Vec::new());

#[derive(Debug, PartialEq)]
enum News {
    Result { text: String, error: bool },
    Question { text: String, id: String },
    /// the task never reached the engine
    NotSent(String),
}

fn meta() -> Value {
    json!({"io.modelcontextprotocol/protocolVersion": crate::mcp::PROTOCOL, "io.modelcontextprotocol/clientInfo": {"name": "claudive-app", "version": env!("CARGO_PKG_VERSION")}, "io.modelcontextprotocol/clientCapabilities": {}})
}

fn write(pipe: &Pipe, id: u64, method: &str, params: Value) -> io::Result<()> {
    pipe.write(format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).as_bytes())
}

fn hang_up() {
    READER.lock().unwrap().take();
    if let Some(p) = PIPE.lock().unwrap().take() {
        p.abort();
    }
}

/// Hands the task to the engine and waits until it is done, stopped, or needs an answer.
fn run_task(arguments: Value) -> News {
    let answer = !arguments["reply_to"].is_null();
    let known = PIPE.lock().unwrap().clone().zip(READER.lock().unwrap().take());
    let (pipe, mut reader) = match known {
        Some(x) => x,
        None if answer => return News::NotSent("The assistant has gone in the meantime. Please give the task again.".into()),
        None => match crate::adapter::open("app") {
            Ok((p, r, _)) => {
                *PIPE.lock().unwrap() = Some(p.clone());
                (p, r)
            }
            Err(e) => return News::NotSent(format!("The desktop engine could not be started: {e}")),
        },
    };
    const ID: u64 = 1;
    if let Err(e) = write(&pipe, ID, "tools/call", json!({"name": "live_task", "arguments": arguments, "_meta": meta()})) {
        hang_up();
        return News::NotSent(format!("The task did not reach the desktop engine: {e}"));
    }
    let mut line = Vec::new();
    while let Ok(Some(ok)) = crate::mcp::read_line_limited(&mut reader, &mut line, crate::mcp::MAX_LINE) {
        let v: Value = serde_json::from_slice(&line).ok().filter(|_| ok).unwrap_or(Value::Null);
        if v["id"] != json!(ID) || !v["method"].is_null() {
            continue;
        }
        let news = match v.get("error") {
            Some(e) => News::Result { text: e["message"].as_str().unwrap_or("refused").into(), error: true },
            None => understand(v["result"]["content"][0]["text"].as_str().unwrap_or(""), v["result"]["isError"] == true),
        };
        if matches!(news, News::Question { .. }) {
            *READER.lock().unwrap() = Some(reader);
        } else {
            hang_up();
        }
        return news;
    }
    hang_up();
    News::Result { text: "The desktop engine ended while it was working. The task may be partly done: look at the screen.".into(), error: true }
}

/// The result is worded for a Claude Code session; here the user reads it.
fn understand(text: &str, error: bool) -> News {
    if let Some((_, rest)) = text.split_once("NEEDS AN ANSWER: ") {
        if let Some((q, how)) = rest.rsplit_once("\nThe task is not finished.") {
            let id = how.split_once("reply_to \"").and_then(|(_, r)| r.split_once('"')).map(|(id, _)| id.to_string()).unwrap_or_default();
            return News::Question { text: q.trim().into(), id };
        }
    }
    let mut t = text.to_string();
    for (theirs, ours) in [
        ("The user stopped the task before it began.", "Stopped before it began."),
        ("The user stopped the task.", "Stopped."),
        (" Do not go on until the user says so.", ""),
        (" Check the screen, then go on with the ordinary desktop tools or tell the user.", " Please check the screen."),
        ("; use the ordinary desktop tools for this task instead", ""),
    ] {
        t = t.replace(theirs, ours);
    }
    News::Result { text: t.trim().into(), error }
}

fn start(objective: String, reply_to: Option<(String, String)>) {
    let mut a = json!({"objective": objective});
    if let Some((question, id)) = reply_to {
        let task = TASK.with_borrow(|t| t.clone());
        a["reply_to"] = json!(id);
        a["context"] = json!(format!("The task was: {task}\nYour question was: {question}"));
    } else {
        TASK.set(objective);
    }
    let wnd = UI.get().map_or(0, |u| u.wnd.0 as isize);
    std::thread::spawn(move || {
        let news = run_task(a);
        NEWS.lock().unwrap().push(news);
        let _ = unsafe { PostMessageW(Some(crate::win::hwnd_from(wnd)), WM_NEWS, WPARAM(0), LPARAM(0)) };
    });
}

/// Something for the running task. False: there is none.
fn tell(method: &str, params: Value) -> bool {
    PIPE.lock().unwrap().as_ref().is_some_and(|p| write(p, 2, method, params).is_ok())
}

// ---------- only the user's own hand ----------

/// Does the message being handled come from a device? What a program sends, posts or injects does not.
fn from_device() -> bool {
    // debug builds only: the tests can't press real keys
    #[cfg(debug_assertions)]
    if std::env::var_os("CLAUDIVE_TEST_HARDWARE").is_some() {
        return true;
    }
    let mut src = INPUT_MESSAGE_SOURCE::default();
    unsafe { GetCurrentInputMessageSource(&mut src) }.is_ok() && src.originId == IMO_HARDWARE
}

/// Another program sent this message directly.
fn sent_by_others() -> bool {
    unsafe { InSendMessageEx(None) != 0 }
}

fn by_hand() -> bool {
    HARDWARE.get() && !sent_by_others()
}

fn refuse_input() {
    if let Some(u) = UI.get() {
        text(u.hint, "Only your own keyboard and mouse count here");
    }
}

// ---------- the window ----------

fn scale(u: &Ui) -> f32 {
    unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(u.wnd) as f32 / 96.0 }
}

fn text(h: HWND, t: &str) {
    let _ = unsafe { SetWindowTextW(h, &HSTRING::from(t.replace("\r\n", "\n").replace('\n', "\r\n"))) };
}

fn text_of(h: HWND) -> String {
    let mut b = vec![0u16; unsafe { GetWindowTextLengthW(h) } as usize + 1];
    let n = unsafe { GetWindowTextW(h, &mut b) } as usize;
    String::from_utf16_lossy(&b[..n]).replace("\r\n", "\n")
}

fn set_fonts(u: &Ui) {
    let s = scale(u);
    let font = |size: f32, weight: i32| unsafe {
        CreateFontW(-(size * s).round() as i32, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"))
    };
    let new = [font(15.0, 600), font(13.5, 400), font(11.5, 400)];
    for (h, f) in [(u.title, new[0]), (u.body, new[1]), (u.input, new[1]), (u.hint, new[2])] {
        unsafe { SendMessageW(h, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1))) };
    }
    for old in FONTS.replace(new) {
        let _ = unsafe { DeleteObject(old.into()) };
    }
}

/// How high (DIPs) the text is at the body's width.
fn height_of(u: &Ui, t: &str, s: f32) -> f32 {
    if t.is_empty() {
        return 0.0;
    }
    let mut r = RECT { right: ((WIDTH - 2.0 * PAD - 18.0) * s) as i32, ..Default::default() };
    let mut wide: Vec<u16> = t.replace('\n', "\r\n").encode_utf16().collect();
    unsafe {
        let dc = GetDC(Some(u.body));
        let old = SelectObject(dc, FONTS.get()[1].into());
        DrawTextW(dc, &mut wide, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
        SelectObject(dc, old);
        ReleaseDC(Some(u.body), dc);
    }
    r.bottom as f32 / s
}

fn field_top(u: &Ui) -> f32 {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(u.input, &mut r) };
    let mut p = POINT { x: r.left, y: r.top };
    let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(u.wnd, &mut p) };
    p.y as f32 / scale(u) - 9.0
}

/// Puts everything in its place, at the bottom right of the monitor the pointer is on.
fn arrange(u: &Ui) {
    let (mx, my) = crate::input::cursor_pos();
    let area = overlay::work_area(mx, my);
    let s = overlay::scale_at(mx, my);
    if (s - scale(u)).abs() > 0.01 {
        // on that monitor first: only then does the window have its scale
        let _ = unsafe { SetWindowPos(u.wnd, None, area.left, area.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }
    set_fonts(u);
    let px = |v: f32| (v * s).round() as i32;
    let put = |h: HWND, x: f32, y: f32, w: f32, hh: f32, on: bool| unsafe {
        let _ = SetWindowPos(h, None, px(x), px(y), px(w), px(hh), SWP_NOZORDER | SWP_NOACTIVATE | if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
    };
    let phase = PHASE.get();
    let inner = WIDTH - 2.0 * PAD;
    put(u.title, PAD, 13.0, inner - 40.0, 24.0, true);
    let full = height_of(u, &text_of(u.body), s);
    let most = ((area.height as f32 / s) - 220.0).clamp(60.0, 240.0);
    let body = full.min(most);
    put(u.body, PAD, 44.0, inner, body + 2.0, body > 0.0);
    let _ = unsafe { ShowScrollBar(u.body, SB_VERT, full > most) };
    let mut y = 44.0 + if body > 0.0 { body + 14.0 } else { 0.0 };
    put(u.input, PAD + 11.0, y + 9.0, inner - 22.0, FIELD_H - 18.0, true);
    y += FIELD_H + 12.0;
    let mut right = WIDTH - PAD;
    for (id, h) in u.buttons {
        let (w, on) = match id {
            CLOSE => {
                put(h, WIDTH - 10.0 - BTN, 10.0, BTN, BTN, true);
                continue;
            }
            SEND => (66.0, true),
            GO_ON => (74.0, phase == Phase::Working),
            _ => (66.0, phase == Phase::Working),
        };
        if on {
            right -= w;
        }
        put(h, right, y, w, BTN, on);
        if on {
            right -= 8.0;
        }
    }
    put(u.hint, PAD, y + 7.0, right - PAD - 4.0, 18.0, true);
    let (w, h) = (px(WIDTH), px(y + BTN + PAD));
    let gap = px(12.0);
    unsafe {
        let _ = SetWindowPos(u.wnd, Some(HWND_TOPMOST), area.right() - w - gap, area.bottom() - h - gap, w, h, SWP_NOACTIVATE);
        let _ = InvalidateRect(Some(u.wnd), None, true);
    }
}

fn enter(u: &Ui, phase: Phase, title: &str, body: &str) {
    PHASE.set(phase);
    text(u.title, title);
    text(u.body, body);
    text(u.hint, match phase {
        Phase::Working => "Add or correct something",
        _ => "Enter sends, Shift+Enter: new line",
    });
}

/// `take`: with the keyboard (the user asked for the box), otherwise only on top of the others.
fn show(u: &Ui, take: bool) {
    arrange(u);
    unsafe {
        let _ = ShowWindow(u.wnd, if take { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if take {
            let _ = SetForegroundWindow(u.wnd);
            let _ = SetFocus(Some(u.input));
        }
    }
}

fn hide(u: &Ui) {
    let _ = unsafe { ShowWindow(u.wnd, SW_HIDE) };
}

/// The user opens the box (tray, shortcut, or starting the program again).
fn open(u: &Ui) {
    if PHASE.get() == Phase::Done && !unsafe { IsWindowVisible(u.wnd) }.as_bool() {
        enter(u, Phase::Idle, "What should I do?", "");
    }
    show(u, true);
}

fn send(u: &Ui) {
    let t = text_of(u.input).trim().to_string();
    if t.is_empty() {
        return text(u.hint, "Type what I should do first");
    }
    if PHASE.get() == Phase::Working {
        if !tell("live/say", json!({"text": t})) {
            return text(u.hint, "This task has just ended");
        }
    } else {
        start(t, OPEN_QUESTION.take());
        let task = TASK.with_borrow(|t| t.clone());
        enter(u, Phase::Working, "Working on it", &task);
    }
    text(u.input, "");
    hide(u);
}

fn command(u: &Ui, id: i32) {
    match id {
        SEND => send(u),
        CLOSE => hide(u),
        STOP => {
            tell("live/stop", json!({}));
            hide(u);
        }
        GO_ON => {
            tell("live/say", json!({"text": "continue"}));
            hide(u);
        }
        _ => {}
    }
}

fn news(u: &Ui) {
    for n in std::mem::take(&mut *NEWS.lock().unwrap()) {
        match n {
            News::Result { text, error } => {
                let title = if error { "That did not work" } else if text.starts_with("Stopped") { "Stopped" } else { "Done" };
                enter(u, Phase::Done, title, &text);
            }
            News::Question { text, id } => {
                enter(u, Phase::Ask, "I need your answer", &text);
                OPEN_QUESTION.set(Some((text, id)));
            }
            News::NotSent(why) => {
                enter(u, Phase::Done, "That did not work", &why);
                if text_of(u.input).is_empty() {
                    text(u.input, &TASK.with_borrow(|t| t.clone())); // nothing has to be typed again
                }
            }
        }
        // the user may be typing somewhere else: the box comes up, the keyboard stays where it is
        show(u, false);
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(u) = UI.get().filter(|u| u.wnd == h) else { return DefWindowProcW(h, m, wp, lp) };
    match m {
        WM_OPEN | WM_HOTKEY => open(&u),
        WM_NEWS => news(&u),
        WM_TRAY => match lp.0 as u32 {
            WM_LBUTTONUP => open(&u),
            WM_RBUTTONUP => menu(&u),
            _ => {}
        },
        WM_COMMAND if (wp.0 >> 16) as u32 == BN_CLICKED => {
            if by_hand() {
                command(&u, (wp.0 & 0xffff) as i32);
            } else {
                refuse_input();
            }
        }
        // the field's border shows where the keyboard is
        WM_COMMAND if (wp.0 & 0xffff) as i32 == INPUT && matches!((wp.0 >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) => {
            let _ = InvalidateRect(Some(h), None, false);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let (dc, of) = (HDC(wp.0 as *mut _), HWND(lp.0 as *mut _));
            let field = of == u.input;
            let cr = |hex: &str| {
                let (r, g, b) = rgb(hex);
                COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
            };
            SetBkColor(dc, cr(if field { FIELD } else { BACK }));
            SetTextColor(dc, cr(if of == u.hint { "#a6a7ad" } else { "#ededee" }));
            return LRESULT(if field { u.field.0 } else { u.back.0 } as isize);
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            let top = field_top(&u);
            let focused = GetFocus() == u.input;
            overlay::paint_dc(dc, r, scale(&u), BACK, |p| {
                p.fill_round(PAD, top, WIDTH - 2.0 * PAD, FIELD_H, 10.0, color(FIELD, 1.0));
                let edge = if focused { color(&overlay::accent(), 1.0) } else { color("#ffffff", 0.22) };
                p.stroke_round(PAD + 0.75, top + 0.75, WIDTH - 2.0 * PAD - 1.5, FIELD_H - 1.5, 9.5, 1.5, edge);
            });
            let _ = EndPaint(h, &ps);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_DRAWITEM => button(&*(lp.0 as *const DRAWITEMSTRUCT)),
        WM_DPICHANGED | WM_DISPLAYCHANGE if IsWindowVisible(h).as_bool() => arrange(&u),
        WM_CLOSE => hide(&u),
        // the tray was built anew (Explorer restarted)
        _ if m == tray_again() => tray(&u, true),
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(0)
}

fn button(d: &DRAWITEMSTRUCT) {
    let s = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(d.hwndItem) as f32 / 96.0 };
    let (w, h) = ((d.rcItem.right - d.rcItem.left) as f32 / s, (d.rcItem.bottom - d.rcItem.top) as f32 / s);
    let (down, focus) = (d.itemState.0 & ODS_SELECTED.0 != 0, d.itemState.0 & ODS_FOCUS.0 != 0);
    let id = d.CtlID as i32;
    overlay::paint_dc(d.hDC, d.rcItem, s, BACK, |p| {
        let fill = match id {
            SEND => color(&overlay::accent(), if down { 0.75 } else { 1.0 }),
            STOP => color(if down { "#b8383c" } else { STOP_COLOR }, 1.0),
            _ => color("#ffffff", if down { 0.2 } else { 0.08 }),
        };
        p.fill_round(2.0, 2.0, w - 4.0, h - 4.0, (h - 4.0) / 2.0, fill);
        if focus {
            p.stroke_round(0.75, 0.75, w - 1.5, h - 1.5, (h - 1.5) / 2.0, 1.5, color("#ffffff", 0.95));
        }
        let ink = color("#ffffff", 0.95);
        if id == CLOSE {
            let (x, y) = (w / 2.0, h / 2.0);
            p.line((x - 4.5, y - 4.5), (x + 4.5, y + 4.5), 1.5, ink);
            p.line((x - 4.5, y + 4.5), (x + 4.5, y - 4.5), 1.5, ink);
        } else {
            p.text(&text_of(d.hwndItem), Font(13.5, true), 0.0, 0.0, w, h - 1.0, ink, true);
        }
    });
}

/// The two text fields and the buttons: nothing but the user's hand changes or presses them.
unsafe extern "system" fn guard(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    let Some(u) = UI.get() else { return DefSubclassProc(h, m, wp, lp) };
    let input = matches!(m, WM_KEYDOWN | WM_KEYUP | WM_CHAR | WM_UNICHAR | WM_IME_CHAR | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP);
    if input && !by_hand() {
        if m != WM_KEYUP {
            refuse_input();
        }
        return LRESULT(0);
    }
    if matches!(m, WM_SETTEXT | EM_REPLACESEL | WM_PASTE | WM_CUT | WM_CLEAR | WM_UNDO | WM_COMMAND | BM_CLICK | BM_SETSTATE) && sent_by_others() {
        refuse_input();
        return LRESULT(0);
    }
    let field = h == u.input || h == u.body;
    let shift = GetKeyState(0x10) < 0;
    match (m, wp.0 as u32) {
        (WM_KEYDOWN, 0x0D) if h == u.input && !shift => {
            send(&u);
            return LRESULT(0);
        }
        (WM_KEYDOWN, 0x0D) if !field => {
            command(&u, GetDlgCtrlID(h)); // Enter presses the button it is on, not the default one
            return LRESULT(0);
        }
        (WM_KEYDOWN, 0x1B) => {
            hide(&u);
            return LRESULT(0);
        }
        (WM_KEYDOWN, 0x09) => {
            if let Ok(next) = GetNextDlgTabItem(u.wnd, Some(h), shift) {
                let _ = SetFocus(Some(next));
                if next == u.input {
                    SendMessageW(next, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                }
            }
            return LRESULT(0);
        }
        // what these keys have done already must not beep or end up in the text
        (WM_CHAR, 0x09 | 0x1B) => return LRESULT(0),
        (WM_CHAR, 0x0D) if !shift => return LRESULT(0),
        _ => {}
    }
    DefSubclassProc(h, m, wp, lp)
}

// ---------- the tray ----------

fn tray_again() -> u32 {
    static M: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *M.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

fn icon() -> HICON {
    static PNG: &[u8] = include_bytes!("../assets/tray.png");
    unsafe { CreateIconFromResourceEx(PNG, true, 0x0003_0000, 0, 0, LR_DEFAULTCOLOR) }.unwrap_or_default()
}

fn tray(u: &Ui, on: bool) {
    let mut d = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: u.wnd, uID: 1, uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP, uCallbackMessage: WM_TRAY, ..Default::default() };
    if on {
        d.hIcon = icon();
        for (to, c) in d.szTip.iter_mut().zip(format!("ClauDive: new task ({HOTKEY})").encode_utf16()) {
            *to = c;
        }
    }
    let _ = unsafe { Shell_NotifyIconW(if on { NIM_ADD } else { NIM_DELETE }, &d) };
}

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

fn autostart() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("ClauDive"), RRF_RT_REG_SZ, None, None, None) }.is_ok()
}

fn set_autostart(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let v: Vec<u16> = format!("\"{}\" app\0", exe.display()).encode_utf16().collect();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("ClauDive"), REG_SZ.0, Some(v.as_ptr() as _), (v.len() * 2) as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("ClauDive"));
        }
    }
}

fn menu(u: &Ui) {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let on = autostart();
        let first = if PHASE.get() == Phase::Working { "Add or correct something" } else { "New task" };
        let _ = AppendMenuW(m, MF_STRING, OPEN, &HSTRING::from(format!("{first}\t{HOTKEY}")));
        let _ = AppendMenuW(m, MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED }, AUTOSTART, w!("Start with Windows"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, QUIT, w!("Quit"));
        let (x, y) = crate::input::cursor_pos();
        let _ = SetForegroundWindow(u.wnd); // else the menu stays open when the user clicks elsewhere
        let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, x, y, None, u.wnd, None).0 as usize;
        let _ = DestroyMenu(m);
        match picked {
            OPEN => open(u),
            AUTOSTART => set_autostart(!on),
            QUIT => {
                hang_up(); // the engine ends what is running for us
                PostQuitMessage(0);
            }
            _ => {}
        }
    }
}

// ---------- the program ----------

fn build(class: PCWSTR) -> windows::core::Result<Ui> {
    unsafe {
        let wnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_CONTROLPARENT, class, w!("ClauDive"), WS_POPUP | WS_CLIPCHILDREN, 0, 0, 10, 10, None, None, None, None)?;
        let _ = DwmSetWindowAttribute(wnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(wnd, DWMWA_BORDER_COLOR, &COLORREF(0x3d3a38) as *const _ as _, 4);
        let child = |class: PCWSTR, name: &str, style: u32, id: i32| {
            CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(name), WS_CHILD | WINDOW_STYLE(style), 0, 0, 10, 10, Some(wnd), Some(HMENU(id as usize as *mut _)), None, None)
        };
        let edit = (ES_MULTILINE | ES_AUTOVSCROLL) as u32;
        // in the order of the Tab key; the label right before the field is its name for a screen reader
        let body = child(w!("EDIT"), "", edit | ES_READONLY as u32 | WS_TABSTOP.0 | WS_VSCROLL.0, BODY)?;
        let title = child(w!("STATIC"), "", 0x80, 0)?; // SS_NOPREFIX
        let input = child(w!("EDIT"), "", edit | WS_TABSTOP.0, INPUT)?;
        let push = BS_OWNERDRAW as u32 | WS_TABSTOP.0;
        let buttons = [(SEND, child(w!("BUTTON"), "Send", push, SEND)?), (GO_ON, child(w!("BUTTON"), "Go on", push, GO_ON)?), (STOP, child(w!("BUTTON"), "Stop", push, STOP)?), (CLOSE, child(w!("BUTTON"), "Close", push, CLOSE)?)];
        let hint = child(w!("STATIC"), "", 0x80, 0)?;
        SendMessageW(input, EM_LIMITTEXT, Some(WPARAM(4000)), None);
        let _ = SetWindowTheme(body, w!("DarkMode_Explorer"), None);
        for h in [body, input].into_iter().chain(buttons.map(|b| b.1)) {
            let _ = SetWindowSubclass(h, Some(guard), 1, 0);
        }
        let brush = |hex: &str| {
            let (r, g, b) = rgb(hex);
            CreateSolidBrush(COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16))
        };
        Ok(Ui { wnd, title, body, input, hint, buttons, back: brush(BACK), field: brush(FIELD) })
    }
}

/// Runs until the user quits. Returns the exit code.
pub fn run(detached: bool) -> i32 {
    // this exe is a console program for the sake of the MCP clients: go on without the console window
    if !detached && !unsafe { GetConsoleWindow() }.0.is_null() {
        let Ok(exe) = std::env::current_exe() else { return 1 };
        return i32::from(crate::adapter::spawn_detached(std::process::Command::new(exe).args(["app", "--detached"])).is_err());
    }
    let instance = std::env::var("CLAUDIVE_LIVE_INSTANCE").unwrap_or_default();
    let class = HSTRING::from(format!("ClauDiveBox{instance}"));
    unsafe {
        if let Ok(there) = FindWindowW(&class, None) {
            let _ = AllowSetForegroundWindow(crate::win::pid_of(there));
            let _ = PostMessageW(Some(there), WM_OPEN, WPARAM(0), LPARAM(0));
            return 0;
        }
        overlay::register_class(&class.to_string(), Some(proc));
        let u = match build(PCWSTR(class.as_ptr())) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("app: {e}");
                return 1;
            }
        };
        UI.set(Some(u));
        enter(&u, Phase::Idle, "What should I do?", "");
        tray(&u, true);
        if RegisterHotKey(Some(u.wnd), 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'D' as u32).is_err() {
            text(u.hint, &format!("{HOTKEY} is taken by another program; use the tray icon"));
        }
        // debug builds only: how a result or a question looks
        #[cfg(debug_assertions)]
        if let Ok(t) = std::env::var("CLAUDIVE_TEST_NEWS") {
            NEWS.lock().unwrap().push(understand(&t, false));
            news(&u);
        }
        show(&u, true);
        let mut msg = MSG::default();
        loop {
            HARDWARE.set(false); // what other programs send arrives while waiting
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break;
            }
            HARDWARE.set(from_device());
            if IsDialogMessageW(u.wnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        tray(&u, false);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_read_as_the_user_needs_it() {
        let q = "Since the last live task x\n\nThis task: NEEDS AN ANSWER: Send it to Ravi?\nOr to all?\nThe task is not finished. Ask the user this in the conversation, then call live_task again with reply_to \"t7\" and their answer as the objective.";
        assert_eq!(understand(q, false), News::Question { text: "Send it to Ravi?\nOr to all?".into(), id: "t7".into() });
        let s = "The user stopped the task. Completed before that: click_element Bold. Nothing was undone. Do not go on until the user says so.";
        assert_eq!(understand(s, false), News::Result { text: "Stopped. Completed before that: click_element Bold. Nothing was undone.".into(), error: false });
        assert_eq!(understand("The table is in.", false), News::Result { text: "The table is in.".into(), error: false });
    }
}
