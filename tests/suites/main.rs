//! The tests that run the real program.
//!
//!   cargo test --test suites                          protocol, style and broker: nothing is clicked or typed
//!   cargo test --test suites -- <suite> [sections]    one suite, or only some sections of it
//!   cargo test --test suites -- all                   every suite, except the three that use a Claude plan
//!
//! The other suites open windows of their own, move the real mouse and type: leave mouse and keyboard alone while they run.
//! CLAUDIVE_EXE tests another build (for example the release one); CLAUDIVE_DEBUG_EXE names the debug build for the sections
//! that need the test hooks, which only a debug build has.

mod desktop;
mod home;
mod kit;
mod live;
mod protocol;
mod security;
mod window;

use std::panic::{catch_unwind, AssertUnwindSafe};

type Suite = (&'static str, fn(&Pick), &'static str);

const SUITES: &[Suite] = &[
    ("protocol", protocol::protocol, "MCP over stdio: both protocol versions, cancelling, progress"),
    ("style", protocol::style, "colour and name of the connected client"),
    ("broker", live::broker, "the shared engine: several clients, direct stop, disconnects, live tasks"),
    ("boxguard", live::box_guard, "the task box takes nothing from other programs"),
    ("look", desktop::look, "pictures of the indicator and the pointer halo over a white window"),
    ("match", desktop::matching, "windows found by name"),
    ("notepad", desktop::notepad, "a whole small task in Notepad"),
    ("background", desktop::background, "input without mouse or focus"),
    ("completion", desktop::completion, "how a task ends: back to the home window, or not (90 s)"),
    ("cursor", desktop::arrow_stays, "the Windows arrow stays visible whatever happens to the server"),
    ("pointer", desktop::pointer, "the pointer is woken while typing"),
    ("arrow", live::arrow, "one pointer, not two"),
    ("keys", desktop::keys, "key chords inside scripts, also with every CPU busy"),
    ("ocr", desktop::ocr, "text on screen, clicks on it, and run_script"),
    ("home", home::home, "the AI app's own window: found, returned to, never read"),
    ("hostguard", home::guard, "nothing is ever sent to the AI app's own window"),
    ("security", security::security, "regression tests of the security reviews"),
];

/// These start real Claude sessions with the user's plan, so they only run when named.
const WITH_CLAUDE: &[Suite] = &[
    ("live", live::assistant, "the live assistant: task addition correction question early stop unread pause followup redirect"),
    ("box", live::task_box, "tasks typed into ClauDive's own box: task question addition stop (needs the debug build)"),
    ("parent", live::parent, "an ordinary Claude Code session hands a task over"),
    ("measure", live::measure, "delays, memory and CPU of the live assistant"),
];

/// The sections that were asked for; none means all.
pub struct Pick(Vec<String>);

impl Pick {
    pub fn wants(&self, section: &str) -> bool {
        self.0.is_empty() || self.named(section)
    }

    pub fn named(&self, section: &str) -> bool {
        self.0.iter().any(|s| s == section)
    }
}

fn main() {
    // pixels as they are on the monitor, as the server counts them
    let _ = unsafe { windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--window") => return window::run(&args[1..]),
        Some("--client") => return home::client(&args[1..]),
        Some("--orphan") => return home::orphan(&args[1..]),
        Some("ocr-picture") => {
            let n = |i: usize, d: i32| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(d);
            return window::text_picture(n(1, 2560), n(2, 1440), args.get(3).map_or("ocr.png".as_ref(), |p| p.as_ref()));
        }
        _ => {}
    }
    let args: Vec<String> = args.into_iter().filter(|a| !a.starts_with("--")).collect();
    let pick = Pick(args.get(1..).unwrap_or_default().to_vec());
    let run: Vec<&Suite> = match args.first().map(String::as_str) {
        None => SUITES[..3].iter().collect(),
        Some("all") => SUITES.iter().collect(),
        Some(name) => SUITES.iter().chain(WITH_CLAUDE).filter(|s| s.0 == name).collect(),
    };
    if run.is_empty() {
        println!("suites:");
        for (name, _, what) in SUITES.iter().chain(WITH_CLAUDE) {
            println!("  {name:11} {what}");
        }
        std::process::exit(2);
    }
    let mut bad = Vec::new();
    for (name, f, _) in run {
        println!("\n=== {name}");
        let before = kit::counts().1;
        if catch_unwind(AssertUnwindSafe(|| f(&pick))).is_err() {
            kit::check(false, format!("{name} ended early"), "see the message above");
        }
        if kit::counts().1 > before {
            bad.push(*name);
        }
    }
    let (done, failed) = kit::counts();
    println!("\n{}: {} of {done} checks passed{}", if failed == 0 { "ALL OK" } else { "FAILED" }, done - failed, if bad.is_empty() { String::new() } else { format!(" (failures in: {})", bad.join(", ")) });
    std::process::exit((failed > 0) as i32);
}
