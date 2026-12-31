"""Same-task test with a REAL ordinary Claude Code session (`claude -p`) as the parent: the user types a task there, says
something more while it runs, and the parent session gets one result that covers both. Uses the plan sign-in.

Usage:  python -B live_parent_test.py desktop-control.exe feasform.exe parent
"""
import json, os, subprocess, sys, threading, time
import live_broker_test as lb
import live_e2e_test as e
from live_broker_test import check, results

CLAUDE = os.path.join(os.environ["USERPROFILE"], ".local", "bin", "claude.exe")


def main():
    r = e.Run()
    r.client.close()  # the real session is the only client
    d = os.path.dirname(r.exe)
    cfg = os.path.join(d, "mcp.json")
    with open(cfg, "w") as f:
        json.dump({"mcpServers": {"Computer-Use": {"type": "stdio", "command": r.exe, "args": [], "env": {k: v for k, v in r.env.items() if k.startswith("DC_")}}}}, f)
    ask = f'In the window "{e.TITLE}": set City to Madurai, then press Alpha, Bravo and Charlie one after the other, two seconds apart. I want to follow it live and may say more while it runs. Afterwards tell me in one sentence what was done.'
    r.t0 = time.time()
    p = subprocess.Popen([CLAUDE, "-p", ask, "--model", "sonnet", "--mcp-config", cfg, "--strict-mcp-config", "--setting-sources", "", "--allowedTools", "mcp__Computer-Use__*", "--output-format", "stream-json", "--verbose"],
                         env=r.env, cwd=d, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=lb.NOWIN)
    try:
        msgs, when = [], []

        def read():
            for l in p.stdout:
                if l.startswith(b"{"):
                    msgs.append(json.loads(l))
                    when.append(time.time() - r.t0)

        rd = threading.Thread(target=read, daemon=True)
        rd.start()
        # the user speaks as soon as the task is with the live assistant (Claude Code's own start can take long on a busy PC)
        handed = r.until(lambda: (lb.live(r.exe, r.env, "status") or {}).get("task"), 150)
        r.say("and set Name to Ravi as well")
        ok = handed and r.until(lambda: r.clicked("Alpha"), 60)
        check("the task typed in the ordinary session runs", ok)
        p.wait(timeout=120)
        rd.join(5)
        for m, w in zip(msgs, when):
            what = m.get("subtype") or "/".join(b.get("name") or b["type"] for b in m.get("message", {}).get("content", []) if isinstance(b, dict))
            print(f"     +{w:.1f} s  parent: {m['type']} {what}")
        err = p.stderr.read()
        tools = [b["name"].replace("mcp__Computer-Use__", "") for m in msgs if m["type"] == "assistant" for b in m["message"]["content"] if b["type"] == "tool_use"]
        res = [m for m in msgs if m["type"] == "result"]
        text = res[0].get("result", "") if res else err.decode("utf-8", "replace")[-300:]
        print(f"     parent done after {time.time() - r.t0:.1f} s, its tools: {tools}\n     parent says: {text[:400]!r}")
        rows = [x for _, x in r.log()]
        check("the session chose the live assistant by itself", tools.count("live_task") == 1 and not [t for t in tools if t in ("screenshot", "click", "click_element", "run_actions")], tools)
        check("what was said later was done in the same task", "Name=Ravi" in rows and "click Charlie" in rows, rows[-3:])
        check("and the session that was asked knows about it", "Ravi" in text and "Madurai" in text)
        check("without moving the user's mouse", e.cursor() == r.cursor)
    finally:
        if p.poll() is None:
            p.kill()
        r.close()
        time.sleep(7)
        check("engine and host leave after the last session", not lb.engines(), lb.engines())


if __name__ == "__main__":
    try:
        main()
    finally:
        time.sleep(1)
        lb.shutil.rmtree(lb.ROOT, ignore_errors=True)
    print(f"{sum(results)} of {len(results)} passed")
    sys.exit(0 if all(results) else 1)
