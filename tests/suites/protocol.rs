//! The protocol over stdio and what the server knows about its client. Nothing is typed or clicked.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;

use serde_json::{json, Value};

use crate::kit::*;
use crate::Pick;

pub fn protocol(_: &Pick) {
    section("(a) 2026-07-28: no initialize, the version is in _meta");
    let mut s = Server::start(&exe());
    let r = s.raw("tools/list", json!({})).get(20.0).unwrap_or_default();
    check(r["error"]["code"] == -32602, "tools/list without _meta and without initialize -> -32602", r.to_string());
    let r = s.raw("tools/list", json!({"_meta": {VERSION_KEY: "1900-01-01"}})).get(20.0).unwrap_or_default();
    let e = &r["error"];
    let has = |list: &Value, v: &str| list.as_array().is_some_and(|l| l.iter().any(|x| x == v));
    check(e["code"] == -32022 && e["data"]["requested"] == "1900-01-01" && has(&e["data"]["supported"], MODERN), "unsupported version -> -32022 with the supported list", r.to_string());

    let r = s.request("server/discover", json!({}))["result"].clone();
    check(r["resultType"] == "complete", "discover: resultType", "");
    let v = &r["supportedVersions"];
    check(v[0] == MODERN && ["2025-06-18", "2025-11-25", "2025-03-26"].iter().all(|x| has(v, x)), "discover: supportedVersions", v.to_string());
    check(r["capabilities"].get("tools").is_some(), "discover: capabilities.tools", "");
    check(r["_meta"]["io.modelcontextprotocol/serverInfo"]["name"] == "claudive", "discover: serverInfo in _meta", r["_meta"].to_string());
    check(r["instructions"].as_str().unwrap_or("").len() > 200, "discover: instructions", "");
    check(r["ttlMs"].is_u64() && (r["cacheScope"] == "public" || r["cacheScope"] == "private"), "discover: ttlMs and cacheScope", "");

    let r = s.request("tools/list", json!({}))["result"].clone();
    let tools = r["tools"].as_array().cloned().unwrap_or_default();
    let tool = |n: &str| tools.iter().find(|t| t["name"] == n).cloned().unwrap_or_default();
    let names = |f: &dyn Fn(&Value) -> bool| tools.iter().filter(|t| f(t)).filter_map(|t| t["name"].as_str().map(String::from)).collect::<BTreeSet<_>>();
    let set = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    check(tools.len() == 22, "tools/list: 22 tools", tools.len().to_string());
    check(r["resultType"] == "complete" && r["ttlMs"].as_u64() > Some(0) && r["cacheScope"] == "public", "tools/list: ttlMs, cacheScope, resultType", "");
    check(tools.iter().all(|t| t["title"].as_str().is_some_and(|x| !x.is_empty())), "every tool has a title", "");
    let ro = names(&|t| t["annotations"]["readOnlyHint"] == true);
    check(ro == set(&["screenshot", "list_apps", "list_elements", "read_text", "status", "find", "find_text"]), "readOnlyHint on the tools that only look", format!("{ro:?}"));
    check(ro.iter().all(|n| tool(n)["annotations"]["destructiveHint"] == false), "...and destructiveHint false on them", "");
    let out = names(&|t| t.get("outputSchema").is_some());
    check(out == set(&["list_apps", "list_elements", "status", "read_text"]), "outputSchema", format!("{out:?}"));
    let takes = |n: &str, p: &str| tool(n)["inputSchema"]["properties"].get(p).is_some();
    for n in ["click", "type_text", "press_keys", "scroll"] {
        check(takes(n, "background"), format!("{n} has background"), "");
    }
    for n in ["click", "drag", "scroll", "type_text", "press_keys", "focus_window", "move_window", "open_app", "click_element", "set_value", "element_action", "run_actions"] {
        check(takes(n, "observe") && takes(n, "screenshot_after"), format!("{n} has observe and screenshot_after"), "");
    }
    check(takes("screenshot", "size") && takes("screenshot", "force"), "screenshot has size and force", "");

    let r = s.call("status", json!({}));
    check(r.raw["resultType"] == "complete" && r.raw["isError"] == false && r.has("claudive"), "status: complete, with text", &r.text);
    check(r.raw["structuredContent"]["server"] == "claudive" && r.raw["structuredContent"]["monitors"].as_array().is_some_and(|m| !m.is_empty()), "status: structuredContent", "");
    let r = s.call("list_apps", json!({}));
    check(r.raw["structuredContent"]["windows"].is_array(), "list_apps: structuredContent.windows", "");
    let r = s.request("tools/call", json!({"name": "nope", "arguments": {}}));
    check(r["error"]["code"] == -32602, "unknown tool -> -32602", r.to_string());
    check(s.call("click", json!({})).raw["isError"] == true, "a tool that fails -> isError true", "");

    section("(c) cancelling a long wait");
    let long = s.start_call("run_actions", json!({"actions": [{"action": "wait_for", "name": "zz-no-such-window-qq", "timeout": 40, "scope": "window"}]}), json!({"progressToken": "cancel-1"}));
    sleep(1.5);
    let t = Instant::now();
    s.cancel(long.id);
    let r = s.call_for("status", json!({}), 10.0);
    check(!r.err && t.elapsed().as_secs_f64() < 5.0, "the wait stopped at once and the next request was answered", format!("{:.1} s", t.elapsed().as_secs_f64()));
    check(long.get(1.0).is_none(), "no response for the cancelled request", "");

    section("(d) progress");
    s.notes();
    let step = json!({"action": "wait", "seconds": 0.2});
    let r = s.start_call("run_actions", json!({"actions": [step, step, step]}), json!({"progressToken": "p-1"})).reply(20.0);
    let notes: Vec<Value> = s.notes().into_iter().filter(|m| m["method"] == "notifications/progress").collect();
    let steps: Vec<f64> = notes.iter().filter_map(|m| m["params"]["progress"].as_f64()).collect();
    check(steps.len() == 3 && steps.windows(2).all(|w| w[0] < w[1]), "three rising progress notifications", format!("{steps:?}"));
    check(notes.iter().all(|m| m["params"]["progressToken"] == "p-1" && m["params"]["total"].as_f64() == Some(3.0)), "token and total are echoed", "");
    check(!r.err, "the result comes after the progress", &r.text);
    s.steps(json!([{"action": "wait", "seconds": 0.1}]));
    check(!s.notes().iter().any(|m| m["method"] == "notifications/progress"), "no progress without a progressToken", "");
    s.call("finish", json!({"summary": "protocol test"}));
    s.close();

    section("(b) the old handshake");
    let mut s = Server::start(&exe());
    let r = s.legacy("2025-06-18", Some("legacy"));
    check(r["protocolVersion"] == "2025-06-18" && r["serverInfo"]["name"] == "claudive" && r["capabilities"].get("tools").is_some() && r["instructions"].is_string(), "initialize 2025-06-18", r.to_string());
    let r = s.request("tools/list", json!({}))["result"].clone();
    check(r["tools"].as_array().map_or(0, Vec::len) == 22 && r.get("resultType").is_none(), "tools/list needs no _meta afterwards", "");
    let r = s.call("status", json!({}));
    check(!r.err && r.has("claudive") && r.raw.get("structuredContent").is_some(), "status, with structuredContent", &r.text);
    check(s.request("ping", json!({}))["result"] == json!({}), "ping", "");
    for v in ["2025-11-25", "2025-03-26"] {
        check(s.legacy(v, Some("legacy"))["protocolVersion"] == v, format!("initialize {v} is echoed"), "");
    }
    s.meta = Some(meta("test"));
    check(s.request("server/discover", json!({}))["result"]["supportedVersions"][0] == MODERN, "a process that did initialize still answers server/discover", "");
}

const CLIENTS: [(&str, &str, &str); 10] = [
    ("claude-code", "Claude", "#D97757"),
    ("claude-ai", "Claude", "#D97757"),
    ("codex-mcp-client", "Codex", "#10A37F"),
    ("openai-mcp", "ChatGPT", "#10A37F"),
    ("gemini-cli-mcp-client", "Gemini", "#4285F4"),
    ("Visual Studio Code", "Copilot", "#8957E5"),
    ("cursor-vscode", "Cursor", "#A1A1AA"),
    ("windsurf", "Windsurf", "#09B6A2"),
    ("mystery-agent", "AI", "#6366F1"),
    ("", "AI", "#6366F1"), // no clientInfo at all
];

pub fn legacy_client(exe: &Path, name: &str, env: &[(&str, &str)]) -> Server {
    let mut s = Server::with(exe, &[], env);
    s.legacy("2025-06-18", (!name.is_empty()).then_some(name));
    s
}

/// (name, display name, accent) from the status text
fn client_line(text: &str) -> (String, String, String) {
    let find = |re: &str| regex::Regex::new(re).unwrap().captures(text).map(|c| (1..c.len()).map(|i| c[i].to_string()).collect::<Vec<_>>());
    if let Some(c) = find(r"client: (.*?) \(display (.*?), accent (#[0-9A-Fa-f]{6})\)") {
        return (c[0].clone(), c[1].clone(), c[2].to_uppercase());
    }
    find(r"client: not identified \(accent (#[0-9A-Fa-f]{6})\)").map(|c| (String::new(), "AI".into(), c[0].to_uppercase())).unwrap_or_default()
}

pub fn style(_: &Pick) {
    section("1. initialize with clientInfo");
    for (name, display, accent) in CLIENTS {
        let r = legacy_client(&exe(), name, &[]).call("status", json!({}));
        let c = client_line(&r.text);
        check(c.1 == display && c.2 == accent, format!("{name:?}: {display}, {accent}"), format!("{c:?}"));
        if !name.is_empty() {
            let d = &r.raw["structuredContent"];
            check(c.0 == format!("{name} 9.9"), "...name and version as received", &c.0);
            check(
                d["client"] == json!({"name": name, "version": "9.9"}) && d["clientDisplay"] == display && d["accent"].as_str().unwrap_or("").eq_ignore_ascii_case(accent),
                "...and in the structured status",
                d.to_string(),
            );
        }
    }

    section("2. clientInfo in _meta (2026-07-28)");
    for (name, display, accent) in CLIENTS {
        let mut s = Server::start(&exe());
        let mut m = meta(name);
        if name.is_empty() {
            m.as_object_mut().unwrap().remove(CLIENT_KEY);
        }
        s.meta = Some(m);
        let c = client_line(&s.call("status", json!({})).text);
        check(c.1 == display && c.2 == accent, format!("{name:?}: {display}, {accent}"), format!("{c:?}"));
    }
    let mut s = Server::start(&exe());
    s.meta = Some(meta("claude-code"));
    s.call("status", json!({}));
    s.meta = Some(meta("gemini-cli-mcp-client"));
    check(client_line(&s.call("status", json!({})).text).1 == "Gemini", "the latest clientInfo wins", "");

    section("3. what config.json changes");
    let tmp = Temp::new("style");
    let cases = [
        (json!({"clientColors": {"CLAUDE": "#112233"}}), "claude-code", "#112233", "clientColors wins (part of the name, any case)"),
        (json!({"clientColors": {"claude": "#112233"}}), "codex-mcp-client", "#10A37F", "clientColors of another client changes nothing"),
        (json!({"accentColor": "#445566"}), "mystery-agent", "#445566", "accentColor for an unknown client"),
        (json!({"accentColor": "#445566"}), "claude-code", "#445566", "accentColor beats the built-in colours"),
        (json!({"accentColor": "#445566", "clientColors": {"claude": "#112233"}}), "claude-code", "#112233", "clientColors beats accentColor"),
        (json!({}), "claude-code", "#D97757", "an empty config: the built-in colours"),
    ];
    for (i, (config, name, accent, what)) in cases.into_iter().enumerate() {
        let e = tmp.server(&exe(), &i.to_string(), Some(config));
        let c = client_line(&legacy_client(&e, name, &[]).call("status", json!({})).text);
        check(c.2 == accent, what, c.2);
    }
}
