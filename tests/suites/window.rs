//! The windows the tests work on: this program started again as `--window <kind> <title> ...`. Plain Win32 controls, sizes in
//! pixels. Started under another exe name (for example keepassxc.exe) it stands in for an app of the forbidden list; nothing
//! here touches a real one.
//!
//!   box, password   <text> <left> <top> <button>   a big text field and a button that adds " CLICKED" to the title
//!   slow            <text> <left> <top> <button>   a field UI Automation cannot read, busy for CLAUDIVE_TEST_SLOW_MS (2500) on every
//!                                                  Ctrl+V BEFORE it reads the clipboard; the title shows what it got
//!   count           <left> <top>                   a scrolling text field, a button Count and a label with the clicks
//!   form            <seconds> <log> <left>         fields, a tick box, eight buttons and a list; every change goes to the log
//!   painted                                        text that is only painted, so that only OCR finds it, and one real button
//!   cover                                          a white window over the whole monitor: nothing private in the pictures

use std::cell::{Cell, RefCell};
use std::io::Write;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::kit;

const CLICKABLE: [(&str, &str, [i32; 4]); 4] =
    [("rocket", "Launch Rocket", [50, 40, 260, 64]), ("abort", "Abort Mission", [400, 40, 260, 64]), ("confirm1", "Confirm", [50, 330, 200, 56]), ("confirm2", "Confirm", [400, 330, 200, 56])];
const BUTTONS: [&str; 8] = ["Save", "Submit", "Refresh", "Alpha", "Bravo", "Charlie", "Delta", "Echo"];

#[derive(Default)]
struct App {
    kind: String,
    title: String,
    args: Vec<String>,
    /// [field or first control, button, label]
    parts: Cell<[isize; 3]>,
    clicks: Cell<u32>,
    text: RefCell<String>,
}

thread_local!(static APP: RefCell<&'static App> = RefCell::new(Box::leak(Box::default())));

fn app() -> &'static App {
    APP.with(|a| *a.borrow())
}

impl App {
    fn arg(&self, i: usize, default: &str) -> String {
        self.args.get(i).cloned().unwrap_or_else(|| default.into())
    }

    fn num(&self, i: usize, default: i32) -> i32 {
        self.args.get(i).and_then(|a| a.parse().ok()).unwrap_or(default)
    }

    fn log(&self, what: &str) {
        let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
        append(&self.arg(1, ""), &format!("{ms} {} {what}\n", self.title));
    }
}

fn append(path: &str, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// What was clicked in a painted window, for the test to read.
fn mark(what: &str) {
    append(&std::env::var("CLAUDIVE_TEST_MARK").unwrap_or_default(), &format!("{what}\n"));
}

fn set_text(w: isize, text: &str) {
    let _ = unsafe { SetWindowTextW(kit::h(w), &HSTRING::from(text)) };
}

fn font(px: i32) -> HFONT {
    unsafe { CreateFontW(-px, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI")) }
}

fn child(parent: HWND, class: PCWSTR, text: &str, style: u32, id: usize, r: [i32; 4], px: i32) -> isize {
    unsafe {
        let edge = if style & 0x0080_0000 != 0 { WS_EX_CLIENTEDGE } else { WINDOW_EX_STYLE(0) };
        let w = CreateWindowExW(edge, class, &HSTRING::from(text), WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style & !0x0080_0000), r[0], r[1], r[2], r[3], Some(parent), Some(HMENU(id as *mut _)), None, None).expect("a control");
        SendMessageW(w, WM_SETFONT, Some(WPARAM(font(px).0 as usize)), Some(LPARAM(1)));
        w.0 as isize
    }
}

const BORDER: u32 = 0x0080_0000;
const TAB: u32 = 0x0001_0000;
const MULTI: u32 = 0x0004 | 0x0040 | 0x1000; // multiline, scrolls by itself, Enter is a new line
const V_SCROLL: u32 = 0x0020_0000;
const PASSWORD: u32 = 0x0020 | 0x0080;

fn build(w: HWND, a: &App) {
    let (edit, button) = (w!("EDIT"), w!("BUTTON"));
    match a.kind.as_str() {
        "box" | "password" | "slow" => {
            let field = match a.kind.as_str() {
                "slow" => child(w, w!("ClaudiveSlowBox"), "", TAB, 1, [0; 4], 26),
                "password" => child(w, edit, "", BORDER | TAB | PASSWORD, 1, [0; 4], 26),
                _ => child(w, edit, &a.arg(0, ""), BORDER | TAB | MULTI, 1, [0; 4], 26),
            };
            a.parts.set([field, child(w, button, &a.arg(3, "DummyButton"), TAB, 2, [0; 4], 15), 0]);
        }
        "count" => {
            let field = child(w, edit, "", BORDER | TAB | MULTI | V_SCROLL, 1, [20, 20, 440, 120], 15);
            a.parts.set([field, child(w, button, "Count", TAB, 2, [20, 160, 90, 30], 15), child(w, w!("STATIC"), "clicks: 0", 0, 3, [140, 165, 200, 24], 15)]);
        }
        "form" => {
            let mut first = 0;
            for (i, n) in ["Name", "City"].iter().enumerate() {
                let y = 20 + 36 * i as i32;
                child(w, w!("STATIC"), n, 0, 90 + i, [20, y + 4, 60, 22], 15);
                let f = child(w, edit, "", BORDER | TAB | 0x0080, 200 + i, [90, y, 260, 26], 15);
                first = if i == 0 { f } else { first };
            }
            child(w, button, "Agree", TAB | 3, 202, [90, 96, 120, 24], 15);
            for (i, n) in BUTTONS.iter().enumerate() {
                child(w, button, n, TAB, 100 + i, [20 + (i as i32 % 4) * 110, 140 + (i as i32 / 4) * 44, 100, 34], 15);
            }
            let list = child(w, w!("LISTBOX"), "", BORDER | TAB | V_SCROLL, 300, [480, 20, 280, 430], 15);
            for i in 1..=60 {
                kit::send(list, 0x0180, 0, HSTRING::from(format!("Item {i}")).as_ptr() as isize);
            }
            a.parts.set([first, 0, child(w, w!("STATIC"), "Status: idle", 0, 301, [20, 480, 700, 24], 15)]);
            unsafe { SetTimer(Some(w), 1, a.num(0, 60) as u32 * 1000, None) };
            a.log("shown");
        }
        "painted" => a.parts.set([0, child(w, button, "Real Button", TAB, 2, [0; 4], 15), 0]),
        _ => {}
    }
}

/// The big field above, the button along the bottom.
fn layout(w: HWND, a: &App) {
    let mut r = RECT::default();
    let _ = unsafe { GetClientRect(w, &mut r) };
    let [field, button, _] = a.parts.get();
    let bar = if a.kind == "painted" { 50 } else { 40 };
    unsafe {
        if field != 0 {
            let _ = MoveWindow(kit::h(field), 0, 0, r.right, if a.kind == "password" { 44 } else { (r.bottom - bar).max(0) }, true);
        }
        let _ = MoveWindow(kit::h(button), 0, r.bottom - bar, r.right, bar, true);
    }
}

fn command(w: HWND, a: &App, id: usize, code: usize, from: isize) {
    let title = || kit::title_of(w.0 as isize);
    match (a.kind.as_str(), id, code) {
        ("box" | "password" | "slow", 2, 0) => set_text(w.0 as isize, &format!("{} CLICKED", title())),
        ("count", 2, 0) => {
            a.clicks.set(a.clicks.get() + 1);
            set_text(a.parts.get()[2], &format!("clicks: {}", a.clicks.get()));
        }
        ("painted", 2, 0) => mark("real"),
        ("form", 100..=107, 0) => {
            set_text(a.parts.get()[2], &format!("Status: {} clicked", BUTTONS[id - 100]));
            a.log(&format!("click {}", BUTTONS[id - 100]));
        }
        ("form", 200 | 201, 0x300) => {
            let mut b = [0u16; 512];
            let n = kit::send(from, WM_GETTEXT, 512, b.as_mut_ptr() as isize) as usize;
            a.log(&format!("{}={}", ["Name", "City"][id - 200], String::from_utf16_lossy(&b[..n])));
        }
        ("form", 202, 0) => a.log(&format!("Agree={}", if kit::send(from, 0xF0, 0, 0) == 1 { "True" } else { "False" })),
        _ => {}
    }
}

fn paint(w: HWND, a: &App) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(w, &mut ps);
        FillRect(dc, &ps.rcPaint, HBRUSH(GetStockObject(WHITE_BRUSH).0));
        SetBkMode(dc, TRANSPARENT);
        let old = SelectObject(dc, font(26).into());
        let text = |x: i32, y: i32, s: &str| {
            let _ = TextOutW(dc, x, y, &s.encode_utf16().collect::<Vec<_>>());
        };
        if a.kind == "painted" {
            let blue = CreateSolidBrush(COLORREF(0x00B4_8246));
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            for (_, label, [x, y, cx, cy]) in CLICKABLE {
                FillRect(dc, &RECT { left: x, top: y, right: x + cx, bottom: y + cy }, blue);
                text(x + 16, y + 12, label);
            }
            let _ = DeleteObject(blue.into());
            SetTextColor(dc, COLORREF(0));
            let status = a.text.borrow().clone();
            text(50, 160, &format!("Status: {}", if status.is_empty() { "idle" } else { &status }));
            text(50, 230, "The quick brown fox jumps over the lazy dog");
        } else if a.kind == "cover" {
            text(40, 40, "ClauDive test: a white screen, nothing else");
        }
        let _ = DeleteObject(SelectObject(dc, old));
        let _ = EndPaint(w, &ps);
    }
}

unsafe extern "system" fn main_proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let a = app();
    match msg {
        WM_CREATE => build(w, a),
        WM_SIZE if matches!(a.kind.as_str(), "box" | "password" | "slow" | "painted") => layout(w, a),
        WM_SETFOCUS if a.parts.get()[0] != 0 => {
            let _ = SetFocus(Some(kit::h(a.parts.get()[0])));
        }
        WM_COMMAND => command(w, a, wp.0 & 0xFFFF, wp.0 >> 16 & 0xFFFF, lp.0),
        WM_PAINT if matches!(a.kind.as_str(), "painted" | "cover") => paint(w, a),
        WM_LBUTTONUP if a.kind == "painted" => {
            let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, (lp.0 >> 16 & 0xFFFF) as i16 as i32);
            if let Some((key, ..)) = CLICKABLE.iter().find(|(_, _, r)| (r[0]..r[0] + r[2]).contains(&x) && (r[1]..r[1] + r[3]).contains(&y)) {
                *a.text.borrow_mut() = format!("{} clicked", key.trim_end_matches(char::is_numeric));
                mark(key);
                let _ = InvalidateRect(Some(w), None, true);
            }
        }
        // Windows gives nobody else the text of a password field: one character at a time, 0 after the last
        WM_APP if a.kind == "password" => {
            let mut b = [0u16; 512];
            let n = kit::send(a.parts.get()[0], WM_GETTEXT, 512, b.as_mut_ptr() as isize) as usize;
            return LRESULT(b[..n].get(wp.0).copied().unwrap_or(0) as isize);
        }
        WM_TIMER => kit::post_close(w.0 as isize),
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(w, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn slow_proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let a = app();
    match msg {
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(w));
        }
        WM_KEYDOWN if wp.0 == 0x0D || (wp.0 == 0x56 && GetKeyState(0x11) < 0) => {
            if wp.0 == 0x0D {
                a.text.borrow_mut().push('|');
            } else {
                kit::sleep(std::env::var("CLAUDIVE_TEST_SLOW_MS").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(2500.0) / 1000.0);
                a.text.borrow_mut().push_str(&kit::clip_text());
            }
            let t = format!("{} [{}]", a.title, a.text.borrow());
            set_text(GetParent(w).unwrap_or_default().0 as isize, &t);
        }
        _ => return DefWindowProcW(w, msg, wp, lp),
    }
    LRESULT(0)
}

/// Shows the window and returns when it is closed.
pub fn run(args: &[String]) {
    let (kind, title) = (args[0].clone(), args[1].clone());
    let a: &'static App = Box::leak(Box::new(App { kind, title, args: args[2..].to_vec(), ..Default::default() }));
    APP.with(|x| *x.borrow_mut() = a);
    let full = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let (x, y, cx, cy) = match a.kind.as_str() {
        "count" => (a.num(0, 260), a.num(1, 160), 520, 360),
        "form" => (300 + a.num(2, 0), 150, 800, 560),
        "painted" => ((full.0 - 760) / 2, (full.1 - 560) / 2, 760, 560),
        "cover" => (0, 0, full.0, full.1),
        _ => (a.num(1, 120), a.num(2, 30), 560, 230),
    };
    unsafe {
        let class = |name: PCWSTR, f: WNDPROC| {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: f, lpszClassName: name, hbrBackground: HBRUSH(6 as *mut _), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() })
        };
        class(w!("ClaudiveTestWindow"), Some(main_proc));
        class(w!("ClaudiveSlowBox"), Some(slow_proc));
        let (style, ex) = if a.kind == "cover" { (WS_POPUP, WS_EX_TOPMOST) } else { (WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE(0)) };
        let w = CreateWindowExW(ex, w!("ClaudiveTestWindow"), &HSTRING::from(&a.title), style | WS_CLIPCHILDREN, x, y, cx, cy, None, None, None, None).expect("a window");
        let _ = ShowWindow(w, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(w);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

/// A picture of the given size full of text of the usual size, for `claudive.exe ocr-bench`.
pub fn text_picture(width: i32, height: i32, path: &std::path::Path) {
    const WORDS: [&str; 20] = [
        "invoice", "customer", "payment", "overdue", "balance", "project", "schedule", "meeting", "review", "budget", "forecast", "delivery", "account", "settings", "profile", "network", "status", "pending",
        "approved", "archive",
    ];
    unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).expect("a picture");
        SelectObject(dc, bmp.into());
        FillRect(dc, &RECT { left: 0, top: 0, right: width, bottom: height }, HBRUSH(GetStockObject(WHITE_BRUSH).0));
        SetBkMode(dc, TRANSPARENT);
        let text = |x, y, s: &str| {
            let _ = TextOutW(dc, x, y, &s.encode_utf16().collect::<Vec<_>>());
        };
        SelectObject(dc, font(27).into());
        text(40, 20, "Quarterly Report Dashboard - OCR Benchmark Needle Text");
        SelectObject(dc, font(15).into());
        let mut n = 42usize;
        for y in (80..height - 30).step_by(26) {
            for x in (40..width - 600).step_by(560) {
                let line: Vec<_> = (0..6)
                    .map(|_| {
                        n = (n * 1_103_515_245 + 12_345) % 0x8000_0000;
                        WORDS[(n >> 16) % WORDS.len()]
                    })
                    .collect();
                text(x, y, &line.join(" "));
            }
        }
        let _ = GdiFlush();
        let rgb: Vec<u8> = std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        image::RgbImage::from_raw(width as u32, height as u32, rgb).unwrap().save(path).expect("the picture is written");
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
    }
}
