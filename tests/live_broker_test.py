"""Shared engine test: several MCP clients, one owner, direct stop, disconnects, live tasks, old engines.

Usage:  python -B live_broker_test.py path\\to\\desktop-control.exe
Nothing is clicked or typed; screenshots and waits only. Uses its own pipe names and exe copies (hard links) in a
temporary folder next to the exe, so an installed Computer-Use is not involved.
"""
import json, os, queue, shutil, subprocess, sys, threading, time

EXE = os.path.abspath(sys.argv[1])
ROOT = os.path.join(os.path.dirname(EXE), "livetest-%d" % os.getpid())
META = {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientInfo": {"name": "claude-code", "version": "test"}, "io.modelcontextprotocol/clientCapabilities": {}}
NOWIN = 0x08000000
results = []


def check(name, ok, info=""):
    results.append(bool(ok))
    print(("PASS " if ok else "FAIL ") + name + (f"   [{str(info)[:220]}]" if info != "" else ""), flush=True)


def setup(name, live):
    d = os.path.join(ROOT, name)
    os.makedirs(d)
    exe = os.path.join(d, "desktop-control.exe")
    os.link(EXE, exe)
    with open(os.path.join(d, "config.json"), "w") as f:
        json.dump({"homeApp": "no-such-app.exe", **({"live": live} if live is not None else {})}, f)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE", "ANTHROPIC", "DC_"))}
    env.update(DC_LIVE_INSTANCE=f"test{os.getpid()}-{name}", DC_LIVE_LINGER="3")
    return exe, env


class Client:
    def __init__(self, exe, env, *args):
        self.p = subprocess.Popen([exe, *args], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, creationflags=NOWIN)
        self.n, self.w, self.notes, self.l = 0, {}, queue.Queue(), threading.Lock()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.p.stdout:
            m = json.loads(line)
            q = self.w.pop(m.get("id"), None) if "id" in m else None
            (q or self.notes).put(m)

    def _send(self, m):
        self.p.stdin.write((json.dumps(m) + "\n").encode())
        self.p.stdin.flush()

    def start(self, method, params=None, meta=None):
        with self.l:
            self.n += 1
            i, q = self.n, queue.Queue()
            self.w[i] = q
            self._send({"jsonrpc": "2.0", "id": i, "method": method, "params": {**(params or {}), "_meta": {**META, **(meta or {})}}})
        return i, q

    def req(self, method, params=None, timeout=20, meta=None):
        return self.start(method, params, meta)[1].get(timeout=timeout)

    def begin(self, tool, meta=None, **a):
        return self.start("tools/call", {"name": tool, "arguments": a}, meta)

    def tool(self, tool, timeout=40, meta=None, **a):
        return self.text(self.begin(tool, meta, **a)[1].get(timeout=timeout))

    @staticmethod
    def text(m):
        r = m.get("result", {})
        return ("error" in m or bool(r.get("isError"))), " ".join(c.get("text", "") for c in r.get("content", [])) or json.dumps(m)[:300]

    def cancel(self, i):
        with self.l:
            self._send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": i}})

    def note(self, want, timeout=5):
        end = time.time() + timeout
        while time.time() < end:
            try:
                m = self.notes.get(timeout=max(0.01, end - time.time()))
            except queue.Empty:
                break
            if want(m):
                return m
        return None

    def event(self, kind, timeout=5):
        m = self.note(lambda m: m.get("method") == "live/event" and m["params"].get("event") == kind, timeout)
        return m and m["params"]

    def close(self):
        try:
            self.p.stdin.close()
            self.p.wait(5)
        except Exception:
            self.p.kill()


def live(exe, env, method, params=None):
    r = subprocess.run([exe, "live", method, *([json.dumps(params)] if params is not None else [])], env=env, capture_output=True, text=True, encoding="utf-8", timeout=20, creationflags=NOWIN)
    try:
        return json.loads(r.stdout)
    except ValueError:
        return {"raw": r.stdout + r.stderr, "code": r.returncode}


WAIT = dict(actions=[{"action": "wait", "seconds": 8}])


def timed(q, timeout=20):
    t = time.perf_counter()
    m = q.get(timeout=timeout)
    return (time.perf_counter() - t) * 1000, Client.text(m)


def main():
    exe, env = setup("a", {"enabled": True})
    a, b = Client(exe, env), Client(exe, env)
    names = [t["name"] for t in a.req("tools/list")["result"]["tools"]]
    b.req("tools/list")
    st = live(exe, env, "status")
    engine = st.get("pid")
    check("two clients share one engine", st.get("clients", 0) >= 3 and bool(engine), st)
    check("live_task is offered, the 22 tools are still there", "live_task" in names and len(names) == 23, len(names))

    ms = []
    for _ in range(20):
        t = time.perf_counter(); a.tool("status"); ms.append((time.perf_counter() - t) * 1000)
    print("     status through adapter + pipe, median ms: %.2f" % sorted(ms)[10])

    # one owner
    _, q = a.begin("run_actions", **WAIT)
    time.sleep(0.7)
    err, txt = b.tool("screenshot")
    # one mouse: B's request waits for A's running call, then is refused
    check("a second session is refused while the first works", err and "in use by another" in txt, txt)
    q.get(timeout=20)
    err, txt = b.tool("finish")
    check("finish of the second session does not end the first one's task", err and live(exe, env, "status")["owner"] is not None, txt)
    err, _ = b.tool("status")
    check("status stays open to everyone", not err)
    err, txt = a.tool("finish")
    check("the owner finishes", not err, txt)
    t = time.perf_counter()
    err, txt = b.tool("screenshot", size="small")
    usual = time.perf_counter() - t  # what a first look costs on this PC right now
    check("then the second session may work", not err, txt)
    b.tool("finish")

    # a stale request
    err, txt = a.tool("screenshot", meta={"live/generation": 0})
    check("a request from before a stop is refused", err and "no longer valid" in txt, txt)

    # disconnect in the middle of a call
    _, q = a.begin("run_actions", **WAIT)
    time.sleep(0.7)
    a.p.kill()
    t = time.perf_counter()
    err, txt = b.tool("screenshot", size="small")
    first = time.perf_counter() - t
    while err and time.perf_counter() - t < 6:
        time.sleep(0.05)
        err, txt = b.tool("screenshot", size="small")
    dt = time.perf_counter() - t
    check("a session that dies frees the desktop at once", not err and dt < usual + 1.5, f"{dt:.2f} s, first answer {first:.2f} s, a usual look {usual:.2f} s {txt[:80]}")
    print(f"     after a session died: {dt:.2f} s to the next one's first look; the usual look takes {usual:.2f} s")

    # the engine dies
    _, q = b.begin("run_actions", **WAIT)
    time.sleep(0.7)
    subprocess.run([sys.executable, "-c", f"import os,signal; os.kill({live(exe, env, 'status')['pid']}, signal.SIGTERM)"], creationflags=NOWIN)
    dt, (err, txt) = timed(q)
    check("a call running when the engine dies is answered", err and "engine stopped" in txt, f"{dt:.0f} ms {txt[:80]}")
    err, txt = b.tool("status")
    check("the next call gets a new engine", not err and live(exe, env, "status")["pid"] != engine)

    # the direct stop
    _, q = b.begin("run_actions", **WAIT)
    time.sleep(0.7)
    t = time.perf_counter()
    c = Client(exe, env)
    c.req("tools/list")
    dt = time.perf_counter() - t
    check("a session can connect while another one's call runs", dt < 2, f"{dt * 1000:.0f} ms")
    t = time.perf_counter()
    c.req("live/stop")
    ack = (time.perf_counter() - t) * 1000
    dt, (err, txt) = timed(q)
    check("stop interrupts a running call of another session", "STOPPED" in txt and dt < 500, f"ack {ack:.1f} ms, call ended {dt:.0f} ms later: {txt[:90]}")
    err, txt = b.tool("screenshot")
    check("after a stop nothing runs", err and "stopped" in txt.lower(), txt)
    b.tool("finish")
    err, txt = b.tool("screenshot")
    check("finish does not lift the stop", err, txt)
    r = live(exe, env, "resume")
    check("the command line may not lift the stop", r.get("message") == "not allowed or unknown", r)
    err, txt = b.tool("screenshot")
    check("still stopped", err)
    h = subprocess.run([exe, "--bridge", "host"], env=env, input=b"", capture_output=True, timeout=30, creationflags=NOWIN)
    check("a host the engine did not start is refused", b"live/hello" not in h.stdout and b"not the host" in h.stderr, h.stderr[-150:])
    t = time.perf_counter()
    err, txt = b.tool("live_task", objective="x")
    check("no live host configured: told at once to use the ordinary tools", err and "ordinary desktop tools" in txt, f"{(time.perf_counter() - t) * 1000:.0f} ms {txt}")
    for x in (b, c):
        x.close()

    # another program on the pipe
    try:
        with open(r"\\.\pipe\ComputerUseLive-%d-%s" % (session_id(), env["DC_LIVE_INSTANCE"]), "r+b", buffering=0) as f:
            f.write(b'{"token":"0000","role":"control"}\n')
            ans = f.read(200)
    except OSError as e:
        ans = repr(e).encode()
    check("another program on the pipe is refused", b"not allowed" in ans or b"Error" in ans, ans)

    # live tasks with a stand-in host (the first engine must have left: to this one it is a stranger)
    t = time.time()
    while engines() and time.time() - t < 10:
        time.sleep(0.2)
    exe, env = setup("b", {"enabled": True, "allowTypedControl": True})
    p = Client(exe, env)
    p.req("tools/list")
    r = live(exe, env, "say", {"text": "hello"})
    check("words without a live task are not swallowed silently", "no live task" in r.get("message", ""), r)
    host = Client(exe, env, "--bridge", "host")
    check("the host says hello", host.note(lambda m: m.get("method") == "live/hello") is not None)
    ex = Client(exe, env, "--bridge", "executor")
    names = [t["name"] for t in ex.req("tools/list")["result"]["tools"]]
    check("the live session itself has no live_task", "live_task" not in names and "click_element" in names)
    err, txt = p.tool("screenshot", size="small")  # the session has used the desktop itself, and has not even finished
    check("the session works on the desktop first", not err, txt)
    p2 = Client(exe, env)
    _, q = p.begin("live_task", meta={"progressToken": "p1"}, objective="open the thing", context="c")
    ev = host.event("task.start")
    err, txt = p2.tool("screenshot", size="small")
    check("nobody gets in between the hand-over and the first action", err and "in use" in txt, txt)
    _, q9 = p2.begin("live_task", objective="another thing")
    err, txt = Client.text(q9.get(timeout=5))
    check("a second live task is refused, not queued", err and "another task" in txt, txt)
    p2.close()
    check("the host gets the task", ev and ev["objective"] == "open the thing", ev)
    err, txt = ex.tool("screenshot", size="small")
    check("the live session may work", not err, txt)
    ev = host.event("action")
    check("actions are reported to the host without contents", ev and ev["tool"] == "screenshot" and ev["owner"] == "live", ev)
    err, txt = p.tool("screenshot")
    check("the session that handed over may not work meanwhile", err and "in use" in txt, txt)
    live(exe, env, "say", {"text": "also bold please"})
    ev = host.event("user.text")
    check("typed input reaches the host", ev and ev["text"] == "also bold please", ev)
    host.req("live/task_progress", {"task": "t1", "message": "half way"})
    n = p.note(lambda m: m.get("method") == "notifications/progress" and m["params"].get("message") == "half way")
    check("progress reaches the parent", n is not None and n["params"]["progressToken"] == "p1")
    # pause and resume
    _, q2 = ex.begin("run_actions", **WAIT)
    time.sleep(0.6)
    host.req("live/pause")
    dt, (err, txt) = timed(q2)
    check("pause interrupts", "CANCELLED" in txt and dt < 500, f"{dt:.0f} ms {txt[:90]}")
    err, txt = ex.tool("screenshot")
    check("paused: nothing runs", err and "paused" in txt, txt)
    host.req("live/resume")
    err, txt = ex.tool("screenshot", size="small")
    check("resumed", not err, txt)
    # stop, then the user's go-ahead through the host
    g = host.req("live/stop")["result"]["generation"]
    err, _ = ex.tool("screenshot")
    ok1 = err
    r = host.req("live/resume", {"generation": g - 1})
    err, _ = ex.tool("screenshot")
    check("a go-ahead from before the stop does not lift it", "error" in r and err, r)
    host.req("live/resume", {"generation": g})
    err, txt = ex.tool("screenshot", meta={"live/generation": g - 1})
    check("stop holds; after the user's go-ahead old requests stay refused", ok1 and err and "no longer valid" in txt, txt)
    err, _ = ex.tool("screenshot", size="small", meta={"live/generation": g})
    check("new ones run", not err)
    ex.tool("finish")
    host.req("live/task_result", {"task": "t1", "text": "done: 3 rows"})
    err, txt = Client.text(q.get(timeout=5))
    check("the parent gets the result", not err and txt == "done: 3 rows", txt)
    # cancelled by the parent
    i, q = p.begin("live_task", objective="second")
    host.event("task.start")
    p.cancel(i)
    ev = host.event("task.cancel")
    check("the parent's cancel reaches the host", ev and ev["task"] == "t2", ev)
    err, txt = ex.tool("screenshot", size="small")
    check("and what the live session still sends is refused", err and "task is over" in txt, txt)
    host.req("live/busy", {"busy": True})  # the user goes on talking to it
    err, txt = ex.tool("screenshot", size="small")
    check("until the user wants something again", not err, txt)
    ex.tool("finish")
    host.req("live/busy", {"busy": False})
    err, txt = p.tool("screenshot", size="small")
    check("afterwards the ordinary session may work again", not err, txt)
    p.tool("finish")
    # host dies
    _, q = p.begin("live_task", objective="third")
    host.event("task.start")
    host.p.kill()
    dt, (err, txt) = timed(q)
    check("a dying host does not leave the parent waiting", err and "stopped unexpectedly" in txt, f"{dt:.0f} ms")
    ex.close()

    # an engine of an older build (one per client) at work
    old_exe, old_env = setup("old", None)
    old = Client(old_exe, old_env)
    old.tool("screenshot", size="small")
    time.sleep(0.5)
    err, txt = p.tool("screenshot")
    check("an older engine at work is respected", err and "older Computer-Use" in txt, txt)
    old.tool("finish")
    time.sleep(3.5)
    err, txt = p.tool("screenshot", size="small")
    check("and no longer when it is done", not err, txt)

    p.close()
    old.close()
    t = time.perf_counter()
    while engines() and time.perf_counter() - t < 20:
        time.sleep(0.1)
    print(f"     engine left after {time.perf_counter() - t:.1f} s (linger 3 s)")
    check("engines leave when nobody is connected", not engines(), engines())


def session_id():
    import ctypes
    s = ctypes.c_ulong()
    ctypes.windll.kernel32.ProcessIdToSessionId(os.getpid(), ctypes.byref(s))
    return s.value


def engines():
    """Pipes of this test that still exist."""
    return [n for n in os.listdir(r"\\.\pipe") if f"test{os.getpid()}-" in n]


if __name__ == "__main__":
    try:
        main()
    finally:
        time.sleep(1)
        shutil.rmtree(ROOT, ignore_errors=True)
    print(f"{sum(results)} of {len(results)} passed")
    sys.exit(0 if all(results) else 1)
