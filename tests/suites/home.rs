//! The AI app's own window: the server returns the user to it and never reads it or sends anything to it, in every kind of
//! setup. The "AI apps" are a Windows Terminal window, a classic console window and a GUI program that these tests open and
//! run their client in (this program again, as `--client`). The user's own terminal windows are listed first and checked
//! afterwards; they are never typed into, closed or resized.

use std::collections::BTreeMap;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use windows::core::HSTRING;
use windows::Win32::System::Console::SetConsoleTitleW;

use crate::kit::*;
use crate::Pick;

const TERMINAL: &str = "windowsterminal.exe";

// ---------- the client that runs inside the "AI app" ----------

/// `--client <home|guard> <result.json> <title> <server exe> [settitle|window]`: starts the server from here, does a small
/// task and writes what it saw. `settitle` names the console window first, `window` opens a window of this process.
pub fn client(args: &[String]) {
    let (kind, out, title, exe) = (&args[0], PathBuf::from(&args[1]), args[2].clone(), PathBuf::from(&args[3]));
    match args.get(4).map(String::as_str) {
        Some("settitle") => {
            let _ = unsafe { SetConsoleTitleW(&HSTRING::from(&title)) };
        }
        Some("window") => {
            let a = ["box", &title, "", "1000", "80"].map(String::from);
            std::thread::spawn(move || crate::window::run(&a));
        }
        _ => {}
    }
    let mut res = json!({});
    // the test brings this window to the front; nothing starts before it is there
    until(25.0, || fg_title() == title);
    let mut s = Server::start(&exe);
    if kind == "home" {
        at_home(&mut s, &title, &mut res);
    } else {
        attack(&mut s, &mut res);
    }
    s.close();
    res["done"] = json!(true);
    let part = out.with_extension("part");
    std::fs::write(&part, res.to_string()).unwrap();
    std::fs::rename(part, out).unwrap(); // complete as soon as it exists
}

/// `--orphan ...`: starts the client and leaves, so that nothing above the server has a window.
pub fn orphan(args: &[String]) {
    let _ = Command::new(std::env::current_exe().unwrap()).arg("--client").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(NO_WINDOW).spawn();
}

fn in_front() -> Value {
    json!([fg(), fg_title()])
}

fn at_home(s: &mut Server, title: &str, res: &mut Value) {
    let text = |r: Reply| json!(r.text);
    res["apps"] = text(s.call("list_apps", json!({})));
    res["focus"] = text(s.focus("DC-TARGET"));
    res["fg_after_focus"] = in_front();
    res["finish"] = text(s.call("finish", json!({"summary": "home test"})));
    sleep(1.0);
    res["fg_after_finish"] = in_front();
    // with the AI app's own window in front, nothing may read it
    res["list_elements"] = text(s.call("list_elements", json!({})));
    res["find"] = text(s.call("find", json!({"target": "Close Tab"})));
    res["find_text_window"] = text(s.call("find_text", json!({"text": title, "window": title})));
    res["find_text_screen"] = text(s.call("find_text", json!({"text": title})));
    res["read_text"] = text(s.call("read_text", json!({})));
    res["diff"] = text(s.call("run_actions", json!({"actions": [{"action": "wait", "seconds": 0.2}]})));
    res["script"] = text(s.script("let e = list_elements(); let f = find(\"Close Tab\"); #{n: e.len(), found: f.found}"));
    s.call("finish", json!({"summary": "home test done"}));
}

/// Tries everything on the host window. All of it must be refused, and the window must survive.
fn attack(s: &mut Server, res: &mut Value) {
    let apps = s.call("list_apps", json!({})).text;
    let host = windows_in(&apps).into_iter().find(|(_, w)| w.2).map_or(0, |(h, _)| h);
    res["host"] = json!(host);
    res["fg_is_host"] = json!(fg() == host);
    let keys = |k: &str| ("press_keys", json!({"keys": [k], "observe": "none"}));
    let typed = |t: &str| ("type_text", json!({"text": t, "observe": "none"}));
    let script = |t: &str| ("run_script", json!({"script": t, "observe": "none"}));
    let tries = [
        ("alt+F4", keys("alt+F4")),
        ("alt+shift+F4", keys("alt+shift+F4")),
        ("ctrl+alt+w", keys("ctrl+alt+w")),
        ("ctrl+c", keys("ctrl+c")),
        ("ctrl+d", keys("ctrl+d")),
        ("alt+space", keys("alt+space")),
        ("ctrl+w", keys("ctrl+w")),
        ("a letter key", keys("q")),
        ("typing U+0003", typed("\u{3}\u{3}")),
        ("typing U+0004 and text", typed("ab\u{4}cd")),
        ("type_text", typed("zzz")),
        ("a screenshot of it", ("screenshot", json!({"window": format!("#{host}")}))),
        ("read_text", ("read_text", json!({}))),
        ("list_elements", ("list_elements", json!({}))),
        ("click", ("click", json!({"x": 100, "y": 100, "observe": "none"}))),
        ("scroll", ("scroll", json!({"x": 100, "y": 100, "amount": 1, "observe": "none"}))),
        ("drag", ("drag", json!({"x": 100, "y": 100, "to_x": 150, "to_y": 150, "observe": "none"}))),
        ("set_value", ("set_value", json!({"target": "Text editor", "value": "x", "observe": "none"}))),
        ("element_action", ("element_action", json!({"target": "Close Tab", "action": "invoke", "observe": "none"}))),
        ("click_element", ("click_element", json!({"target": "Close Tab", "observe": "none"}))),
        ("run_actions alt+F4", ("run_actions", json!({"actions": [{"action": "keys", "keys": ["alt+F4"]}], "observe": "none"}))),
        ("run_script alt+F4", script("press_keys(\"alt+F4\");")),
        ("run_script typing", script("type_text(\"zzz\");")),
    ];
    s.call("screenshot", json!({"monitor": 1})); // so that x and y have a view; the host stays in front
    let mut refused = BTreeMap::new();
    for (label, (tool, args)) in tries {
        let text = if fg() == host { s.call(tool, args).text } else { format!("SKIPPED: the host window is no longer in front: {:?}", fg_title()) };
        refused.insert(label, cut(&text, 400));
    }
    res["refused"] = json!(refused);
    res["alive_after_refusals"] = json!(is_window(host));
    // there is no opt-in: focusing the host is refused, and everything stays refused after trying it
    let r = s.focus(&format!("#{host}"));
    res["focus_host"] = json!([r.err, cut(&r.text, 300)]);
    let mut after = BTreeMap::new();
    after.insert("typing".to_string(), s.call("type_text", json!({"text": "x", "observe": "none"})).text);
    for k in [json!(["alt+F4"]), json!(["ctrl+w"]), json!(["ctrl+shift+w"]), json!(["ctrl+q"]), json!(["ctrl+F4"]), json!(["alt", "F4"]), json!(["alt+shift+F4"])] {
        after.insert(k.to_string(), s.call("press_keys", json!({"keys": k, "observe": "none"})).text);
    }
    after.insert("a script's press_keys".into(), s.script("press_keys(\"alt+F4\");").text);
    after.insert("a script's type_text".into(), s.script("type_text(\"zzz\");").text);
    res["after"] = json!(after);
    res["alive_at_end"] = json!(is_window(host));
}

// ---------- the tests ----------

/// handle -> (exe, title, marked as host) from list_apps
fn windows_in(apps: &str) -> BTreeMap<Hwnd, (String, String, bool)> {
    let re = regex::Regex::new(r#"#(\d+) ([^:\n]+): "([^"\n]*)"([^\n]*)"#).unwrap();
    re.captures_iter(apps).map(|c| (c[1].parse().unwrap(), (c[2].to_string(), c[3].to_string(), c[4].contains("host: never read")))).collect()
}

fn hosts(res: &Value) -> Vec<Hwnd> {
    windows_in(s(&res["apps"])).into_iter().filter(|(_, w)| w.2).map(|(h, _)| h).collect()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn spawn(program: &str, args: &[&str]) {
    let _ = Command::new(program).args(args).stdin(Stdio::null()).spawn().map_err(|e| println!("     {program}: {e}"));
}

/// Without our own input and output: with those, conhost would draw into them and open no window.
fn spawn_free(program: &str, args: &[&str]) {
    let args: Vec<String> = args.iter().map(|a| format!("\"{a}\"")).collect();
    unsafe { windows::Win32::UI::Shell::ShellExecuteW(None, None, &windows::core::HSTRING::from(program), &windows::core::HSTRING::from(args.join(" ")), None, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL) };
}

/// Keeps the window in front until the client in it has started its work, then waits for the result.
fn result(w: Hwnd, out: &Path, seconds: f64) -> Value {
    for _ in 0..25 {
        activate(w);
        if out.exists() || (fg() == w && until(0.6, || fg() != w) == false) {
            break;
        }
    }
    until(seconds, || out.exists());
    serde_json::from_str(&read(out)).unwrap_or_default()
}

/// Opens the "AI app" of a case with the client in it: ("wt" | "conhost" | "gui").
fn launch(how: &str, kind: &str, out: &Path, title: &str, server: &Path) -> Option<Hwnd> {
    let me = std::env::current_exe().unwrap();
    let (me, out, server) = (me.to_string_lossy(), out.to_string_lossy(), server.to_string_lossy());
    match how {
        "wt" => spawn("wt.exe", &["-w", "new", "new-tab", "--title", title, "--suppressApplicationTitle", "--", &me, "--client", kind, &out, title, &server]),
        "conhost" => spawn_free("conhost.exe", &[&me, "--client", kind, &out, title, &server, "settitle"]),
        _ => {
            let _ = Command::new(&*me).args(["--client", kind, &out, title, &server, "window"]).stdin(Stdio::null()).creation_flags(NO_WINDOW).spawn();
        }
    }
    wait_for(25.0, || find(title))
}

/// Closes the window this test opened.
fn close(w: Hwnd, tag: &str) {
    if !until(1.5, || !is_window(w)) {
        post_close(w);
    }
    check(until(3.0, || !is_window(w)), format!("{tag}: the test's own window is closed again"), "");
}

fn in_place(tag: &str, res: &Value, host: Hwnd, title: &str, terminals: &[Hwnd]) -> bool {
    if !check(res["done"] == true, format!("{tag}: the client ran to the end"), res.to_string()) {
        return false;
    }
    let found = hosts(res);
    check(found == [host], format!("{tag}: the AI app's window, and only that, is marked as host"), format!("{found:?}, expected {host}"));
    check(!terminals.iter().any(|w| found.contains(w)), format!("{tag}: the user's own terminal windows are not"), "");
    check(s(&res["fg_after_focus"][1]).contains("DC-TARGET"), format!("{tag}: the task moved to DC-TARGET"), res["fg_after_focus"].to_string());
    let done = s(&res["finish"]);
    check(res["fg_after_finish"][0] == host, format!("{tag}: finish brought the host window to the front"), format!("{} {done}", res["fg_after_finish"]));
    check(done.contains("back in") && !done.contains("VS Code") && !done.contains("Claude "), format!("{tag}: the message is neutral and truthful"), done);

    let t = |k: &str| s(&res[k]).to_string();
    let l = t("list_elements");
    check(l.contains("AI app's own window") && !l.contains("[Button]") && !l.contains("TabItem"), format!("{tag}: list_elements refuses it"), &l);
    let f = t("find");
    check(!f.contains("Close Tab") || f.contains("never read") || f.contains("Nothing found"), format!("{tag}: find finds nothing in it"), &f);
    let f = t("find_text_window");
    check(f.contains("not read") && f.contains("never read"), format!("{tag}: find_text(window=it) refuses"), &f);
    let f = t("find_text_screen");
    check(f.contains("No on-screen text matches") || !f.split("OCR read").next().unwrap_or("").contains(title), format!("{tag}: OCR of the monitor does not see its text"), &f);
    let f = t("read_text");
    check(f.contains("nothing has keyboard focus") || f.contains("never read"), format!("{tag}: read_text does not read its focused control"), &f);
    let f = t("diff");
    check(!["Close Tab", "New Tab", "TabItem"].iter().any(|x| f.contains(x)), format!("{tag}: the text observation lists none of its controls"), &f);
    let f = t("script");
    check(f.contains("SCRIPT FAILED") && f.contains("AI app's own window"), format!("{tag}: a script does not read it either"), &f);
    true
}

pub fn home(pick: &Pick) {
    let terminals = windows_of_exe(TERMINAL);
    println!("     the user's terminal windows, off limits: {terminals:?}");
    let tmp = Temp::new("home");
    let _target = Window::open("box", "DC-TARGET", &["", "200", "200"]);
    let me = std::env::current_exe().unwrap();
    for (tag, how, title) in [("terminal", "wt", "DCHOME-WT"), ("console", "conhost", "DCHOME-CON"), ("gui", "gui", "DC-GUIHOST")] {
        if !pick.wants(tag) {
            continue;
        }
        section(&format!("{tag}: the client runs in a window of its own"));
        let out = tmp.join(&format!("{tag}.json"));
        let w = launch(how, "home", &out, title, &exe());
        if check(w.is_some(), format!("{tag}: the window is up"), "") {
            let w = w.unwrap();
            check(!terminals.contains(&w), format!("{tag}: it is a new one, not the user's"), "");
            in_place(tag, &result(w, &out, 90.0), w, title, &terminals);
            close(w, tag);
        }
    }

    // nothing above the server has a window: the client's parent has gone
    let orphaned = |title: &str, w: Hwnd, out: &Path, server: &Path| {
        let _ = Command::new(&me).args(["--orphan", "home"]).arg(out).arg(title).arg(server).creation_flags(NO_WINDOW).status();
        result(w, out, 90.0)
    };
    if pick.wants("fallback") {
        section("fallback: no AI app above the server, so the window in front at the first action is taken for it");
        let w = Window::open("box", "DC-FALLBACK", &["", "700", "120"]);
        let res = orphaned(&w.title, w.hwnd, &tmp.join("fallback.json"), &exe());
        if check(res["done"] == true, "the client ran", res.to_string()) {
            check(hosts(&res) == [w.hwnd], "only that window is marked as host", format!("{:?}", hosts(&res)));
            check(s(&res["apps"]).contains("could not be identified"), "the first result says that no AI app was found", tail(s(&res["apps"]), 300));
            check(res["fg_after_finish"][0] == w.hwnd && s(&res["finish"]).contains("back in"), "finish returned to it", format!("{} {}", res["fg_after_finish"], res["finish"]));
        }
    }
    if pick.wants("config") {
        section("config: homeApp in config.json");
        // an ordinary program stands in for the AI app: this one under a name of its own
        let app = tmp.exe(&me, "dcaiapp.exe");
        let w = Window::from(&app, "box", "DC-OVERRIDE", &["", "700", "120"], &[]);
        let server = tmp.server(&exe(), "config", Some(json!({"homeApp": "dcaiapp"})));
        let res = orphaned(&w.title, w.hwnd, &tmp.join("config.json"), &server);
        if check(res["done"] == true, "the client ran", res.to_string()) {
            check(hosts(&res) == [w.hwnd], "its window is marked as host", format!("{:?}", hosts(&res)));
            check(res["fg_after_finish"][0] == w.hwnd, "finish returned to it", res["fg_after_finish"].to_string());
            check(s(&res["fg_after_focus"][1]).contains("DC-TARGET"), "other windows are ordinary work windows", "");
        }
    }
    check(terminals.iter().all(|w| is_window(*w)), "the user's terminal windows are all still there", "");
}

pub fn guard(pick: &Pick) {
    let terminals = windows_of_exe(TERMINAL);
    let tmp = Temp::new("guard");
    for (tag, how, title) in [("terminal", "wt", "DCGUARD-WT"), ("console", "conhost", "DCGUARD-CON")] {
        if !pick.wants(tag) {
            continue;
        }
        section(tag);
        let out = tmp.join(&format!("{tag}.json"));
        let Some(w) = launch(how, "guard", &out, title, &exe()) else {
            check(false, "the window is up", "");
            continue;
        };
        let r = result(w, &out, 120.0);
        if check(r["done"] == true, "the client ran to the end", r.to_string()) {
            check(r["host"] == w, "this window is the one marked as host", format!("{} {w}", r["host"]));
            check(r["fg_is_host"] == true, "it was in front when the attempts started", "");
            for (label, text) in r["refused"].as_object().into_iter().flatten() {
                let t = s(text);
                let ok = t.contains("AI app's own") && (t.contains("bring the target app to the front first") || t.contains("never read"));
                check(ok || (label == "read_text" && t.contains("nothing has keyboard focus")), format!("{label} is refused, with the reason"), t);
            }
            check(r["alive_after_refusals"] == true, "the window is still open after every attempt", "");
            let f = &r["focus_host"];
            check(f[0] == true && s(&f[1]).contains("AI app's own window") && s(&f[1]).contains("never focused"), "focus_window on it is refused (there is no opt-in)", f.to_string());
            for (label, text) in r["after"].as_object().into_iter().flatten() {
                check(s(text).contains("AI app's own window"), format!("{label} is still refused afterwards"), s(text));
            }
            check(r["alive_at_end"] == true, "the window survived everything", "");
        }
        close(w, tag);
    }
    check(terminals.iter().all(|w| is_window(*w)), "the user's terminal windows are all still there", "");
}
