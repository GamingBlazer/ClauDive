//! Suites that work on windows of their own with the real mouse and keyboard.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use base64::Engine;
use serde_json::{json, Value};
use windows::Win32::Graphics::Gdi::{DeleteObject, GetBitmapBits, GetObjectW, BITMAP, HBITMAP};
use windows::Win32::UI::Input::KeyboardAndMouse::{mouse_event, MOUSEEVENTF_MOVE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::kit::*;
use crate::protocol::legacy_client;
use crate::Pick;

/// The first `(x, y)` that a listing shows for a control.
fn place(listing: &str, control: &str) -> Option<(i32, i32)> {
    let c = regex::Regex::new(&format!(r"{control}[^\n]*?\((\d+), (\d+)\)")).unwrap().captures(listing)?;
    Some((c[1].parse().ok()?, c[2].parse().ok()?))
}

/// The value in a read_text answer.
fn value(text: &str) -> &str {
    text.split_once("value: \"").and_then(|(_, r)| r.split_once('"')).map_or("", |(v, _)| v)
}

/// Windows found by name: titles are compared without invisible characters, extra spaces and case; the exe name counts too.
pub fn matching(_: &Pick) {
    let tmp = Temp::new("match");
    let app = tmp.exe(&std::env::current_exe().unwrap(), "dcmatcher.exe");
    // a zero-width space inside "Microsoft", a no-break space and a double space
    let _a = Window::from(&app, "box", "Micro\u{200B}soft\u{A0} Edge Test Zq", &["", "300", "250"], &[]);
    let _b = Window::open("box", "DC Plain Second Window", &["", "800", "500"]);
    let mut s = Server::start(&exe());
    let up = || fg_title().contains("Edge Test Zq");
    for (name, what) in [
        ("Microsoft Edge Test Zq", "a title with U+200B in it is found"),
        ("MICROSOFT   edge test ZQ", "case and extra spaces do not matter"),
        ("soft edge", "a part of the name works across the invisible characters"),
        ("dcmatcher", "the exe name works"),
        ("dcmatcher.exe", "the exe name with .exe works"),
    ] {
        s.focus("DC Plain Second Window");
        sleep(0.4);
        let r = s.focus(name);
        check(!r.err && up(), format!("focus_window({name:?}): {what}"), &r.text);
    }
    let r = s.call("screenshot", json!({"window": "Microsoft Edge Test Zq"}));
    check(!r.err && r.images == 1, "screenshot(window=) matches the same way", &r.text);
    let r = s.steps(json!([{"action": "wait_for", "name": "microsoft edge test zq", "timeout": 3, "scope": "window"}]));
    check(!r.err && r.has("found window"), "wait_for too", &r.text);
    let r = s.script("focus_window(\"Microsoft Edge Test Zq\"); active_window()");
    check(!r.err && r.has("Edge Test Zq"), "a script's focus_window too", &r.text);
    let r = s.script("let a = wait_for(\"microsoft  edge test zq\", #{scope: \"window\", timeout: 3}); a");
    check(!r.err && r.has("Returned: true"), "a script's wait_for too", &r.text);
    let r = s.focus("No Such Window Qxz");
    check(r.has("No open window"), "a name that matches nothing is refused", &r.text);
    s.call("finish", json!({"summary": "match test"}));
}

/// A whole small task with an old client: open, look, write, read, keys, click, finish.
pub fn notepad(_: &Pick) {
    let _home = Home::open();
    let scope = Notepad::new();
    let mut s = legacy_client(&exe(), "e2e", &[]);
    let r = s.call("list_apps", json!({"query": "notepad"}));
    check(!r.err && r.has("Notepad"), "list_apps finds Notepad", &r.text);
    let r = s.call("open_app", json!({"name": "Notepad", "screenshot_after": false}));
    check(!r.err && r.has("in front"), "open_app", &r.text);
    let np = wait_for(8.0, || scope.mine()).expect("a new Notepad window");
    sleep(0.8);
    let r = s.call("screenshot", json!({"window": format!("#{np}"), "include_elements": true}));
    check(!r.err && r.images == 1 && r.has("only the window") && r.has("Window:"), "a screenshot of the window with its controls", &r.text);
    let editor = regex::Regex::new(r"(?m)^(\d+)\. *\[(?:Document|Edit)\]").unwrap().captures(&r.text).map(|c| c[1].to_string()).expect("the editor is listed");
    let r = s.call("set_value", json!({"target": editor, "value": "hello from claude"}));
    check(!r.err, "set_value by id", &r.text);
    let r = s.call("read_text", json!({"target": editor}));
    check(!r.err && r.raw["structuredContent"]["value"] == "hello from claude", "read_text gives it back", &r.text);
    let r = s.call("element_action", json!({"target": editor, "action": "focus", "screenshot_after": false}));
    check(!r.err && r.has("focus"), "element_action focus", &r.text);
    let r = press(&mut s, &["ctrl+End"], np);
    check(!r.err, "press_keys", &r.text);
    let r = s.call("click", json!({"x": 420, "y": 420}));
    check(!r.err && r.images == 0 && r.has("Active window now"), "a click answers with text", &r.text);
    let r = s.call("click", json!({"x": 420, "y": 420, "observe": "both"}));
    check(!r.err && r.images == 1, "observe=both adds a picture", &r.text);
    check(scope.close(&mut s), "Notepad is emptied and closed", "");
    let r = s.call("finish", json!({"summary": "e2e check"}));
    check(!r.err, "finish", &r.text);
}

/// background=true on ordinary controls: they get the click, the text and the wheel; mouse and focus stay where they are.
pub fn background(_: &Pick) {
    let work = Window::open("count", "DC-BG-Test", &["260", "160"]);
    let front = Window::open("box", "DC-FG-Other", &["", "900", "600"]);
    check(front.front(), "another window is in front", fg_title());
    let at = cursor();
    let mut s = Server::start(&exe());
    let r = s.call("screenshot", json!({"window": "DC-BG-Test"}));
    check(r.images == 1, "a screenshot of the window behind", &r.text);
    let list = s.call("list_elements", json!({})).text;
    let (Some(button), Some(edit)) = (place(&list, r#"\[Button\] "Count""#), place(&list, r"\[Edit\]")) else {
        check(false, "the button and the field are listed", &list);
        return;
    };
    let click = |s: &mut Server, p: (i32, i32)| s.call("click", json!({"x": p.0, "y": p.1, "background": true, "observe": "none"}));
    let r = click(&mut s, button);
    check(r.has("in the background") && r.has("best-effort"), "the result says that it was posted, best effort", &r.text);
    sleep(0.4);
    click(&mut s, button);
    sleep(0.4);
    let r = s.call("list_elements", json!({}));
    check(r.has("clicks: 2"), "the button got both clicks", &r.text);
    click(&mut s, edit);
    let r = s.call("type_text", json!({"text": "hello background\nsecond line", "background": true, "observe": "none"}));
    check(r.has("EM_REPLACESEL") && r.has("hello background"), "the text arrived and is read back", &r.text);
    let r = s.call("press_keys", json!({"keys": ["x", "y"], "background": true, "observe": "none"}));
    check(r.has("in the background"), "keys are posted", &r.text);
    let lines: Vec<String> = (0..60).map(|i| format!("line {i}")).collect();
    s.call("type_text", json!({"text": lines.join("\n"), "background": true, "observe": "none"}));
    s.call("press_keys", json!({"keys": ["ctrl+End"], "background": true, "observe": "none"}));
    let first = || send(work.edit(), 0xCE, 0, 0); // EM_GETFIRSTVISIBLELINE
    let before = first();
    s.call("scroll", json!({"x": edit.0, "y": edit.1, "amount": 5, "background": true, "observe": "none"}));
    sleep(0.3);
    check(first() != before, "the wheel scrolled the field", format!("{before} -> {}", first()));
    check(cursor() == at, "the real pointer did not move", format!("{at:?} -> {:?}", cursor()));
    check(front.is_front(), "the window in front is still the same", fg_title());
    s.call("screenshot", json!({}));
    let r = click(&mut s, (10, 10));
    check(r.err && r.has("window-scoped"), "without a window view it is refused", &r.text);
}

/// A window of this process stands for the AI app's: the server looks for that among the processes above it. Without one, in a run from a
/// background job, it would take the window in front for it, and that is the one under test.
struct Home {
    hwnd: Hwnd,
    ui: Option<std::thread::JoinHandle<()>>,
}

impl Home {
    fn open() -> Home {
        let args = ["box", "DC-HOME", "", "1100", "80"].map(String::from);
        let ui = Some(std::thread::spawn(move || crate::window::run(&args)));
        Home { hwnd: wait_for(5.0, || find("DC-HOME")).expect("the home window"), ui }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        post_close(self.hwnd);
        let _ = self.ui.take().unwrap().join();
    }
}

/// How a task ends: the user is brought back to the home window (a window of this process stands in for VS Code: the server
/// takes the windows of the processes above it for its host), or its taskbar button flashes when switching would be rude.
/// Banner and chime can't be observed from here; the server logs what it did.
pub fn completion(pick: &Pick) {
    let own = Home::open();
    let home = own.hwnd;
    let target = Window::open("box", "DC-TARGET", &["", "200", "200"]);
    let other = Window::open("box", "DC-OTHER", &["", "700", "500"]);
    let tmp = Temp::new("completion");
    let e = tmp.server(&exe(), "a", None);
    let mut s = Server::start(&e);
    let turn = e.with_file_name("turn-ended");
    let ended = |s: &Server, how: &str| s.log().into_iter().filter(|l| l.starts_with(&format!("task completed ({how})"))).collect::<Vec<_>>();
    let start = |s: &mut Server| {
        check(activate(home), "DC-HOME is in front when the task starts", fg_title());
        s.focus("DC-TARGET");
        check(target.is_front(), "the task moved to DC-TARGET", fg_title());
    };
    if pick.wants("turn") {
        section("turn: the AI's turn ended without finish");
        start(&mut s);
        std::fs::write(&turn, "").unwrap();
        check(until(6.0, || fg() == home), "back in DC-HOME", fg_title());
        check(until(4.0, || ended(&s, "TurnEnded").iter().any(|l| l.contains("back in"))), "the log says so", s.log().join(" | "));
        let _ = std::fs::remove_file(&turn);
        sleep(1.0);
    }
    if pick.wants("idle") {
        section("idle: 30 s without a call, the mouse moved over the task window");
        start(&mut s);
        let r = target.rect();
        set_cursor((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        sleep(0.5);
        set_cursor((r.left + r.right) / 2 + 20, (r.top + r.bottom) / 2 + 10);
        check(until(40.0, || fg() == home), "back in DC-HOME", fg_title());
        check(until(4.0, || ended(&s, "Idle").iter().any(|l| l.contains("back in"))), "the log says so", s.log().join(" | "));
        sleep(1.0);
    }
    if pick.wants("away") {
        section("away: 30 s without a call, the user went to another window");
        let n = ended(&s, "Idle").len();
        start(&mut s);
        check(activate(other.hwnd), "the user is in DC-OTHER", fg_title());
        check(until(40.0, || ended(&s, "Idle").len() > n), "the task ended", "");
        sleep(1.0);
        check(other.is_front(), "the user is left where they are", fg_title());
        let last = ended(&s, "Idle").pop().unwrap_or_default();
        check(last.contains("flashed the taskbar button") && last.contains("another window of your own"), "the home button flashed instead", last);
    }
    if pick.wants("finish") {
        section("finish");
        start(&mut s);
        let r = s.call("finish", json!({"summary": "completion test"}));
        check(until(3.0, || fg() == home) && r.has("back in"), "back in DC-HOME, and it says so", &r.text);
        check(!ended(&s, "Finish").is_empty(), "the log says so", s.log().join(" | "));
    }
    s.close();
}

// ---------- the Windows arrow ----------

fn bits(b: HBITMAP) -> (BITMAP, Vec<u8>) {
    let mut m = BITMAP::default();
    unsafe {
        GetObjectW(b.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut m as *mut _ as *mut _));
        let mut v = vec![0u8; (m.bmWidthBytes * m.bmHeight) as usize];
        GetBitmapBits(b, v.len() as i32, v.as_mut_ptr() as *mut _);
        (m, v)
    }
}

/// How many pixels of the system arrow can be seen; 0 is a blank cursor.
fn arrow_pixels() -> u32 {
    let zeros = |v: &[u8]| v.iter().map(|b| b.count_zeros()).sum::<u32>();
    unsafe {
        let mut i = ICONINFO::default();
        let Ok(c) = LoadCursorW(None, IDC_ARROW) else { return 0 };
        if GetIconInfo(HICON(c.0), &mut i).is_err() {
            return 0;
        }
        let (_, mask) = bits(i.hbmMask);
        let seen = if i.hbmColor.is_invalid() {
            // monochrome: the AND mask above, the XOR mask below
            let (and, xor) = mask.split_at(mask.len() / 2);
            zeros(and) + xor.iter().map(|b| b.count_ones()).sum::<u32>()
        } else {
            let (m, colour) = bits(i.hbmColor);
            let alpha = if m.bmBitsPixel == 32 { colour.chunks_exact(4).filter(|p| p[3] != 0).count() as u32 } else { 0 };
            if alpha > 0 { alpha } else { zeros(&mask) }
        };
        let _ = DeleteObject(i.hbmMask.into());
        let _ = DeleteObject(i.hbmColor.into());
        seen
    }
}

fn reload_arrow() {
    let _ = unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
}

/// What very old builds did: a fully transparent arrow for the whole system.
fn blank_arrow() {
    let (and, xor) = ([0xFFu8; 128], [0u8; 128]);
    unsafe {
        if let Ok(c) = CreateCursor(None, 0, 0, 32, 32, and.as_ptr() as *const _, xor.as_ptr() as *const _) {
            let _ = SetSystemCursor(c, OCR_NORMAL);
        }
    }
}

struct Arrow;

impl Drop for Arrow {
    fn drop(&mut self) {
        reload_arrow();
    }
}

fn nudge(dx: i32) {
    unsafe { mouse_event(MOUSEEVENTF_MOVE, dx, 0, 0, 0) };
}

fn cursor_pixels_ok(base: u32) -> bool {
    cursor_info().0 && arrow_pixels() == base
}

pub fn arrow_stays(_: &Pick) {
    let _back = Arrow; // whatever happens, the arrow is reloaded at the end
    reload_arrow();
    nudge(1); // Windows hides the pointer while nothing moves it
    nudge(-1);
    sleep(0.2);
    let base = arrow_pixels();
    check(cursor_info().0 && base > 20, format!("to begin with: showing, {base} visible pixels"), "");
    blank_arrow();
    check(arrow_pixels() == 0, "control: a blank arrow is noticed", arrow_pixels().to_string());
    reload_arrow();
    check(arrow_pixels() == base, "control: reloading brings it back", arrow_pixels().to_string());

    let _home = Home::open();
    let form = Window::open("painted", "DC OCR Test Form", &[]);
    let mut s = Server::start(&exe());
    s.call("screenshot", json!({"window": form.title}));
    let r = s.call("click", json!({"x": 300, "y": 300, "observe": "none"}));
    check(!r.err, "a click ran, the indicator is on", &r.text);
    sleep(0.6);
    check(cursor_pixels_ok(base), "during a task: showing, the same arrow", arrow_pixels().to_string());
    s.call("click", json!({"x": 310, "y": 310, "observe": "none"}));
    s.kill();
    sleep(1.0);
    check(cursor_pixels_ok(base), "after the server was killed in the middle of a task", arrow_pixels().to_string());
    let (code, ..) = run(&exe(), &["--cursor-manager", "1"], &[], 10.0);
    check(code == 0 && cursor_pixels_ok(base), "a leftover --cursor-manager call of an old build exits and changes nothing", code.to_string());
    blank_arrow();
    let mut s = Server::start(&exe());
    s.call("status", json!({}));
    sleep(0.3);
    check(arrow_pixels() == base, "an arrow left blank by an old build is repaired when the server starts", arrow_pixels().to_string());
    s.call("finish", json!({"summary": "x"}));
}

/// Pictures to look at, in target\tmp\evidence: a white window over the whole monitor hides everything else.
pub fn look(_: &Pick) {
    let _home = Home::open();
    let _white = Window::open("cover", "DC Cover Form", &[]);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("evidence");
    std::fs::create_dir_all(&dir).unwrap();
    let save = |s: &mut Server, name: &str| {
        let r = s.call("screenshot", json!({"monitor": 1, "force": true}));
        let data = r.raw["content"].as_array().into_iter().flatten().find(|c| c["type"] == "image").and_then(|c| c["data"].as_str()).and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
        let path: PathBuf = dir.join(format!("{name}.jpg"));
        check(data.is_some_and(|d| std::fs::write(&path, d).is_ok()), format!("{}", path.display()), &r.text);
    };
    for (name, client) in [("indicator-claude", "claude-code"), ("indicator-unknown", "mystery-agent")] {
        let mut s = legacy_client(&exe(), client, &[("CLAUDIVE_CAPTURABLE", "1")]);
        s.focus("DC Cover Form");
        s.call("screenshot", json!({"monitor": 1}));
        sleep(1.8);
        save(&mut s, name);
        s.call("finish", json!({"summary": "x"}));
    }
    for (name, env) in [("pointer-capturable", &[("CLAUDIVE_CAPTURABLE", "1")][..]), ("pointer-normal", &[])] {
        let mut s = Server::with(&exe(), &[], env);
        s.call("screenshot", json!({"window": "DC Cover Form"}));
        let r = s.call("click", json!({"x": 400, "y": 300, "observe": "none"}));
        check(!r.err, "a click ran", &r.text);
        sleep(0.5);
        save(&mut s, name);
        s.call("finish", json!({"summary": "x"}));
    }
}

/// Windows' "Hide pointer while typing" hides the pointer after key presses; during a task the server wakes it and puts it
/// back to the exact point. With the wake switched off the pointer must be hidden, which shows that the test can see the bug.
pub fn pointer(_: &Pick) {
    let _home = Home::open();
    let mut vanish = 0i32;
    let _ = unsafe { SystemParametersInfoW(SYSTEM_PARAMETERS_INFO_ACTION(0x1020), 0, Some(&mut vanish as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    if vanish == 0 {
        return skip("'Hide pointer while typing' is off on this PC, so there is nothing to wake");
    }
    let scope = Notepad::new();
    let mut s = Server::start(&exe());
    let np = scope.open(&mut s);
    s.close(); // no finish: the real terminal must not come to the front before keys are sent
    let guard = "if active_window().contains(\"Claude\") || active_window().contains(\"Terminal\") { throw \"not notepad\"; } ";
    for (label, env, awake) in [("wake on", &[][..], true), ("wake off", &[("CLAUDIVE_NO_POINTER_WAKE", "1")][..], false)] {
        let mut s = Server::with(&exe(), &[], env);
        let after = |s: &mut Server, what: &str, act: &mut dyn FnMut(&mut Server) -> Reply| {
            for _ in 0..3 {
                nudge(3); // visible again, as with a real mouse
                sleep(0.05);
            }
            set_cursor(700, 520);
            sleep(0.1);
            let before = cursor_info().1;
            require_fg(np);
            act(s);
            let (showing, at) = cursor_info();
            if awake {
                check(showing && at == before, format!("{label}: {what}: showing and not moved"), format!("{showing} {before:?} {at:?}"));
            } else if what != "a script's ctrl+a" {
                // (a shortcut types no character, so Windows does not hide the pointer for it)
                check(!showing, format!("{label}: {what}: hidden"), "");
            }
        };
        for k in ["q", "w", "e"] {
            s.focus(&format!("#{np}"));
            sleep(0.3);
            after(&mut s, &format!("key {k}"), &mut |s| s.call("press_keys", json!({"keys": [k], "observe": "none"})));
        }
        after(&mut s, "type_text", &mut |s| s.call("type_text", json!({"text": "ab", "observe": "none"})));
        after(&mut s, "a script's keys", &mut |s| s.script(&format!("{guard}press_keys(\"r\"); press_keys(\"t\"); type_text(\"yu\");")));
        after(&mut s, "a script's ctrl+a", &mut |s| s.script(&format!("{guard}press_keys(\"ctrl+a\");")));
        check(s.call("status", json!({})).has("task active"), format!("{label}: the task was active all along"), "");
    }
    let mut s = Server::start(&exe());
    check(scope.close(&mut s), "Notepad is emptied and closed", "");
}

/// Keeps every CPU busy until it is dropped.
struct Busy(Arc<AtomicBool>);

impl Busy {
    fn new() -> Busy {
        let stop = Arc::new(AtomicBool::new(false));
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            let s = stop.clone();
            std::thread::spawn(move || while !s.load(Ordering::Relaxed) { std::hint::spin_loop() });
        }
        Busy(stop)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Shortcuts inside run_script must behave like the same chord in a press_keys call. A chord released within 20 ms could reach
/// a busy WinUI app as the plain key ("ctrl+a" typed an "a").
pub fn keys(pick: &Pick) {
    let _home = Home::open();
    // refuses to run when the AI's own window or a terminal is in front
    const GUARD: &str = "let w = active_window(); if w.contains(\"Claude\") || w.contains(\"Terminal\") || w.contains(\"PowerShell\") { throw \"wrong window: \" + w; } ";
    let scope = Notepad::new();
    let mut s = Server::start(&exe());
    let np = scope.open(&mut s);
    let empty = |s: &mut Server| {
        press(s, &["ctrl+a"], np);
        press(s, &["delete"], np);
    };
    let script = |s: &mut Server, code: &str| {
        require_fg(np);
        s.script(&format!("{GUARD}{code}"))
    };
    empty(&mut s);
    if pick.wants("chords") {
        section("chords in Notepad");
        for (code, what) in [
            ("type_text(\"hello world\"); press_keys(\"ctrl+a\"); type_text(\"X\"); read_text()", "press_keys(\"ctrl+a\") selects all"),
            ("type_text(\"hello world\"); press_keys([\"ctrl\", \"a\"]); type_text(\"X\"); read_text()", "press_keys([\"ctrl\", \"a\"]) too"),
            ("type_text(\"some more text\"); press_keys(\"CTRL+A\"); type_text(\"X\"); read_text()", "chord names in any case"),
        ] {
            let r = script(&mut s, code);
            check(!r.err && value(&r.text) == "X", what, &r.text);
        }
        // focus_window once tapped Alt before switching, which left the new window in menu mode: the next chord came as a letter
        let other = Window::open("box", "DC Other Form", &["", "900", "300"]);
        let mut bad = 0;
        for _ in 0..10 {
            s.focus(&format!("#{np}"));
            let code = format!("focus_window(\"DC Other Form\"); focus_window(\"#{np}\"); if !active_window().contains(\"Notepad\") {{ throw \"not notepad\"; }} type_text(\"hello world\"); press_keys(\"ctrl+a\"); type_text(\"X\"); read_text()");
            bad += (value(&script(&mut s, &code).text) != "X") as u32;
            empty(&mut s);
        }
        check(bad == 0, "ctrl+a right after focus_window works every time (10 runs)", format!("{bad} failed"));
        drop(other);
        s.focus(&format!("#{np}"));
        let r = script(&mut s, "press_keys(\"ctrl+shift+s\"); sleep(1200); active_window()");
        check(!r.err && r.text.rsplit("Returned:").next().unwrap_or("").contains("Save"), "ctrl+shift+s opens the Save as dialog", tail(&r.text, 160));
        if fg_title().contains("Save") {
            s.call("press_keys", json!({"keys": ["escape"], "observe": "none"}));
            sleep(0.6);
        }
        press(&mut s, &["ctrl+a"], np);
        s.call("type_text", json!({"text": "tab-one", "observe": "none"}));
        press(&mut s, &["ctrl+n"], np);
        sleep(0.8);
        if fg() == np {
            s.call("type_text", json!({"text": "tab-two", "observe": "none"}));
            let a = script(&mut s, "press_keys(\"ctrl+tab\"); sleep(700); let a = read_text(); a").text;
            let b = script(&mut s, "press_keys([\"ctrl\", \"tab\"]); sleep(700); let a = read_text(); a").text;
            check(value(&a) == "tab-one" && value(&b) == "tab-two", "ctrl+tab switches tabs, in both forms", format!("{:?} {:?}", value(&a), value(&b)));
            empty(&mut s);
            press(&mut s, &["ctrl+w"], np);
            sleep(0.6);
        } else {
            skip("ctrl+tab: this Notepad opens a new window instead of a tab");
        }
        empty(&mut s);
    }
    if pick.wants("altf4") {
        section("alt+F4 on a window of this test");
        for (form, chord) in [("string", "\"alt+F4\""), ("array", "[\"alt\", \"F4\"]")] {
            let w = Window::open("box", "DC Altf4 Target", &["", "420", "300"]);
            let r = s.script(&format!("focus_window(\"DC Altf4 Target\"); if !active_window().contains(\"DC Altf4 Target\") {{ throw \"not the test window\"; }} press_keys({chord}); wait_gone(\"DC Altf4 Target\", #{{scope: \"window\", timeout: 4}})"));
            check(!is_window(w.hwnd), format!("the {form} form closes it"), &r.text);
        }
    }
    if pick.wants("load") {
        section("ctrl+a with every CPU busy (then the old key sequence, for comparison)");
        s.close();
        let busy = Busy::new();
        for (label, env) in [("new keys", &[][..]), ("old keys", &[("CLAUDIVE_LEGACY_KEYS", "1")][..])] {
            let mut s = Server::with(&exe(), &[], env);
            let mut ok = 0;
            for _ in 0..12 {
                s.focus(&format!("#{np}"));
                ok += (value(&script(&mut s, "type_text(\"hello world\"); press_keys(\"ctrl+a\"); type_text(\"X\"); read_text()").text) == "X") as u32;
                empty(&mut s);
            }
            println!("     {label}: {ok} of 12");
            check(ok == 12 || label == "old keys", "the new key sequence works every time", format!("{ok} of 12"));
        }
        drop(busy);
        s = Server::start(&exe());
    }
    check(scope.close(&mut s), "Notepad is emptied and closed", "");
}

/// OCR, find, the click fallback and run_script.
pub fn ocr(pick: &Pick) {
    let _home = Home::open();
    const FORM: &str = "DC OCR Test Form";
    let tmp = Temp::new("ocr");
    let me = std::env::current_exe().unwrap();
    let mark = tmp.join("marks.txt");
    let marks = || read(&mark).split_whitespace().map(String::from).collect::<Vec<_>>();
    let last = || marks().pop().unwrap_or_default();
    let form = Window::from(&me, "painted", FORM, &[], &[("CLAUDIVE_TEST_MARK", &mark.to_string_lossy())]);
    let mut s = Server::start(&exe());
    let r = s.call("screenshot", json!({"window": FORM}));
    check(!r.err && r.images == 1, "a screenshot of the form", &r.text);
    let find = |s: &mut Server, a: Value| s.call("find_text", a);

    if pick.wants("read") {
        section("read: text that UI Automation can't see");
        let r = s.call("list_elements", json!({}));
        check(!r.has("Launch Rocket") && r.has("Real Button"), "UI Automation sees the real button, not the painted text", &r.text);
        let r = find(&mut s, json!({"text": "Launch Rocket"}));
        check(!r.err && r.has("1 match") && r.has("\"Launch Rocket\""), "find_text finds it", &r.text);
        let r = find(&mut s, json!({"text": "launch rocket"}));
        check(r.has("1 match") && r.has("cached"), "in any case; the same picture is not read twice", &r.text);
        let r = find(&mut s, json!({"text": "Status: idle"}));
        check(r.has("1 match"), "a phrase of two words", &r.text);
        let r = find(&mut s, json!({"text": r"Abort\s+Mission", "match": "regex"}));
        check(r.has("1 match"), "a regular expression", &r.text);
        let r = find(&mut s, json!({"text": "Confirm", "match": "exact"}));
        check(r.has("2 match"), "exact finds both Confirm labels", &r.text);
        let r = find(&mut s, json!({"text": "no such words anywhere"}));
        check(r.has("No on-screen text matches") && r.has("OCR read:"), "no match says what was read", &r.text);
        let r = s.call("find", json!({"target": "Launch Rocket"}));
        check(r.has("found via on-screen text (OCR)"), "find falls back to OCR", &r.text);
        let r = s.call("find", json!({"target": "Real Button"}));
        check(r.has("found via UI Automation"), "find prefers UI Automation", &r.text);
        let r = s.call("find", json!({"target": "zzz no such thing"}));
        check(r.has("Nothing found") && r.has("Tried:") && r.has("screenshot"), "find says what was tried", &r.text);
    }
    if pick.wants("click") {
        section("click: click_text, and click_element's way to OCR");
        let r = s.call("click_text", json!({"text": "Launch Rocket", "window": FORM}));
        check(!r.err && last() == "rocket" && r.has("found via on-screen text (OCR)"), "click_text clicks the painted button", format!("{:?} {}", marks(), r.text));
        check(r.text.to_lowercase().contains("screen changed"), "the result says that the screen changed", &r.text);
        let r = find(&mut s, json!({"text": "rocket clicked"}));
        check(r.has("1 match"), "the app's own status agrees", &r.text);
        let r = s.call("click_element", json!({"target": "Abort Mission"}));
        check(!r.err && last() == "abort" && r.has("found via on-screen text (OCR)"), "click_element falls back to OCR", format!("{:?} {}", marks(), r.text));
        let r = s.call("click_element", json!({"target": "Real Button"}));
        check(!r.err && last() == "real" && r.has("found via UI Automation"), "click_element uses UI Automation for a real control", format!("{:?} {}", marks(), r.text));
        let n = marks().len();
        let r = s.call("click_text", json!({"text": "Confirm"}));
        check(r.err && r.has("2 places match") && marks().len() == n, "click_text with two matches lists them and clicks nothing", &r.text);
        let r = s.call("click_element", json!({"target": "Confirm"}));
        check(r.err && r.has("2 times") && marks().len() == n, "click_element too", &r.text);
        let r = s.call("click_text", json!({"text": "Confirm", "nth": 2}));
        check(!r.err && last() == "confirm2", "nth=2 clicks the second", format!("{:?} {}", marks(), r.text));
        let r = s.call("click_element", json!({"target": "zzz no such thing"}));
        check(r.err && r.has("Tried:") && r.has("UI Automation") && r.has("OCR"), "a failure says what was tried", &r.text);
        let r = s.steps(json!([{"action": "click_element", "name": "Launch Rocket"}]));
        check(r.has("found via on-screen text (OCR)") && last() == "rocket", "run_actions falls back to OCR too", format!("{:?} {}", marks(), r.text));
        let mut wait = |what: &str, args: Value, needles: &[&str]| {
            let r = s.steps(json!([args]));
            check(needles.iter().all(|n| r.has(n)), what, &r.text);
        };
        wait("wait_for source=ocr", json!({"action": "wait_for", "name": "rocket clicked", "scope": "element", "source": "ocr", "timeout": 5}), &["found", "OCR"]);
        wait("wait_for falls back to OCR", json!({"action": "wait_for", "name": "rocket clicked", "scope": "any", "timeout": 5}), &["found", "OCR"]);
        wait("wait_for source=uia does not", json!({"action": "wait_for", "name": "rocket clicked", "scope": "element", "source": "uia", "timeout": 1}), &["FAILED"]);
        wait("wait_gone source=ocr", json!({"action": "wait_gone", "name": "text that is not there", "scope": "element", "source": "ocr", "timeout": 3}), &["is gone"]);
    }
    if pick.wants("script") {
        scripts(&mut s, &marks);
    }
    if pick.wants("corner") {
        section("corner: the pointer in a screen corner stops a script");
        s.call("screenshot", json!({"window": FORM}));
        let q = s.start_call("run_script", json!({"script": "loop { sleep(100); }", "timeout_s": 60, "observe": "none"}), json!({}));
        sleep(1.2);
        set_cursor(0, 0);
        let r = q.reply(10.0);
        check(r.err && r.has("screen corner"), "it stops", &r.text);
        set_cursor(400, 400);
        sleep(0.5);
        s.call("screenshot", json!({"window": FORM})); // a stopped task needs a fresh look
    }
    if pick.wants("forbidden") {
        section("forbidden: a program of the forbidden list");
        let _w = Window::from(&tmp.exe(&me, "keepassxc.exe"), "box", "DC Forbidden Test Window", &["secret vault text"], &[]);
        let r = s.call("list_apps", json!({}));
        check(r.has("keepassxc.exe") && !r.has("DC Forbidden Test Window"), "list_apps shows the program and hides the title", &r.text);
        // it is not found by its title at all, so the answer is that there is no such window
        let refused = |r: &Reply| r.has("refusing to control keepassxc.exe") || r.has("No open window with");
        for (what, code) in [
            ("typing into it", "screenshot(#{window: \"DC Forbidden Test Window\"});\ntype_text(\"hello\");"),
            ("clicking in it", "screenshot(#{window: \"DC Forbidden Test Window\"});\nclick(50, 50);"),
            ("reading it with OCR", "let r = find_text(\"secret\", #{window: \"DC Forbidden Test Window\"});"),
        ] {
            let r = s.script(code);
            check(r.has("SCRIPT FAILED") && refused(&r), format!("a script: {what} is refused"), &r.text);
        }
        let r = find(&mut s, json!({"text": "secret", "window": "DC Forbidden Test Window"}));
        check(r.err && refused(&r), "find_text on it is refused", &r.text);
    }
    if pick.wants("times") {
        section("times on this PC");
        s.focus(FORM);
        for (label, a) in [("the form", json!({"text": "Launch Rocket", "window": FORM})), ("monitor 1", json!({"text": "Launch Rocket", "monitor": 1}))] {
            for k in 1..=2 {
                let t = Instant::now();
                find(&mut s, a.clone());
                println!("     find_text on {label}, call {k}: {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }
    s.close();
    drop(form);
    if pick.wants("notepad") {
        section("notepad: OCR in a real app");
        let scope = Notepad::new();
        let mut s = Server::start(&exe());
        let np = scope.open(&mut s);
        let id = format!("#{np}");
        s.call("screenshot", json!({"window": id}));
        require_fg(np);
        s.call("type_text", json!({"text": "OCR reads this sentence in Notepad", "observe": "none"}));
        sleep(0.5);
        let r = find(&mut s, json!({"text": "this sentence in Notepad", "window": id}));
        check(r.has("1 match"), "find_text", &r.text);
        let r = s.call("find", json!({"target": "this sentence in Notepad"}));
        check(r.has("found via"), "find", &r.text);
        let r = s.call("click_element", json!({"target": "sentence in Notepad", "observe": "none"}));
        check(!r.err && r.has("found via"), "click_element", &r.text);
        s.call("screenshot", json!({"window": id}));
        s.call("click", json!({"x": 420, "y": 500, "observe": "none"})); // into the editor: the click above may have hit the tab
        check(scope.close(&mut s), "Notepad is emptied and closed", "");
    }
}

fn scripts(s: &mut Server, marks: &dyn Fn() -> Vec<String>) {
    section("script: run_script");
    let before = marks().len();
    let r = s.call_for(
        "run_script",
        json!({"script": r#"
screenshot(#{window: "DC OCR Test Form"});
let clicked = 0;
for label in ["Launch Rocket", "Abort Mission", "Nonexistent Label"] {
    let r = find_text(label);
    if r.found {
        click(r.cx, r.cy);
        clicked += 1;
        log(`${label} at ${r.cx},${r.cy}`);
    } else {
        log(`${label}: not found`);
    }
}
let f = find("Real Button");
log(`real button via ${f.method}`);
clicked
"#}),
        90.0,
    );
    check(!r.err && r.has("Script finished") && r.has("Returned: 2"), "a loop with a branch on find_text", &r.text);
    check(r.images == 1, "screenshot() added one picture", r.images.to_string());
    check(marks()[before..] == ["rocket", "abort"], "the two labels found were clicked", format!("{:?}", &marks()[before..]));
    check(r.has("Nonexistent Label: not found") && r.has("real button via uia"), "the log lines are there", &r.text);
    check(r.has("Active window now"), "and the final observation", &r.text);

    let mut fails = |what: &str, code: &str, needles: &[&str]| {
        let t = Instant::now();
        let r = s.call_for("run_script", json!({"script": code, "timeout_s": 20, "observe": "none"}), 90.0);
        check(needles.iter().all(|n| r.text.to_lowercase().contains(&n.to_lowercase())), format!("{what} ({:.1} s)", t.elapsed().as_secs_f64()), &r.text);
        r
    };
    fails("an error names its line", "let a = 1;\nlet b = 2;\nclick_element(\"zzz nothing here\");\nlet c = 3;", &["SCRIPT FAILED at line 3", "Nothing found"]);
    fails("a syntax error too", "let a = 1;\nlet b = a + ;\n", &["SCRIPT FAILED at line 2", "syntax"]);
    fails("an unknown function: the line and the log so far", "log(\"before\");\nundefined_function(1);", &["SCRIPT FAILED at line 2", "before"]);
    fails("try and catch", "try { click_element(\"zzz nothing here\"); } catch (e) { log(\"caught\"); }\n\"done\"", &["Script finished", "caught", "Returned: done"]);
    fails("an endless calculation hits the operation limit", "let i = 0;\nwhile true { i += 1; }", &["SCRIPT FAILED at line 2", "operation limit"]);
    fails("endless recursion is stopped", "fn f(n) { f(n + 1) }\nf(0)", &["SCRIPT FAILED", "depth"]);
    fails("a string that grows without end", "let s = \"x\";\nfor i in 0..40 { s += s; }\ns.len", &["SCRIPT FAILED", "too large"]);
    fails("eval is off", "eval(\"1+1\")", &["SCRIPT FAILED"]);
    let r = fails("at most 3 screenshots", "screenshot(); screenshot(); screenshot(); screenshot();", &["SCRIPT FAILED", "at most 3"]);
    check(r.images == 3, "...and the three are there", r.images.to_string());
    let t = Instant::now();
    let r = s.call("run_script", json!({"script": "loop { sleep(200); }", "timeout_s": 2, "observe": "none"}));
    check(r.has("SCRIPT FAILED") && r.has("timed out") && t.elapsed().as_secs_f64() < 6.0, "timeout_s ends an endless script", &r.text);

    s.notes();
    s.start_call("run_script", json!({"script": "sleep(10); sleep(10); sleep(10); active_window();", "observe": "none"}), json!({"progressToken": "p1"})).reply(30.0);
    let p: Vec<f64> = s.notes().iter().filter(|m| m["method"] == "notifications/progress").filter_map(|m| m["params"]["progress"].as_f64()).collect();
    check(p == [1.0, 2.0, 3.0, 4.0], "one progress notification per action", format!("{p:?}"));
    let q = s.start_call("run_script", json!({"script": "loop { sleep(100); }", "timeout_s": 60, "observe": "none"}), json!({}));
    sleep(1.5);
    let t = Instant::now();
    s.cancel(q.id);
    let r = s.call_for("status", json!({}), 10.0);
    check(!r.err && t.elapsed().as_secs_f64() < 3.0, "a cancelled script stops at once", format!("{:.1} s", t.elapsed().as_secs_f64()));
    check(q.get(1.5).is_none(), "and gets no response", "");
}
