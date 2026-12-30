"""The cases for sway, judged by what sway reports. See suite.py."""
import json
import os
import subprocess
import sys
import time

CASES = {}


def case(f):
    CASES["sway_" + f.__name__] = f
    return f


def msg(*args):
    return json.loads(subprocess.run(["swaymsg", "-r", *args], capture_output=True, text=True).stdout)


def do(command):
    reply = msg("--", command)
    assert all(r["success"] for r in reply), f"{command}: {reply}"


def walk(node, workspace=None, floating=False):
    if node["type"] == "workspace":
        workspace = node["name"]
    if node.get("pid") and not node["nodes"]:
        yield node, workspace, floating
    for child in node["nodes"]:
        yield from walk(child, workspace, floating)
    for child in node["floating_nodes"]:
        yield from walk(child, workspace, True)


def windows():
    return {n["app_id"]: (n, ws, floating) for n, ws, floating in walk(msg("-t", "get_tree"))}


def wait(what, test, seconds=10):
    deadline = time.time() + seconds
    while time.time() < deadline:
        found = test()
        if found:
            return found
        time.sleep(0.03)
    raise AssertionError(f"timed out waiting for {what}: {picture()}")


def con(app):
    return f"[con_id={windows()[app][0]['id']}]"


def on(app, command):
    do(f"{con(app)} {command}")


def launch(app, workspace):
    """A window that opens on a workspace, without looking at it."""
    do(f'assign [app_id="^{app}$"] workspace "{workspace}"')
    do(f"exec foot --app-id={app}")
    wait(app, lambda: app in windows())
    time.sleep(0.05)


def beside(app, other, workspace, split):
    """A new window split from another one."""
    launch(app, workspace)
    on(other, "mark --add here")
    on(other, split)
    on(app, "move container to mark here")
    on(other, "unmark here")


def close_all():
    for app in windows():
        on(app, "kill")
    wait("everything to close", lambda: not windows())


def picture():
    """Everything a restore is supposed to bring back: windows, and how each
    workspace is divided."""

    def inside(node):
        if node.get("pid") and not node["nodes"]:
            return node["app_id"]
        parts = [inside(n) for n in node["nodes"]]
        if len(parts) == 1:
            return parts[0]
        if node["layout"] in ("tabbed", "stacked"):
            front = node["focus"][0]
            return ("tabs", parts, next(n["app_id"] for n in node["nodes"] if n["id"] == front))
        # A row within a row looks like one row, and comes back as one.
        row = []
        for n, part in zip(node["nodes"], parts):
            size = n["rect"]["height" if node["layout"] == "splitv" else "width"]
            row += part[1] if part[0] == node["layout"] else [(part, size)]
        return (node["layout"], row)

    tree = msg("-t", "get_tree")
    out = {}
    for output in tree["nodes"]:
        for ws in output["nodes"]:
            if ws["nodes"]:
                out[ws["name"]] = (output["name"], inside(ws))
    for app, (n, ws, floating) in windows().items():
        if floating:
            r = n["rect"]
            out[app] = (ws, (r["x"], r["y"], r["width"], r["height"]), n["sticky"])
    return out


def near(a, b, slack=3):
    if isinstance(a, (list, tuple)):
        return isinstance(b, (list, tuple)) and len(a) == len(b) and all(near(x, y, slack) for x, y in zip(a, b))
    if isinstance(a, int) and not isinstance(a, bool):
        return isinstance(b, int) and abs(a - b) <= slack
    return a == b


def same(before):
    now = picture()
    assert now.keys() == before.keys(), f"\n  was {before}\n  now {now}"
    for key in before:
        assert near(before[key], now[key]), f"{key}:\n  was {before[key]}\n  now {now[key]}"


def focused():
    return next((n["app_id"] for n, _, _ in walk(msg("-t", "get_tree")) if n["focused"]), None)


def wake(*args, ok=True, env=None):
    r = subprocess.run(["hyprwake", *args], capture_output=True, text=True, env={**os.environ, **(env or {})})
    out = r.stdout + r.stderr
    print(f"$ hyprwake {' '.join(args)}\n{out}")
    want = ok if type(ok) is int else 0 if ok else 1
    assert r.returncode == want, f"hyprwake {args} exited with {r.returncode}"
    return out


def config(text=""):
    os.makedirs("/run/w/config/hyprwake", exist_ok=True)
    with open("/run/w/config/hyprwake/config.toml", "w") as f:
        f.write("[general]\nsweep_timeout_secs = 6\n[launch]\nuse_uwsm = false\n" + text)


REGROUP = '[restore]\ngroups = "regroup"\n'


@case
def round_trip():
    config(REGROUP)
    launch("a", 3)
    beside("b", "a", 3, "splith")
    beside("c", "b", 3, "splitv")
    beside("d", "c", 3, "splith")
    on("a", "resize set width 30 ppt")
    on("b", "resize set height 25 ppt")
    on("d", "resize set width 65 ppt")
    launch("e", 3)
    launch("front", 1)
    on("front", "focus")
    before = picture()
    wake("save", "t")
    close_all()
    out = wake("restore", "t")
    assert "1 workspace layout put back" in out, out
    same(before)
    assert focused() == "front", focused()
    assert not [n["marks"] for n, _, _ in walk(msg("-t", "get_tree")) if n["marks"]], "marks left on windows"


@case
def tabs_in_a_row():
    config(REGROUP)
    launch("t1", 5)
    launch("u", 5)
    for app in ("t2", "t3"):
        beside(app, "t1", 5, "splith")
    on("t1", "layout tabbed")
    on("t3", "focus")
    launch("front", 1)
    on("front", "focus")
    before = picture()
    assert "tabs" in str(before["5"]), before
    wake("save", "t")
    close_all()
    out = wake("restore", "t")
    assert "1 window group rebuilt" in out, out
    same(before)


@case
def floating_scratchpad_and_names():
    config()
    launch("one", 1)
    launch("f", 4)
    on("f", "floating enable, resize set 700 px 500 px, move absolute position 200 px 150 px")
    on("f", "move container to workspace 4")
    launch("g", "7:mail")
    on("g", "floating enable, resize set 640 px 480 px, move absolute position 2100 px 90 px")
    launch("p", 1)
    on("p", "floating enable, sticky enable, resize set 500 px 300 px, move absolute position 900 px 600 px")
    launch("s", 1)
    on("s", "move scratchpad")
    on("one", "focus")
    time.sleep(0.2)
    before = picture()
    wake("save", "t")
    close_all()
    wake("restore", "t")
    same(before)


@case
def two_monitors():
    config()
    launch("left", 1)
    do('workspace "8" output HEADLESS-2')
    launch("x", 8)
    beside("y", "x", 8, "splitv")
    on("x", "resize set height 70 ppt")
    before = picture()
    assert before["8"][0] == "HEADLESS-2", before
    wake("save", "t")
    close_all()
    wake("restore", "t")
    same(before)


@case
def layout_only():
    config(REGROUP)
    for app in "abc":
        launch(app, 3)
    beside("d", "b", 3, "splitv")
    on("b", "resize set height 30 ppt")
    before = picture()
    wake("save", "t")
    on("d", "move container to workspace 6")
    on("a", "floating enable")
    out = wake("restore", "t", "--layout-only")
    assert "put back" in out, out
    same(before)
    assert "already there" in wake("restore", "t", "--layout-only")


@case
def watcher():
    config()
    p = subprocess.Popen(["hyprwake", "watch", "live"], stdout=open("/run/w/watch.out", "w"), stderr=subprocess.STDOUT)
    launch("a", 1)
    path = "/run/w/data/hyprwake/sessions/live.json"
    saved = lambda: os.path.exists(path) and [c["class"] for c in json.load(open(path))["clients"]]
    wait("a save", lambda: saved() == ["a"], 15)
    subprocess.run(["swaymsg", "exit"], capture_output=True)
    assert p.wait(10) == 0, open("/run/w/watch.out").read()
    assert saved() == ["a"], "the end of the session is not a desktop to save"


@case
def doctor_and_dry_run():
    config()
    launch("a", 2)
    out = wake("doctor")
    assert "sway" in out and "reachable" in out, out
    wake("save", "t")
    close_all()
    out = wake("restore", "t", "--dry-run", "-v")
    assert "swaymsg exec foot" in out, out


if __name__ == "__main__":
    if sys.argv[1] == "--list":
        print("\n".join(CASES))
    else:
        CASES[sys.argv[1]]()
