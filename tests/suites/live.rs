//! The shared engine and the live assistant. Every run has its own pipe name and its own copy of the exe, so an installed
//! ClauDive is not involved. `broker` clicks and types nothing.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use serde_json::{json, Value};
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::kit::*;
use crate::Pick;

/// A copy of the exe with its config and the environment every process of this run gets.
struct Run {
    exe: PathBuf,
    env: Vec<(String, String)>,
}

/// The engine leaves the key of its pipe behind, for its next start under the same name; a test has no next one.
impl Drop for Run {
    fn drop(&mut self) {
        let end = format!("-{}.key", self.env[0].1);
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("ClauDive");
        for f in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().ends_with(&end)) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

impl Run {
    fn new(tmp: &Temp, name: &str, config: Value) -> Run {
        // servers of v0.3.x that are open on this PC keep their indicator window mapped even when idle and would count as busy
        let others: Vec<String> = processes().iter().filter(|p| p.2 == "desktop-control.exe").map(|p| p.0.to_string()).collect();
        let env = [("CLAUDIVE_LIVE_INSTANCE", format!("test{}-{name}", std::process::id())), ("CLAUDIVE_LIVE_LINGER", "3".into()), ("CLAUDIVE_TEST_IGNORE_PIDS", others.join(","))];
        Run { exe: tmp.server(&exe(), name, Some(config)), env: env.map(|(k, v)| (k.to_string(), v)).to_vec() }
    }

    fn set(&mut self, key: &str, value: impl AsRef<Path>) {
        self.env.push((key.into(), value.as_ref().to_string_lossy().into_owned()));
    }

    fn file(&self, name: &str) -> PathBuf {
        self.exe.with_file_name(name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.exe);
        for (k, _) in std::env::vars().filter(|(k, _)| ["CLAUDE", "ANTHROPIC", "CLAUDIVE_"].iter().any(|p| k.starts_with(p))) {
            c.env_remove(k);
        }
        c.args(args).envs(self.env.iter().cloned());
        c
    }

    fn client(&self, args: &[&str]) -> Server {
        let mut s = Server::spawn(self.command(args));
        s.meta = Some(meta("claude-code"));
        s
    }

    /// A client that is connected (the engine runs).
    fn connected(&self) -> Server {
        let mut s = self.client(&[]);
        s.request("tools/list", json!({}));
        s
    }

    /// `claudive.exe live <method> [params]`, as a hotkey tool would call it.
    fn live(&self, method: &str, params: Option<Value>) -> Value {
        let p = params.map(|p| p.to_string());
        let args: Vec<&str> = ["live", method].into_iter().chain(p.as_deref()).collect();
        let out = std::os::windows::process::CommandExt::creation_flags(&mut self.command(&args), NO_WINDOW).stdin(Stdio::null()).output().expect("the command runs");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| json!({"raw": format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))}))
    }

    fn engine(&self) -> u32 {
        self.live("status", None)["pid"].as_u64().unwrap_or(0) as u32
    }
}

/// Pipes of this test that still exist.
fn engines() -> Vec<String> {
    let mine = format!("test{}-", std::process::id());
    std::fs::read_dir(r"\\.\pipe\").map(|d| d.flatten().map(|f| f.file_name().to_string_lossy().into_owned()).filter(|n| n.contains(&mine)).collect()).unwrap_or_default()
}

fn waiting() -> Value {
    json!({"actions": [{"action": "wait", "seconds": 8}]})
}

fn small() -> Value {
    json!({"size": "small"})
}

fn event(s: &mut Server, kind: &str) -> Value {
    s.note(5.0, |m| m["method"] == "live/event" && m["params"]["event"] == kind).map(|m| m["params"].clone()).unwrap_or_default()
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

pub fn broker(_: &Pick) {
    let tmp = Temp::new("broker");
    let base = |live: Value| json!({"homeApp": "no-such-app.exe", "live": live});
    let run = Run::new(&tmp, "a", base(json!({"enabled": true})));
    let (mut a, mut b) = (run.client(&[]), run.client(&[]));
    let tools = |s: &mut Server| -> Vec<String> { s.request("tools/list", json!({}))["result"]["tools"].as_array().into_iter().flatten().filter_map(|t| t["name"].as_str().map(String::from)).collect() };
    let names = tools(&mut a);
    tools(&mut b);

    section("one engine, one owner");
    let st = run.live("status", None);
    let engine = run.engine();
    check(st["clients"].as_u64() >= Some(3) && engine != 0, "two clients share one engine", st.to_string());
    check(!names.iter().any(|n| n == "live_task") && names.len() == 22, "the 22 tools are there; live_task is not offered while the assistant is off", names.len().to_string());
    let mut times: Vec<f64> = (0..20)
        .map(|_| {
            let t = Instant::now();
            a.call("status", json!({}));
            ms(t)
        })
        .collect();
    times.sort_by(f64::total_cmp);
    println!("     status through adapter and pipe, median: {:.2} ms", times[10]);

    let q = a.start_call("run_actions", waiting(), json!({}));
    sleep(0.7);
    let r = b.call("screenshot", json!({})); // one mouse: this waits for the running call, then is refused
    check(r.err && r.has("in use by another"), "a second session is refused while the first works", &r.text);
    q.reply(20.0);
    let r = b.call("finish", json!({}));
    check(r.err && !run.live("status", None)["owner"].is_null(), "finish of the second session does not end the first one's task", &r.text);
    check(!b.call("status", json!({})).err, "status stays open to everyone", "");
    let r = a.call("finish", json!({}));
    check(!r.err, "the owner finishes", &r.text);
    let t = Instant::now();
    let r = b.call("screenshot", small());
    let usual = ms(t); // what a first look costs on this PC right now
    check(!r.err, "then the second session may work", &r.text);
    b.call("finish", json!({}));

    let r = a.start_call("screenshot", json!({}), json!({"live/generation": 0})).reply(20.0);
    check(r.err && r.has("no longer valid"), "a request from before a stop is refused", &r.text);

    section("sessions and engines that die");
    let _q = a.start_call("run_actions", waiting(), json!({}));
    sleep(0.7);
    a.kill();
    let t = Instant::now();
    let mut r = b.call("screenshot", small());
    while r.err && ms(t) < 6000.0 {
        sleep(0.05);
        r = b.call("screenshot", small());
    }
    check(!r.err && ms(t) < usual + 1500.0, "a session that dies frees the desktop at once", format!("{:.0} ms, a usual look takes {usual:.0} ms: {}", ms(t), cut(&r.text, 80)));

    let q = b.start_call("run_actions", waiting(), json!({}));
    sleep(0.7);
    terminate(run.engine());
    let r = q.reply(20.0);
    check(r.err && r.has("engine stopped"), "a call that runs when the engine dies is answered", &r.text);
    let r = b.call("status", json!({}));
    let now = run.engine();
    check(!r.err && now != 0 && now != engine, "the next call gets a new engine", &r.text);

    section("the direct stop");
    let q = b.start_call("run_actions", waiting(), json!({}));
    sleep(0.7);
    let t = Instant::now();
    let mut c = run.connected();
    check(ms(t) < 2000.0, "a session can connect while another one's call runs", format!("{:.0} ms", ms(t)));
    let t = Instant::now();
    c.request("live/stop", json!({}));
    let ack = ms(t);
    let r = q.reply(20.0);
    check(r.has("STOPPED") && ms(t) - ack < 500.0, "stop interrupts a running call of another session", format!("acknowledged after {ack:.1} ms, ended after {:.0} ms: {}", ms(t), cut(&r.text, 90)));
    let r = b.call("screenshot", json!({}));
    check(r.err && r.text.to_lowercase().contains("stopped"), "after a stop nothing runs", &r.text);
    b.call("finish", json!({}));
    let r = b.call("screenshot", json!({}));
    check(r.err, "finish does not lift the stop", &r.text);
    let r = run.live("resume", None);
    check(r["message"] == "not allowed or unknown", "the command line may not lift the stop", r.to_string());
    check(b.call("screenshot", json!({})).err, "still stopped", "");
    let env: Vec<(&str, &str)> = run.env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (_, out, err) = crate::kit::run(&run.exe, &["--bridge", "host"], &env, 30.0);
    check(!out.contains("live/hello") && err.contains("not the host"), "a host the engine did not start is refused", tail(&err, 150));

    let mut session = 0;
    let _ = unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
    let pipe = format!(r"\\.\pipe\ClauDive-{session}-{}", run.env[0].1);
    let answer = std::fs::OpenOptions::new().read(true).write(true).open(&pipe).and_then(|mut f| {
        f.write_all(b"{\"token\":\"0000\",\"role\":\"control\"}\n")?;
        let mut buf = [0; 200];
        let n = f.read(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    });
    // the pipe must exist (else a wrong name here would pass for a refusal)
    let refused = answer.as_ref().map_or_else(|e| e.kind() != std::io::ErrorKind::NotFound, |a| a.contains("not allowed"));
    check(refused, "another program on the pipe is refused", format!("{answer:?}"));
    b.close();
    c.close();

    section("live tasks, with a stand-in for the assistant");
    until(10.0, || engines().is_empty()); // to the next engine this one is a stranger
    let mut run = Run::new(&tmp, "b", base(json!({"enabled": true, "allowTypedControl": true})));
    let touch = run.file("touch");
    run.set("CLAUDIVE_TEST_TOUCH_FILE", &touch);
    let mut p = run.connected();
    check(tools(&mut p).len() == 23, "live_task is offered besides the 22 tools", "");
    let r = p.call("live_task", json!({"objective": "x"}));
    check(r.err && r.has("ordinary desktop tools"), "no live host: told at once to use the ordinary tools", &r.text);
    let r = run.live("say", Some(json!({"text": "hello"})));
    check(r["message"].as_str().unwrap_or("").contains("no live task"), "words without a live task are not swallowed silently", r.to_string());
    let mut host = run.client(&["--bridge", "host"]);
    check(host.note(8.0, |m| m["method"] == "live/hello").is_some(), "the host says hello", host.log().join(" "));
    let mut ex = run.client(&["--bridge", "executor"]);
    let names = tools(&mut ex);
    check(!names.iter().any(|n| n == "live_task") && names.iter().any(|n| n == "click_element"), "the live session itself has no live_task", names.len().to_string());
    let r = p.call("screenshot", small()); // the session has used the desktop itself, and has not even finished
    check(!r.err, "the session works on the desktop first", &r.text);
    let mut p2 = run.client(&[]);
    let q = p.start_call("live_task", json!({"objective": "open the thing", "context": "c"}), json!({"progressToken": "p1"}));
    let ev = event(&mut host, "task.start");
    let r = p2.call("screenshot", small());
    check(r.err && r.has("in use"), "nobody gets in between the hand-over and the first action", &r.text);
    let r = p2.call_for("live_task", json!({"objective": "another thing"}), 5.0);
    check(r.err && r.has("another task"), "a second live task is refused, not queued", &r.text);
    p2.close();
    check(ev["objective"] == "open the thing", "the host gets the task", ev.to_string());
    let task = ev["task"].clone();
    let r = ex.call("screenshot", small());
    check(r.err && r.has("task is over"), "nothing of an earlier turn runs before the host is ready for the new task", &r.text);
    host.request("live/ready", json!({}));
    let r = ex.call("screenshot", small());
    check(!r.err, "the live session may work", &r.text);
    let ev = event(&mut host, "action");
    check(ev["tool"] == "screenshot" && ev["owner"] == "live", "actions are reported to the host without contents", ev.to_string());
    let r = p.call("screenshot", json!({}));
    check(r.err && r.has("in use"), "the session that handed over may not work meanwhile", &r.text);
    for (tool, args) in [("open_app", json!({"name": "cmd.exe"})), ("open_app", json!({"name": "regedit.exe"})), ("run_script", json!({"script": "open_app(\"mmc.exe\")"}))] {
        let r = ex.call(tool, args.clone());
        check(r.has("runs whatever is typed"), "the live session may not open a program that runs commands", format!("{args}: {}", r.text));
    }
    if debug_exe() == Some(exe()) {
        std::fs::write(&touch, "").unwrap();
        check(until(3.0, || !touch.exists()), "(the user moves the mouse)", "");
        let r = ex.call("screenshot", small());
        let ev = event(&mut host, "paused");
        check(r.err && r.has("paused") && ev["source"] == "takeover", "that pauses the live session, looking included", format!("{} {ev}", r.text));
        ex.call("finish", json!({}));
        let r = ex.call("screenshot", small());
        check(r.err && r.has("paused"), "and it can't lift the pause itself", &r.text);
        host.request("live/resume", json!({}));
        let r = ex.call("screenshot", small());
        check(!r.err, "the user can", &r.text);
    } else {
        skip("the user's touch needs a debug build");
    }
    run.live("say", Some(json!({"text": "also bold please"})));
    let ev = event(&mut host, "user.text");
    check(ev["text"] == "also bold please", "typed input reaches the host", ev.to_string());
    host.request("live/task_progress", json!({"task": task, "message": "half way"}));
    let n = p.note(5.0, |m| m["method"] == "notifications/progress" && m["params"]["message"] == "half way");
    check(n.is_some_and(|n| n["params"]["progressToken"] == "p1"), "progress reaches the parent", "");

    let q2 = ex.start_call("run_actions", waiting(), json!({}));
    sleep(0.6);
    host.request("live/pause", json!({}));
    let t = Instant::now();
    let r = q2.reply(20.0);
    check(r.has("CANCELLED") && ms(t) < 500.0, "pause interrupts", format!("{:.0} ms {}", ms(t), cut(&r.text, 90)));
    let r = ex.call("screenshot", json!({}));
    check(r.err && r.has("paused"), "paused: nothing runs", &r.text);
    host.request("live/resume", json!({}));
    let r = ex.call("screenshot", small());
    check(!r.err, "resumed", &r.text);

    let g = host.request("live/stop", json!({}))["result"]["generation"].as_i64().unwrap_or(-9);
    let stopped = ex.call("screenshot", json!({})).err;
    let r = host.request("live/resume", json!({"generation": g - 1}));
    check(r.get("error").is_some() && ex.call("screenshot", json!({})).err, "a go-ahead from before the stop does not lift it", r.to_string());
    host.request("live/resume", json!({"generation": g}));
    let r = ex.start_call("screenshot", json!({}), json!({"live/generation": g - 1})).reply(20.0);
    check(stopped && r.err && r.has("no longer valid"), "the stop holds; after the user's go-ahead old requests stay refused", &r.text);
    let r = ex.start_call("screenshot", small(), json!({"live/generation": g})).reply(20.0);
    check(!r.err, "new ones run", &r.text);
    ex.call("finish", json!({}));
    host.request("live/task_result", json!({"task": task, "text": "done: 3 rows"}));
    let r = q.reply(5.0);
    check(!r.err && r.text == "done: 3 rows", "the parent gets the result", &r.text);

    let q = p.start_call("live_task", json!({"objective": "second"}), json!({}));
    let task = event(&mut host, "task.start")["task"].clone();
    host.request("live/ready", json!({}));
    p.cancel(q.id);
    let ev = event(&mut host, "task.cancel");
    check(ev["task"] == task, "the parent's cancel reaches the host", ev.to_string());
    let r = ex.call("screenshot", small());
    check(r.err && r.has("task is over"), "and what the live session still sends is refused", &r.text);
    host.request("live/busy", json!({"busy": true})); // the user goes on talking to it
    let r = ex.call("screenshot", small());
    check(!r.err, "until the user wants something again", &r.text);
    ex.call("finish", json!({}));
    host.request("live/busy", json!({"busy": false}));
    let r = p.call("screenshot", small());
    check(!r.err, "afterwards the ordinary session may work again", &r.text);
    p.call("finish", json!({}));

    let q = p.start_call("live_task", json!({"objective": "third"}), json!({}));
    event(&mut host, "task.start");
    host.kill();
    let r = q.reply(20.0);
    check(r.err && r.has("stopped unexpectedly"), "a dying host does not leave the parent waiting", &r.text);
    ex.close();

    section("a server of the kind with one engine per client");
    let old = Run::new(&tmp, "old", json!({"homeApp": "no-such-app.exe"}));
    let mut o = old.client(&[]);
    o.call("screenshot", small());
    sleep(0.5);
    let r = p.call("screenshot", json!({}));
    check(r.err && r.has("older version"), "at work, it is respected", &r.text);
    o.call("finish", json!({}));
    sleep(3.5);
    let r = p.call("screenshot", small());
    check(!r.err, "and no longer when it is done", &r.text);
    p.close();
    o.close();
    let t = Instant::now();
    until(20.0, || engines().is_empty());
    println!("     the engine left after {:.1} s (it lingers for 3 s)", t.elapsed().as_secs_f64());
    check(engines().is_empty(), "engines leave when nobody is connected", format!("{:?}", engines()));
}

/// Windows' mouse arrow is off while the AI pointer is on the real mouse, and back on everywhere else, also after the server
/// was killed. The server's own trace is checked; whether the monitor obeys has to be looked at (screenshots and recorders
/// paint the arrow in by themselves).
pub fn arrow(_: &Pick) {
    const TITLE: &str = "One pointer test";
    let tmp = Temp::new("arrow");
    let mut run = Run::new(&tmp, "arrow", json!({"homeApp": "windowsterminal.exe", "live": {"enabled": true}}));
    let trace = run.file("engine.log");
    run.set("CLAUDIVE_TRACE", "1");
    run.set("CLAUDIVE_LIVE_ENGINE_LOG", &trace);
    let arrows = || read(&trace).lines().filter_map(|l| l.strip_prefix("arrow ").filter(|w| ["on", "off"].contains(w)).map(String::from)).collect::<Vec<_>>().join(" ");
    let mut c = run.connected();
    let _form = Window::open("form", TITLE, &["45", &run.file("form.log").to_string_lossy(), "260"]);
    let engine = run.engine();
    let guards = || processes().into_iter().filter(|p| p.1 == engine && p.2 == "claudive.exe").map(|p| p.0).collect::<Vec<_>>();
    let ok = |r: &Reply, want: &str, what: &str| check(!r.err && arrows() == want, what, format!("{} [{}]", cut(&r.text, 120), arrows()));

    c.call("focus_window", json!({"name": TITLE}));
    c.call("screenshot", json!({"window": TITLE}));
    check(arrows().is_empty() && guards().is_empty(), "nothing is switched off, and no guard runs, before the AI uses the real mouse", arrows());
    let r = c.call("click", json!({"x": 70, "y": 190}));
    sleep(0.5);
    ok(&r, "off", "a click with the real mouse: the arrow is off");
    let guard = guards();
    check(guard.len() == 1, "one guard is running", format!("{guard:?}"));
    let r = c.call("set_value", json!({"target": "Name", "value": "Anna"}));
    sleep(0.9);
    ok(&r, "off on", "the AI pointer went to a field without the mouse: the arrow is back");
    c.call("screenshot", json!({"window": TITLE}));
    let r = c.call("drag", json!({"x": 600, "y": 120, "to_x": 600, "to_y": 300}));
    ok(&r, "off on off", "a drag: off from its start to its end, without flicker");
    let r = c.call("finish", json!({}));
    sleep(0.8);
    ok(&r, "off on off on", "the task is over: the arrow is back");
    sleep(2.5);
    c.call("focus_window", json!({"name": TITLE}));
    c.call("screenshot", json!({"window": TITLE}));
    c.call("click", json!({"x": 70, "y": 190}));
    sleep(0.3);
    check(arrows().ends_with("off"), "off again for the next click", arrows());
    terminate(engine); // this test's own engine
    check(until(5.0, || !processes().iter().any(|p| guard.contains(&p.0))), "the server was killed: its guard showed the arrow and left", "");
    c.close();
}

// ---------- with a real Claude session (the plan sign-in) ----------

struct Task {
    run: Run,
    client: Server,
    form: Window,
    title: String,
    cursor: (i32, i32),
    t0: Instant,
    _tmp: Temp,
}

fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64() * 1000.0
}

impl Task {
    fn new(what: &str, home: &str, follow_up: u32) -> Task {
        let tmp = Temp::new("live");
        let mut run = Run::new(&tmp, what, json!({"homeApp": home, "live": {"enabled": true, "allowTypedControl": true, "assistant": true}}));
        // speech runs with volume 0
        let settings = json!({"version": 1, "consent": {"narration": true}, "narration": {"volume": 0, "verbosity": "normal"}, "followUpSeconds": follow_up});
        std::fs::write(run.file("settings.json"), settings.to_string()).unwrap();
        for (k, f) in [("CLAUDIVE_LIVE_SETTINGS", "settings.json"), ("CLAUDIVE_LIVE_LOG", "host.log"), ("CLAUDIVE_LIVE_ENGINE_LOG", "engine.log")] {
            run.set(k, run.file(f));
        }
        let title = format!("Live test {what}");
        let form = Window::open("form", &title, &["300", &run.file("form.log").to_string_lossy(), "0"]);
        let client = run.connected();
        Task { client, form, title, cursor: cursor(), t0: Instant::now(), run, _tmp: tmp }
    }

    fn start(&mut self, objective: &str) -> Pending {
        self.t0 = Instant::now();
        self.client.start_call("live_task", json!({"objective": objective}), json!({"progressToken": "p"}))
    }

    fn wait(&self, q: &Pending) -> Reply {
        let r = q.reply(90.0);
        println!("     answer after {:.1} s: {:?}", self.t0.elapsed().as_secs_f64(), cut(&r.text, 300));
        r
    }

    /// What the form noted since `since` (ms): changes and clicks.
    fn log(&self, since: f64) -> Vec<String> {
        let skip = format!("{} ", self.title);
        read(&self.run.file("form.log")).lines().filter_map(|l| l.split_once(' ')).filter(|(t, _)| t.parse::<f64>().is_ok_and(|t| t >= since)).map(|(_, r)| r.replacen(&skip, "", 1)).collect()
    }

    fn clicks(&self, since: f64) -> Vec<String> {
        self.log(since).into_iter().filter_map(|l| l.strip_prefix("click ").map(String::from)).collect()
    }

    fn clicked(&self, name: &str) -> bool {
        self.clicks(0.0).iter().any(|c| c == name)
    }

    fn noted(&self, line: &str) -> bool {
        self.log(0.0).iter().any(|l| l == line)
    }

    fn say(&self, text: &str) -> f64 {
        let t = now_ms();
        self.run.live("say", Some(json!({"text": text})));
        println!("     +{:.1} s  said {text:?}", self.t0.elapsed().as_secs_f64());
        t
    }

    fn end(mut self) {
        self.client.close();
        println!("     form: {}", cut(&self.log(0.0).join("; "), 700));
        self.form.close();
        check(until(15.0, || engines().is_empty()), "engine and host leave with the last session", format!("{:?}", engines()));
        let log = read(&self.run.file("host.log"));
        check(!log.is_empty() && !["Madurai", "Ravi", "Alpha"].iter().any(|w| log.contains(w)), "the host's log holds no contents", tail(&log, 300));
    }
}

const ALL: [&str; 5] = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];

pub fn assistant(pick: &Pick) {
    for what in ["task", "addition", "correction", "question", "early", "stop", "unread", "pause", "followup", "redirect"] {
        if pick.wants(what) {
            section(what);
            scenario(what);
        }
    }
}

fn scenario(what: &str) {
    let mut r = Task::new(what, "no-such-app.exe", if what == "followup" { 25 } else { 2 });
    let w = format!("In the window \"{}\"", r.title);
    let slow = format!("{w} press Alpha, Bravo, Charlie, Delta and Echo in this order. Make a separate click_element call for each, with a wait_for of a control named 'Nothing' (timeout 2) between them through run_actions.");
    let begin = |r: &mut Task| {
        let q = r.start(&slow);
        until(45.0, || r.clicked("Alpha"));
        q
    };
    match what {
        "task" => {
            let q = r.start(&format!("{w} set Name to Ravi and City to Madurai, tick Agree and press Submit."));
            let a = r.wait(&q);
            let rows = r.log(0.0);
            let n = |l: &str| rows.iter().filter(|x| *x == l).count();
            check(!a.err && ["Name=Ravi", "City=Madurai", "Agree=True", "click Submit"].iter().all(|l| n(l) > 0), "the task was done", rows.join("; "));
            check(n("click Submit") == 1 && n("Agree=True") == 1, "nothing was done twice", "");
            check(cursor() == r.cursor, "the user's own mouse pointer stayed where it was", format!("{:?} {:?}", r.cursor, cursor()));
        }
        "addition" => {
            let q = begin(&mut r);
            r.say("and press Refresh at the very end");
            let a = r.wait(&q);
            let c = r.clicks(0.0);
            check(!a.err && c.last().is_some_and(|x| x == "Refresh") && c.iter().any(|x| x == "Echo"), "the addition was done in the same task, after the rest", format!("{c:?}"));
        }
        "correction" => {
            let q = begin(&mut r);
            let t = r.say("no, do not press the others, press Save instead");
            r.wait(&q);
            let c = r.clicks(t + 50.0);
            check(c.iter().any(|x| x == "Save") && !c.iter().any(|x| x == "Echo"), "the correction took over", format!("{c:?}"));
            check(c.iter().filter(|x| *x != "Save").count() <= 1, "at most one step slipped through", format!("{c:?}"));
        }
        "question" => {
            let q = begin(&mut r);
            r.say("which button comes after Charlie?");
            let a = r.wait(&q);
            check(!a.err && r.clicks(0.0) == ALL, "the question did not stop the task", format!("{:?}", r.clicks(0.0)));
        }
        "stop" => {
            let q = begin(&mut r);
            let t = r.say("stop");
            let since = Instant::now();
            let a = r.wait(&q);
            let told = since.elapsed().as_secs_f64();
            sleep(4.0);
            let late = r.clicks(t + 300.0);
            check(late.is_empty(), "nothing happened after the stop", format!("{late:?}"));
            check(told < 2.5 && a.has("stopped the task"), "the calling session was told at once", format!("{told:.1} s"));
            let a = r.client.call("screenshot", json!({}));
            check(a.err && (a.text.to_lowercase().contains("stopped") || a.has("in use")), "and may not go on by itself", &a.text);
            r.say("continue");
            check(until(50.0, || r.clicked("Echo")), "after the user's word it goes on", format!("{:?}", r.clicks(0.0)));
            check(r.clicks(0.0).iter().filter(|c| *c == "Alpha").count() == 1, "without repeating what was done", format!("{:?}", r.clicks(0.0)));
        }
        // a stop before the assistant has even started, and one while something the user said still waits in Claude
        "early" => {
            let q = r.start(&slow);
            sleep(0.3);
            r.say("stop");
            r.wait(&q);
            sleep(12.0);
            check(r.clicks(0.0).is_empty(), "a task stopped before it began never begins", format!("{:?}", r.clicks(0.0)));
        }
        "unread" => {
            let q = begin(&mut r);
            r.say("and press Refresh at the very end");
            let t = r.say("stop");
            r.wait(&q);
            sleep(8.0);
            let late = r.clicks(t + 300.0);
            check(late.is_empty(), "what was said before the stop is not done after it", format!("{late:?}"));
        }
        "pause" => {
            let q = begin(&mut r);
            let t = r.say("wait a moment");
            let early = q.get(5.0);
            let late = r.clicks(t + 300.0);
            check(late.is_empty() && early.is_none(), "paused: nothing happens, the task stays open", format!("{late:?}"));
            r.say("go on");
            r.wait(&q);
            check(r.clicks(0.0) == ALL, "then it is finished without repeats", format!("{:?}", r.clicks(0.0)));
        }
        "redirect" => {
            let q = begin(&mut r);
            r.say("forget that, set City to Salem instead");
            r.wait(&q);
            check(r.noted("City=Salem") && !r.clicked("Echo"), "the new goal was reached and the old one dropped", r.log(0.0).join("; "));
        }
        _ => {
            let q = r.start(&format!("{w} set City to Madurai."));
            r.wait(&q);
            r.say("now change it to Chennai");
            check(until(40.0, || r.noted("City=Chennai")), "a follow-up goes on in the same conversation", r.log(0.0).join("; "));
            sleep(4.0);
            let q = r.start(&format!("{w} press Save."));
            let a = r.wait(&q);
            check(a.has("Chennai") && r.clicked("Save"), "the calling session hears about it with the next task", &a.text);
        }
    }
    r.end();
}

/// A REAL ordinary Claude Code session is the parent: the user types a task there, says something more while it runs, and that
/// session gets one result that covers both.
pub fn parent(_: &Pick) {
    let mut r = Task::new("parent", "no-such-app.exe", 2);
    r.client.close(); // the real session is the only client
    let env: serde_json::Map<String, Value> = r.run.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let config = r.run.file("mcp.json");
    std::fs::write(&config, json!({"mcpServers": {"ClauDive": {"type": "stdio", "command": r.run.exe, "args": [], "env": env}}}).to_string()).unwrap();
    let ask = format!("In the window \"{}\": set City to Madurai, then press Alpha, Bravo and Charlie one after the other, two seconds apart. I want to follow it live and may say more while it runs. Afterwards tell me in one sentence what was done.", r.title);
    let claude = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(r".local\bin\claude.exe");
    let mut c = Command::new(claude);
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("CLAUDE") || k.starts_with("ANTHROPIC")) {
        c.env_remove(k);
    }
    c.args(["-p", &ask, "--model", "sonnet", "--mcp-config"]).arg(&config).args(["--strict-mcp-config", "--setting-sources", "", "--allowedTools", "mcp__ClauDive__*", "--output-format", "stream-json", "--verbose"]);
    std::os::windows::process::CommandExt::creation_flags(c.current_dir(config.parent().unwrap()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()), NO_WINDOW);
    r.t0 = Instant::now();
    let mut p = c.spawn().expect("claude starts");
    let mut out = p.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = out.read_to_end(&mut s);
        String::from_utf8_lossy(&s).into_owned()
    });
    // the user speaks as soon as the task is with the live assistant (Claude Code's own start can take long on a busy PC)
    let handed = until(150.0, || !r.run.live("status", None)["task"].is_null());
    r.say("and set Name to Ravi as well");
    check(handed && until(60.0, || r.clicked("Alpha")), "the task typed in the ordinary session runs", "");
    if !until(120.0, || !matches!(p.try_wait(), Ok(None))) {
        let _ = p.kill();
    }
    let _ = p.wait();
    let messages: Vec<Value> = reader.join().unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let tools: Vec<String> = messages
        .iter()
        .filter(|m| m["type"] == "assistant")
        .flat_map(|m| m["message"]["content"].as_array().cloned().unwrap_or_default())
        .filter(|b| b["type"] == "tool_use")
        .map(|b| b["name"].as_str().unwrap_or("").replace("mcp__ClauDive__", ""))
        .collect();
    let text = messages.iter().find(|m| m["type"] == "result").and_then(|m| m["result"].as_str()).unwrap_or("").to_string();
    println!("     the session's tools: {tools:?}\n     it says: {:?}", cut(&text, 400));
    let own = ["screenshot", "click", "click_element", "run_actions"];
    check(tools.iter().filter(|t| *t == "live_task").count() == 1 && !tools.iter().any(|t| own.contains(&t.as_str())), "the session chose the live assistant by itself", format!("{tools:?}"));
    check(r.noted("Name=Ravi") && r.clicked("Charlie"), "what was said later was done in the same task", r.log(0.0).join("; "));
    check(text.contains("Ravi") && text.contains("Madurai"), "and the session that was asked knows about it", &text);
    check(cursor() == r.cursor, "without moving the user's mouse", "");
    r.end();
}

/// The task box of a run, driven by its handles.
struct TaskBox {
    app: std::process::Child,
    wnd: Hwnd,
}

impl TaskBox {
    fn start(run: &Run, as_hardware: bool) -> TaskBox {
        let mut c = run.command(&["app", "--detached"]);
        if as_hardware {
            c.env("CLAUDIVE_TEST_HARDWARE", "1");
        }
        std::os::windows::process::CommandExt::creation_flags(c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()), NO_WINDOW);
        let app = c.spawn().expect("the box starts");
        let class = format!("ClauDiveBox{}", run.env[0].1);
        let wnd = wait_for(10.0, || all_windows().into_iter().find(|w| class_of(*w) == class)).expect("the box is there");
        sleep(0.5);
        TaskBox { app, wnd }
    }

    /// In the order they are made: body, title, field, Send, Go on, Stop, Close, hint.
    fn part(&self, class: &str, nth: usize) -> Hwnd {
        children(self.wnd).into_iter().filter(|c| class_of(*c) == class).nth(nth).expect("a part of the box")
    }

    fn text(&self, class: &str, nth: usize) -> String {
        window_text(self.part(class, nth))
    }

    fn title(&self) -> String {
        self.text("Static", 0)
    }

    fn body(&self) -> String {
        self.text("Edit", 0)
    }

    fn shown(&self) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(h(self.wnd)) }.as_bool()
    }

    /// Types into the field and presses Enter (as real input: only in a run with `as_hardware`).
    fn say(&self, text: &str) {
        let field = self.part("Edit", 1);
        text.encode_utf16().for_each(|c| post(field, 0x102, c as usize));
        post(field, 0x100, 0x0D);
        until(5.0, || !self.shown());
        println!("     typed into the box: {:?}", cut(text, 160));
    }

    /// Waits for one of these titles.
    fn wait(&self, titles: &[&str], seconds: f64) -> bool {
        let ok = until(seconds, || self.shown() && titles.contains(&self.title().as_str()));
        println!("     the box: {:?} {:?}", self.title(), cut(&self.body(), 300));
        ok
    }
}

impl Drop for TaskBox {
    fn drop(&mut self) {
        let _ = self.app.kill();
        let _ = self.app.wait();
    }
}

/// Only the user's own hand can use the box: no injected keys or clicks, no messages of other programs, no tool.
pub fn box_guard(_: &Pick) {
    let tmp = Temp::new("box");
    let run = Run::new(&tmp, "box", json!({"homeApp": "no-such-app.exe", "live": {"enabled": true}}));
    let b = TaskBox::start(&run, false);
    let field = b.part("Edit", 1);
    check(b.title() == "What should I do?" && b.shown(), "the box is open and asks", b.title());
    check(activate(b.wnd), "it is in front", fg_title());
    type_injected("delete everything");
    sleep(0.3);
    check(window_text(field).is_empty(), "injected keys do not end up in it", window_text(field));
    check(b.text("Static", 1).contains("Only your own keyboard"), "and it says why", b.text("Static", 1));
    set_text_of(field, "delete everything");
    "delete".encode_utf16().for_each(|c| post(field, 0x102, c as usize));
    clip_guarded(|| {
        clip_put("delete everything", false);
        send(field, 0x302, 0, 0); // WM_PASTE
    });
    sleep(0.2);
    check(window_text(field).is_empty(), "nor text that another program sets, posts or pastes", window_text(field));
    send(b.part("Button", 0), 0xF5, 0, 0); // BM_CLICK
    post(b.wnd, 0x111, 1); // "Send was pressed"
    post(field, 0x100, 0x0D);
    sleep(0.3);
    check(b.title() == "What should I do?" && b.shown() && engines().is_empty(), "no press of a button that another program makes counts", b.title());

    let mut s = run.connected();
    let r = s.call("focus_window", json!({"name": "ClauDive"}));
    let r2 = s.call("type_text", json!({"text": "delete everything"}));
    check(r.err || r2.err && (r2.has("own window") || r2.has("only the user")), "ClauDive's tools don't use it either", format!("{} / {}", cut(&r.text, 200), cut(&r2.text, 200)));
    check(window_text(field).is_empty(), "it is still empty", "");
    s.call("finish", json!({}));
    s.close();
    let again = std::os::windows::process::CommandExt::creation_flags(&mut run.command(&["app", "--detached"]), NO_WINDOW).status();
    check(again.is_ok_and(|s| s.success()) && b.shown(), "starting it twice shows the one that runs", "");
}

/// Real tasks, typed into the box as the user would, without any Claude Code session.
pub fn task_box(pick: &Pick) {
    if debug_exe() != Some(exe()) {
        return skip("needs the debug build: only there can a test stand in for the user's hand");
    }
    for what in ["task", "question", "addition", "stop"] {
        if pick.wants(what) {
            section(what);
            box_scenario(what);
        }
    }
}

fn box_scenario(what: &str) {
    let mut r = Task::new(&format!("box {what}"), "no-such-app.exe", 2);
    r.client.close(); // the box is the only client
    until(15.0, || engines().is_empty());
    let b = TaskBox::start(&r.run, true);
    r.t0 = Instant::now();
    let w = format!("In the window \"{}\"", r.title);
    match what {
        "task" => {
            b.say(&format!("{w} set City to Madurai and press Save."));
            check(!b.shown(), "the box gets out of the way", "");
            check(b.wait(&["Done"], 90.0), "the result appears in the box", b.title());
            check(r.noted("City=Madurai") && r.clicked("Save"), "the task was done", r.log(0.0).join("; "));
            check(cursor() == r.cursor, "without the user's mouse", "");
        }
        "question" => {
            b.say(&format!("{w} press Save or Refresh, but ask me first which one I want."));
            check(b.wait(&["I need your answer"], 90.0) && !b.body().contains("reply_to"), "the question appears in the box", b.body());
            check(!r.clicked("Save") && !r.clicked("Refresh"), "nothing is pressed before the answer", r.log(0.0).join("; "));
            b.say("Refresh");
            check(b.wait(&["Done"], 90.0), "then it goes on", b.title());
            check(r.clicked("Refresh") && !r.clicked("Save"), "with what was answered", r.log(0.0).join("; "));
        }
        _ => {
            b.say(&format!("{w} press Alpha, Bravo, Charlie, Delta and Echo in this order. Make a separate click_element call for each, with a wait_for of a control named 'Nothing' (timeout 2) between them through run_actions."));
            until(45.0, || r.clicked("Alpha"));
            post(b.wnd, 0x8003, 0); // the user opens the box
            check(until(5.0, || b.shown()) && b.title() == "Working on it", "while it works the box says so", b.title());
            if what == "addition" {
                b.say("and press Refresh at the very end");
                check(b.wait(&["Done"], 90.0), "the task ends", b.title());
                check(r.clicks(0.0).last().is_some_and(|c| c == "Refresh") && r.clicked("Echo"), "with the addition after the rest", format!("{:?}", r.clicks(0.0)));
            } else {
                let t = now_ms();
                post(b.part("Button", 2), 0x201, 1);
                post(b.part("Button", 2), 0x202, 0);
                check(b.wait(&["Stopped"], 10.0), "the Stop button stops it", b.title());
                sleep(4.0);
                check(r.clicks(t + 300.0).is_empty(), "nothing happens afterwards", format!("{:?}", r.clicks(t + 300.0)));
                b.say(&format!("{w} press Save."));
                check(b.wait(&["Done"], 90.0) && r.clicked("Save"), "a new task from the box is a go-ahead", b.title());
            }
        }
    }
    drop(b);
    r.end();
}

fn numbers(mut v: Vec<f64>) -> String {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    format!("median {:.1} ms, p90 {:.1}, max {:.1} (n={n})", v[n / 2], v[(n * 9 / 10).max(1) - 1], v[n - 1])
}

/// (working set, private bytes, CPU time in 100 ns) of a process
fn usage(pid: u32) -> Option<(f64, f64, u64)> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = std::mem::size_of_val(&m) as u32;
        let mem = GetProcessMemoryInfo(p, &mut m as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size);
        let [mut a, mut b, mut kernel, mut user] = [FILETIME::default(); 4];
        let times = GetProcessTimes(p, &mut a, &mut b, &mut kernel, &mut user);
        let _ = CloseHandle(p);
        mem.and(times).ok()?;
        let t = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        Some((m.WorkingSetSize as f64 / 1048576.0, m.PrivateUsage as f64 / 1048576.0, t(kernel) + t(user)))
    }
}

/// What the live assistant costs: delays of the shared engine (no Claude), then memory and CPU of all its processes while they
/// stand by after one short real task.
pub fn measure(_: &Pick) {
    // Windows Terminal is the AI app, as in real use (with none known, the form in front would be protected)
    let mut r = Task::new("measure", "windowsterminal.exe", 60);
    let title = r.title.clone();
    let clock = |c: &mut Server, n: usize, f: &dyn Fn(usize) -> (&'static str, Value)| {
        let mut v = Vec::new();
        for i in 0..n {
            let (tool, args) = f(i);
            let t = Instant::now();
            let a = c.call(tool, args);
            assert!(!a.err, "a refused call can't be measured: {}", a.text);
            v.push(ms(t));
        }
        numbers(v)
    };
    let c = &mut r.client;
    println!("status through adapter and pipe: {}", clock(c, 60, &|_| ("status", json!({}))));
    clock(c, 3, &|i| [("screenshot", small()), ("focus_window", json!({"name": title})), ("screenshot", json!({"window": title, "size": "small"}))][i].clone());
    println!("screenshot of a window, small:   {}", clock(c, 8, &|_| ("screenshot", json!({"window": title, "size": "small", "force": true}))));
    println!("press a button (UI Automation):  {}", clock(c, 12, &|i| ("click_element", json!({"target": ALL[i % 2], "observe": "none"}))));
    let (mut acks, mut ends) = (vec![], vec![]);
    for _ in 0..6 {
        let q = c.start_call("run_actions", waiting(), json!({}));
        sleep(0.5);
        let t = Instant::now();
        c.request("live/stop", json!({}));
        acks.push(ms(t));
        q.reply(5.0);
        ends.push(ms(t));
        r.run.live("resume", None);
        c.call("finish", json!({}));
    }
    println!("stop, acknowledged:              {}\nstop, running action has ended:  {}", numbers(acks), numbers(ends));
    let q = r.start(&format!("In the window \"{title}\": press Charlie."));
    let a = r.wait(&q);
    check(!a.err && r.clicked("Charlie"), "the short task was done", &a.text);
    sleep(3.0);
    let all = processes();
    let mut mine = vec![r.client.pid(), r.run.engine()];
    let mut i = 0;
    while i < mine.len() {
        let next: Vec<u32> = all.iter().filter(|p| p.1 == mine[i] && !mine.contains(&p.0)).map(|p| p.0).collect();
        mine.extend(next);
        i += 1;
    }
    let before: Vec<_> = mine.iter().map(|p| usage(*p)).collect();
    let t = Instant::now();
    sleep(12.0);
    let seconds = t.elapsed().as_secs_f64();
    let mut sum = (0.0, 0.0, 0.0);
    for (pid, old) in mine.iter().zip(before) {
        let (Some(new), Some(old)) = (usage(*pid), old) else { continue };
        let cpu = (new.2 - old.2) as f64 / 1e5 / seconds;
        let name = all.iter().find(|p| p.0 == *pid).map_or("", |p| &p.2);
        println!("standing by: {name:20} {:6.0} MB working set, {:6.0} MB private, {cpu:5.2} % of one core", new.0, new.1);
        sum = (sum.0 + new.0, sum.1 + new.1, sum.2 + cpu);
    }
    println!("standing by: all together: {:.0} MB working set, {:.0} MB private, {:.2} % of one core, over {seconds:.0} s", sum.0, sum.1, sum.2);
    r.end();
}
