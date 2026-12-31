"""End-to-end test of the live assistant with a real Claude session (uses the plan sign-in) on the test's own window.

Usage:  python -B live_e2e_test.py desktop-control.exe feasform.exe <scenario> [slot]
Scenarios: task addition correction question stop pause followup redirect
Speech runs with volume 0. The calling session is a stand-in MCP client; live_parent_test.py uses a real one.
"""
import ctypes, json, os, subprocess, sys, threading, time
import live_broker_test as lb
from live_broker_test import Client, check, live, results

FORM = os.path.abspath(sys.argv[2])
WHAT = sys.argv[3]
SLOT = int(sys.argv[4]) if len(sys.argv) > 4 else 0
TITLE = f"Live test {WHAT}"
HOST = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "host", "host.mjs")


def cursor():
    p = (ctypes.c_long * 2)()
    ctypes.windll.user32.GetCursorPos(p)
    return tuple(p)


def rest(exe, env):
    """Until this run's engine has left the desktop (the next one would step back for it)."""
    t = time.time()
    while lb.engines() and time.time() - t < 12:
        time.sleep(0.2)
    check("engine and host leave with the last session", not lb.engines(), f"{time.time() - t:.1f} s")


class Run:
    def __init__(self, follow=2):
        self.exe, self.env = lb.setup(WHAT, {"enabled": True, "allowTypedControl": True, "host": ["node", os.path.abspath(HOST)]})
        d = os.path.dirname(self.exe)
        self.form_log, self.host_log = os.path.join(d, "form.log"), os.path.join(d, "host.log")
        st = {"version": 1, "consent": {"narration": True}, "narration": {"volume": 0, "verbosity": "normal"}, "followUpSeconds": follow}
        with open(os.path.join(d, "settings.json"), "w") as f:
            json.dump(st, f)
        self.env.update(DC_LIVE_SETTINGS=os.path.join(d, "settings.json"), DC_LIVE_LOG=self.host_log, DC_LIVE_LINGER="4", DC_LIVE_ENGINE_LOG=os.path.join(d, "engine.log"))
        self.form = subprocess.Popen([FORM, TITLE, "150", self.form_log, str(SLOT * 40)])
        self.client = Client(self.exe, self.env)
        self.client.req("tools/list")
        time.sleep(1.2)
        self.cursor = cursor()

    def task(self, text, **a):
        self.t0 = time.time()
        return self.client.begin("live_task", {"progressToken": "p"}, objective=text, **a)[1]

    def wait(self, q, timeout=75):
        m = q.get(timeout=timeout)
        err, txt = Client.text(m)
        print(f"     answer after {time.time() - self.t0:.1f} s: {txt[:300]!r}")
        return err, txt

    def log(self, since=0):
        try:
            rows = [l.split(" ", 1) for l in open(self.form_log, encoding="utf-8").read().splitlines()]
        except OSError:
            return []
        return [(float(t) / 1000, r.replace(TITLE + " ", "", 1)) for t, r in rows if float(t) / 1000 >= since]

    def until(self, f, timeout=45):
        end = time.time() + timeout
        while time.time() < end:
            if f():
                return True
            time.sleep(0.03)
        return False

    def clicked(self, name):
        return any(r == f"click {name}" for _, r in self.log())

    def say(self, text):
        t = time.time()
        live(self.exe, self.env, "say", {"text": text})
        print(f"     +{t - self.t0:.1f} s  said {text!r}")
        return t

    def close(self):
        self.client.close()
        self.form.terminate()
        rest(self.exe, self.env)
        rows = [f"+{t - self.t0:.1f} {r}" for t, r in self.log()]
        print("     form: " + "; ".join(r for r in rows if not (("Name=" in r or "City=" in r) and len(r.split("=")[1]) < 4))[:700])
        with open(self.host_log, encoding="utf-8") as f:
            text = f.read()
        for bad in ("Madurai", "Ravi", "Alpha"):
            check(f"the host's log holds no contents ({bad})", bad not in text)
        if "-v" in sys.argv:
            print(text)
        lb.shutil.copy(os.path.join(os.path.dirname(self.exe), "engine.log"), os.path.join(os.path.dirname(lb.ROOT), f"last-{WHAT}-engine.log"))
        lb.shutil.copy(self.host_log, os.path.join(os.path.dirname(lb.ROOT), f"last-{WHAT}.log"))


def main():
    r = Run(follow=25 if WHAT == "followup" else 2)
    try:
        W = f'In the window "{TITLE}"'
        slow = f"{W} press Alpha, Bravo, Charlie, Delta and Echo in this order. Make a separate click_element call for each, with a wait_for of a control named 'Nothing' (timeout 2) between them through run_actions."
        if WHAT == "task":
            err, txt = r.wait(r.task(f"{W} set Name to Ravi and City to Madurai, tick Agree and press Submit."))
            rows = [x for _, x in r.log()]
            check("the task was done", not err and all(x in rows for x in ("Name=Ravi", "City=Madurai", "Agree=True", "click Submit")), rows[-3:])
            check("nothing was done twice", rows.count("click Submit") == 1 and rows.count("Agree=True") == 1)
            check("the user's own mouse pointer stayed where it was", cursor() == r.cursor, (r.cursor, cursor()))
        elif WHAT == "addition":
            q = r.task(slow)
            r.until(lambda: r.clicked("Alpha"))
            t = r.say("and press Refresh at the very end")
            err, txt = r.wait(q)
            c = [x for _, x in r.log() if x.startswith("click")]
            check("the addition was done in the same task, after the rest", not err and c[-1:] == ["click Refresh"] and "click Echo" in c, c)
        elif WHAT == "correction":
            q = r.task(slow)
            r.until(lambda: r.clicked("Alpha"))
            t = r.say("no, do not press the others, press Save instead")
            err, txt = r.wait(q)
            c = [x for _, x in r.log(t + 0.05) if x.startswith("click")]
            check("the correction took over", "click Save" in c and "click Echo" not in c, c)
            check("at most one step slipped through", len([x for x in c if x != "click Save"]) <= 1, c)
            s = [tt for tt, x in r.log(t) if x == "click Save"]
            print(f"     correction to new action: {s[0] - t:.1f} s" if s else "")
        elif WHAT == "question":
            q = r.task(slow)
            r.until(lambda: r.clicked("Alpha"))
            r.say("which button comes after Charlie?")
            err, txt = r.wait(q)
            c = [x for _, x in r.log() if x.startswith("click")]
            check("the question did not stop the task", not err and c == ["click " + x for x in ("Alpha", "Bravo", "Charlie", "Delta", "Echo")], c)
        elif WHAT == "stop":
            q = r.task(slow)
            r.until(lambda: r.clicked("Alpha"))
            t = r.say("stop")
            err, txt = r.wait(q)
            dt = time.time() - t
            time.sleep(4)
            late = [x for tt, x in r.log(t + 0.3) if x.startswith("click")]
            check("nothing happened after the stop", not late, late)
            check("the calling session was told at once", dt < 2.5 and "stopped the task" in txt, f"{dt:.1f} s")
            e, txt = r.client.tool("screenshot")
            check("and may not go on by itself", e and ("stopped" in txt.lower() or "in use" in txt), txt[:80])
            n = len(r.log())
            t = r.say("continue")
            check("after the user's word it goes on", r.until(lambda: r.clicked("Echo"), 50), [x for _, x in r.log()[n:]])
            c = [x for _, x in r.log() if x.startswith("click")]
            check("without repeating what was done", c.count("click Alpha") == 1, c)
        elif WHAT == "pause":
            q = r.task(slow)
            r.until(lambda: r.clicked("Alpha"))
            t = r.say("wait a moment")
            time.sleep(5)
            late = [x for tt, x in r.log(t + 0.3) if x.startswith("click")]
            check("paused: nothing happens, the task stays open", not late and q.empty(), late)
            r.say("go on")
            err, txt = r.wait(q)
            c = [x for _, x in r.log() if x.startswith("click")]
            check("then it is finished without repeats", c == ["click " + x for x in ("Alpha", "Bravo", "Charlie", "Delta", "Echo")], c)
        elif WHAT == "redirect":
            q = r.task(slow)
            r.until(lambda: r.clicked("Alpha"))
            t = r.say("forget that, set City to Salem instead")
            err, txt = r.wait(q)
            check("the new goal was reached and the old one dropped", any(x == "City=Salem" for _, x in r.log()) and not r.clicked("Echo"), [x for _, x in r.log(t)][-3:])
        elif WHAT == "followup":
            err, txt = r.wait(r.task(f"{W} set City to Madurai."))
            t = r.say("now change it to Chennai")
            ok = r.until(lambda: any(x == "City=Chennai" for _, x in r.log()), 40)
            check("a follow-up goes on in the same conversation", ok, f"{time.time() - t:.1f} s")
            time.sleep(4)
            t = time.time()
            err, txt = r.wait(r.task(f"{W} press Save."))
            check("the calling session hears about it with the next task", "Chennai" in txt and r.clicked("Save"), txt[:200])
            print(f"     warm task: {[tt for tt, x in r.log() if x == 'click Save'][0] - t:.1f} s to the click")
    finally:
        r.close()


if __name__ == "__main__":
    print(f"== {WHAT}")
    try:
        main()
    finally:
        time.sleep(1.5)
        lb.shutil.rmtree(lb.ROOT, ignore_errors=True)
    print(f"{sum(results)} of {len(results)} passed")
    sys.exit(0 if all(results) else 1)
