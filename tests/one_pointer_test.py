"""One pointer, not two: Windows' mouse arrow is switched off while the AI pointer is on the real mouse and back on
everywhere else, also after the server was killed. The server's own trace is checked; whether the monitor obeys has to
be looked at (screenshots and recorders paint the arrow in by themselves).

Usage:  python -B one_pointer_test.py desktop-control.exe feasform.exe      (the form is tests/live_form.cs)
"""
import ctypes
import json
import os
import shutil
import subprocess
import sys
import time

exe, form_exe = (os.path.abspath(a) for a in sys.argv[1:3])
sys.argv = [sys.argv[0], exe]
ctypes.windll.shcore.SetProcessDpiAwareness(2)
import live_broker_test as lb

TITLE = "One pointer test"
failed = 0


def check(ok, what, detail=""):
    global failed
    failed += not ok
    print(("PASS " if ok else "FAIL ") + what + ("" if ok else f"  [{detail}]"), flush=True)


def guards():
    """pid -> the server it watches"""
    out = subprocess.run(["powershell", "-NoProfile", "-Command", "Get-CimInstance Win32_Process -Filter \"Name='desktop-control.exe'\" | Select-Object ProcessId,CommandLine | ConvertTo-Json"],
                         capture_output=True, text=True, creationflags=lb.NOWIN).stdout.strip() or "[]"
    rows = json.loads(out)
    rows = rows if isinstance(rows, list) else [rows]
    return {r["ProcessId"]: int(r["CommandLine"].split("--arrow-guard")[1].strip(' "')) for r in rows if "--arrow-guard" in (r["CommandLine"] or "")}


e, env = lb.setup("arrow", {"enabled": True})
home = os.path.dirname(e)
with open(os.path.join(home, "config.json"), "w") as f:
    json.dump({"homeApp": "windowsterminal.exe", "live": {"enabled": True}}, f)
trace, log = os.path.join(home, "engine.log"), os.path.join(home, "form.log")
env.update(DC_TRACE="1", DC_LIVE_ENGINE_LOG=trace)


def arrows():
    try:
        with open(trace, encoding="utf-8", errors="replace") as f:
            return [x.split()[1] for x in f.read().splitlines() if x in ("arrow on", "arrow off")]
    except FileNotFoundError:
        return []


c = lb.Client(e, env)
c.req("tools/list")
form = subprocess.Popen([form_exe, TITLE, "45", log, "260"])
time.sleep(1.2)
before = guards()
try:
    c.tool("focus_window", name=TITLE)
    c.tool("screenshot", window=TITLE)
    check(arrows() == [] and guards() == before, "nothing is switched off, and no guard runs, before the AI uses the real mouse", str(arrows()))
    err, t = c.tool("click", x=70, y=190)
    time.sleep(0.5)
    check(not err and arrows() == ["off"], "a click with the real mouse: the arrow is off", f"{t[:120]} {arrows()}")
    new = {k: v for k, v in guards().items() if k not in before}
    check(len(new) == 1, "one guard is running", str(new))
    err, t = c.tool("set_value", target="Name", value="Anna")
    time.sleep(0.9)
    check(not err and arrows() == ["off", "on"], "the AI pointer went to a field without the mouse: the arrow is back", f"{t[:120]} {arrows()}")
    c.tool("screenshot", window=TITLE)
    err, t = c.tool("drag", x=600, y=120, to_x=600, to_y=300)
    check(not err and arrows() == ["off", "on", "off"], "a drag: off from its start to its end, without flicker", f"{t[:120]} {arrows()}")
    c.tool("finish")
    time.sleep(0.8)
    check(arrows() == ["off", "on", "off", "on"], "the task is over: the arrow is back", str(arrows()))
    time.sleep(2.5)
    c.tool("focus_window", name=TITLE)
    c.tool("screenshot", window=TITLE)
    c.tool("click", x=70, y=190)
    time.sleep(0.3)
    check(arrows()[-1:] == ["off"], "off again for the next click", str(arrows()))
    (guard, engine), = new.items()
    k = ctypes.windll.kernel32
    k.OpenProcess.restype = ctypes.c_void_p
    k.TerminateProcess.argtypes = [ctypes.c_void_p, ctypes.c_uint]
    k.TerminateProcess(k.OpenProcess(1, False, engine), 9)  # the test's own engine, the copy in its own folder
    end = time.time() + 5
    while guard in guards() and time.time() < end:
        time.sleep(0.2)
    check(guard not in guards(), "the server was killed: its guard showed the arrow and left")
finally:
    c.close()
    u = ctypes.windll.user32
    u.FindWindowW.restype = ctypes.c_void_p
    u.PostMessageW(ctypes.c_void_p(u.FindWindowW(None, TITLE)), 16, 0, 0)
    form.wait(8)
    time.sleep(2.5)
    shutil.rmtree(lb.ROOT, ignore_errors=True)
print("ALL OK" if not failed else f"FAILED ({failed})")
sys.exit(bool(failed))
