"""What the live assistant costs: latencies of the shared engine (no Claude), then memory and CPU of all its processes
while they stand by after a real task (uses the plan sign-in for one short task).

Usage:  python -B live_measure.py desktop-control.exe feasform.exe measure
"""
import json, os, statistics as st, subprocess, time
import live_broker_test as lb
import live_e2e_test as e


def ms(xs):
    xs = sorted(xs)
    return f"median {st.median(xs):.1f} ms, p90 {xs[int(len(xs) * .9) - 1]:.1f}, max {xs[-1]:.1f} (n={len(xs)})"


def clock(f, n):
    out = []
    for i in range(n):
        t = time.perf_counter()
        err, txt = f(i)
        out.append((time.perf_counter() - t) * 1000)
        if err:
            raise SystemExit(f"a refused call can't be measured: {txt[:300]}")
    return out


def procs(mark):
    """Every process of this run: started from its folder, the host, and what those started."""
    ps = subprocess.run(["powershell", "-NoProfile", "-Command", "Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,CommandLine,WorkingSetSize,PrivatePageCount,KernelModeTime,UserModeTime | ConvertTo-Json -Compress"],
                        capture_output=True, text=True, encoding="utf-8", errors="replace", creationflags=lb.NOWIN).stdout
    rows = json.loads(ps)
    host = [r["ProcessId"] for r in rows if "host.mjs" in (r["CommandLine"] or "") and "computer-use" in r["CommandLine"]]
    mine = {r["ProcessId"] for r in rows if mark in (r["CommandLine"] or "") and r["Name"] == "desktop-control.exe"} | set(host)
    while True:
        more = {r["ProcessId"] for r in rows if r["ParentProcessId"] in mine and r["Name"] != "feasform.exe"} - mine
        if not more:
            break
        mine |= more
    return {r["ProcessId"]: r for r in rows if r["ProcessId"] in mine}


def own_window(name, live, setup=lb.setup):
    """Windows Terminal is the AI app, as in real use (with none known, the form in front would be protected)."""
    exe, env = setup(name, live)
    with open(os.path.join(os.path.dirname(exe), "config.json"), "w") as f:
        json.dump({"homeApp": "windowsterminal.exe", "live": live}, f)
    return exe, env


def main():
    lb.setup = own_window
    r = e.Run(follow=60)
    c = r.client
    c.tool("status")
    print("status through adapter and pipe:", ms(clock(lambda i: c.tool("status"), 60)))
    for f in (lambda: c.tool("screenshot", size="small"), lambda: c.tool("focus_window", name=e.TITLE), lambda: c.tool("screenshot", window=e.TITLE, size="small")):
        err, txt = f()
        assert not err, txt
    print("screenshot of a window, small:  ", ms(clock(lambda i: c.tool("screenshot", window=e.TITLE, size="small", force=True), 8)))
    print("press a button (UI Automation): ", ms(clock(lambda i: c.tool("click_element", target=["Alpha", "Bravo"][i % 2], observe="none"), 12)))
    acks, ends = [], []
    for _ in range(6):
        _, q = c.begin("run_actions", **lb.WAIT)
        time.sleep(0.5)
        t = time.perf_counter()
        _, q2 = c.start("live/stop", {})
        q2.get(timeout=5)
        acks.append((time.perf_counter() - t) * 1000)
        q.get(timeout=5)
        ends.append((time.perf_counter() - t) * 1000)
        lb.live(r.exe, r.env, "resume")
        c.tool("finish")
    print("stop, acknowledged:             ", ms(acks))
    print("stop, running action has ended: ", ms(ends))
    q = r.task(f'In the window "{e.TITLE}": press Charlie.')
    r.wait(q)
    print("first task, cold:                button pressed after %.1f s" % (next((t for t, x in r.log(r.t0) if x == "click Charlie"), 0) - r.t0))
    time.sleep(3)
    a, t0 = procs(os.path.dirname(r.exe)), time.time()
    time.sleep(12)
    b, dt = procs(os.path.dirname(r.exe)), time.time() - t0
    total = [0, 0, 0]
    for pid, p in sorted(b.items(), key=lambda x: -x[1]["PrivatePageCount"]):
        cpu = (int(p["KernelModeTime"]) + int(p["UserModeTime"]) - int(a.get(pid, p)["KernelModeTime"]) - int(a.get(pid, p)["UserModeTime"])) / 1e7 / dt * 100
        what = "host" if "host.mjs" in p["CommandLine"] else next((w for w in ("--engine", "--bridge host", "--bridge executor", "--speak", "--listen") if w in (p["CommandLine"] or "")), "")
        print(f"standing by: {p['Name']:22} {what:18} {p['WorkingSetSize'] / 2**20:6.0f} MB working set, {p['PrivatePageCount'] / 2**20:6.0f} MB private, {cpu:5.2f} % of one core")
        total = [total[0] + p["WorkingSetSize"] / 2**20, total[1] + p["PrivatePageCount"] / 2**20, total[2] + cpu]
    print("standing by: all together: %.0f MB working set, %.0f MB private, %.2f %% of one core, over %.0f s" % (*total, dt))
    r.close()


if __name__ == "__main__":
    try:
        main()
    finally:
        time.sleep(1)
        lb.shutil.rmtree(lb.ROOT, ignore_errors=True)
