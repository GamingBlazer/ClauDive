//! ClauDive MCP server for Windows, in Rust.
//!
//! Tool names and arguments stay stable between versions, so existing MCP clients and the user's
//! instructions need no changes.

mod actions;
mod adapter;
mod apps;
mod background;
mod bench;
mod broker;
mod capture;
mod client;
mod ear;
mod finder;
mod guards;
mod home;
mod hooks;
mod input;
mod ipc;
mod live;
mod mcp;
mod observe;
mod ocr;
mod overlay;
mod panel;
mod pointer;
mod script;
mod session;
mod app;
mod sync;
mod settle;
mod speech;
mod tools;
mod uia;
mod win;

/// config.json next to the exe: accentColor, clientColors, strings, apps.allowed, homeApp.
pub fn config() -> &'static serde_json::Value {
    static C: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("config.json")))
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(serde_json::json!({}))
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("turn-ended") {
        // For a client's Stop hook: touch the turn-ended file next to this exe and leave at once. No hooks,
        // no indicator, no cursor scheme: just the file.
        let code = session::touch_turn_ended();
        if broker::live_enabled() {
            adapter::notify_turn_ended();
        }
        std::process::exit(code);
    }
    // The shared engine and its clients. Without `live.enabled` in config.json this exe behaves exactly as before: one plain
    // stdio server per client.
    match args.get(1).map(String::as_str) {
        None if broker::live_enabled() => std::process::exit(adapter::run("mcp")),
        Some("--speak") => {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            std::process::exit(speech::run());
        }
        Some("--listen") => {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            std::process::exit(ear::run());
        }
        Some("--arrow-guard") => {
            overlay::arrow_guard(args.get(2).and_then(|p| p.parse().ok()).unwrap_or(0));
            std::process::exit(0);
        }
        Some("--adapter") => std::process::exit(adapter::run("mcp")),
        Some("--bridge") => match args.get(2).map(String::as_str) {
            Some(role @ ("host" | "executor")) => std::process::exit(adapter::run(role)),
            _ => std::process::exit(2),
        },
        Some("--live-host") => std::process::exit(live::run()),
        Some("live") => {
            let params = args.get(3).map(|p| serde_json::from_str(p).unwrap_or_else(|_| serde_json::json!({"text": p}))).unwrap_or(serde_json::json!({}));
            std::process::exit(adapter::once(args.get(2).map(String::as_str).unwrap_or("status"), params));
        }
        _ => {}
    }
    if args.get(1).map(String::as_str) == Some("--cursor-manager") {
        // the watchdog of older builds: a no-op that only reloads the cursor scheme
        overlay::cursor_manager(args.get(2).and_then(|p| p.parse().ok()).unwrap_or(0));
        return;
    }
    if args.get(1).map(String::as_str) == Some("--console-owner") {
        // helper of home::resolve: runs without a console so that AttachConsole can attach
        home::console_owner_main(args.get(2).map(String::as_str).unwrap_or(""));
        return;
    }
    unsafe {
        // Physical pixels everywhere (screenshots, UI Automation rectangles, clicks), before any
        // DPI-dependent call is made.
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        // WinRT (capture) and COM (UI Automation, shell) on this thread.
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let _ = windows::Win32::Media::timeBeginPeriod(1); // even 8 ms glide steps
    }
    if args.get(1).map(String::as_str) == Some("app") {
        std::process::exit(app::run(args.iter().any(|a| a == "--detached")));
    }
    let engine = args.get(1).map(String::as_str) == Some("--engine");
    if !engine {
        home::init(); // the engine looks at each client's parents instead
    }
    if let Some(list) = config().pointer("/apps/allowed").and_then(|v| v.as_array()) {
        *guards::ALLOWED.lock().unwrap() = list.iter().filter_map(|v| v.as_str()).map(|s| s.to_lowercase()).collect();
    }
    // Older builds swapped the system cursors for a blank one while a task ran; if one of them died
    // mid-task the cursors stayed invisible. Nothing here changes them any more; reload the scheme once.
    overlay::restore_cursors();
    hooks::start();
    overlay::start();
    guards::reset_baseline();
    if args.get(1).map(String::as_str) == Some("ocr-bench") {
        let Some(path) = args.get(2) else {
            eprintln!("usage: claudive.exe ocr-bench <image.png> [--repeat N] [--find TEXT]");
            std::process::exit(2);
        };
        let repeat = args.iter().position(|a| a == "--repeat").and_then(|i| args.get(i + 1)).and_then(|n| n.parse().ok()).unwrap_or(3usize);
        let find = args.iter().position(|a| a == "--find").and_then(|i| args.get(i + 1)).map(String::as_str);
        std::process::exit(ocr::bench_file(path, repeat, find));
    }
    if args.get(1).map(String::as_str) == Some("overlay-demo") {
        overlay::demo();
        return;
    }
    let registry = tools::registry();
    if args.get(1).map(String::as_str) == Some("bench") {
        let Some(path) = args.get(2) else {
            eprintln!("usage: claudive.exe bench <calls.json> [--repeat N] [--show]");
            std::process::exit(2);
        };
        let repeat = args.iter().position(|a| a == "--repeat").and_then(|i| args.get(i + 1)).and_then(|n| n.parse().ok()).unwrap_or(1usize).max(1);
        let code = bench::run(path, repeat, &registry, args.iter().any(|a| a == "--show"));
        std::process::exit(code);
    }
    if engine {
        std::process::exit(broker::run(registry));
    }
    mcp::serve(registry);
}
