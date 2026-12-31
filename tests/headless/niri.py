"""The cases for niri, judged by what niri reports. See suite.py."""
import json
import os
import subprocess
import sys
import time

CASES = {}


def case(f):
    CASES["niri_" + f.__name__] = f
    return f


def ask(what):
    return json.loads(subprocess.run(["niri", "msg", "-j", what], capture_output=True, text=True).stdout)


def do(*action):
    r = subprocess.run(["niri", "msg", "action", *map(str, action)], capture_output=True, text=True)
    assert r.returncode == 0, f"{action}: {r.stderr}"


def windows():
    return {w["app_id"]: w for w in ask("windows")}


def wait(what, test, seconds=10):
    deadline = time.time() + seconds
    while time.time() < deadline:
        found = test()
        if found:
            return found
        time.sleep(0.03)
    raise AssertionError(f"timed out waiting for {what}: {picture()}")


def ident(app):
    return windows()[app]["id"]


def launch(app, workspace=None):
    """A window, sent to a workspace (by its place in the row) if given."""
    subprocess.Popen(["foot", f"--app-id={app}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    wait(app, lambda: app in windows())
    if workspace:
        do("move-window-to-workspace", "--window-id", ident(app), "--focus", "false", workspace)
    time.sleep(0.05)


def join(app):
    do("consume-or-expel-window-left", "--id", ident(app))


def width(app, n):
    do("set-window-width", "--id", ident(app), n)


def height(app, n):
    do("set-window-height", "--id", ident(app), n)


def close_all():
    for w in windows().values():
        do("close-window", "--id", w["id"])
    wait("everything to close", lambda: not windows())
    time.sleep(0.1)


def visit():
    """A window out of sight may take a new size only once it is looked at."""
    spaces = ask("workspaces")
    back = next(w for w in spaces if w["is_focused"])
    for space in [w for w in spaces if w["active_window_id"] and w != back] + [back]:
        do("focus-workspace", space["name"] or space["idx"])
        time.sleep(0.2)


def picture():
    """Everything a restore is supposed to bring back."""
    visit()
    spaces = {w["id"]: w["name"] or w["idx"] for w in ask("workspaces")}
    out = {}
    for app, w in windows().items():
        at = w["layout"]
        out[app] = (
            spaces.get(w["workspace_id"]),
            w["is_floating"],
            at["pos_in_scrolling_layout"],
            [round(n) for n in at["tile_size"]],
            [round(n) for n in at["tile_pos_in_workspace_view"] or []],
        )
    return out


def same(before, slack=20):
    """Terminals only take whole lines and columns, hence the slack."""
    now = picture()
    assert now.keys() == before.keys(), f"\n  was {before}\n  now {now}"
    for app, (space, floats, pos, size, at) in before.items():
        got = now[app]
        near = all(abs(a - b) <= slack for a, b in zip(size + at, got[3] + got[4]))
        assert got[:3] == (space, floats, pos) and near, f"{app}:\n  was {before[app]}\n  now {got}\n  all {now}"


def focused():
    return next((w["app_id"] for w in ask("windows") if w["is_focused"]), None)


def settled(seconds=0.4):
    time.sleep(seconds)


def wake(*args, ok=True):
    r = subprocess.run(["hyprwake", *args], capture_output=True, text=True)
    out = r.stdout + r.stderr
    print(f"$ hyprwake {' '.join(args)}\n{out}")
    want = ok if type(ok) is int else 0 if ok else 1
    assert r.returncode == want, f"hyprwake {args} exited with {r.returncode}"
    return out


def config(text=""):
    path = f"{os.environ['XDG_CONFIG_HOME']}/hyprwake"
    os.makedirs(path, exist_ok=True)
    with open(f"{path}/config.toml", "w") as f:
        # uwsm needs a systemd of its own, and there is none in here.
        f.write("[general]\nsweep_timeout_secs = 8\ndebounce_ms = 300\n[launch]\nuse_uwsm = false\n" + text)


def stored(name):
    with open(f"{os.environ['XDG_DATA_HOME']}/hyprwake/sessions/{name}.json") as f:
        return json.load(f)


# ── cases ──

def desk():
    """a | (b over c) | d, uneven; e | f on the next; g alone on "mail"."""
    for app in "abcd":
        launch(app)
    join("c")
    for app in "ef":
        launch(app, 2)
    width("a", 400)
    width("d", 800)
    height("b", 200)
    width("e", 300)
    launch("g", 3)
    width("g", 500)
    do("set-workspace-name", "--workspace", 3, "mail")
    settled()


@case
def round_trip():
    desk()
    do("focus-window", "--id", ident("d"))
    before = picture()
    wake("save", "t")
    close_all()
    assert "3 workspace layouts put back" in wake("restore", "t")
    settled()
    same(before)
    assert focused() == "d", focused()


@case
def later_rows_first():
    """Windows come in any order, and niri makes a workspace only once there
    is something on the one before it."""
    for app, space in ("a", 1), ("b", 2), ("c", 3), ("d", 4):
        launch(app, space)
    settled()
    session_before = picture()
    wake("save", "t")
    path = f"{os.environ['XDG_DATA_HOME']}/hyprwake/sessions/t.json"
    with open(path) as f:
        session = json.load(f)
    # The later a workspace, the sooner its window.
    for client in session["clients"]:
        late = "abcd".index(client["class"])
        client["launch"]["argv"] = ["sh", "-c", f"sleep {0.9 - late * 0.3:.1f}; exec foot --app-id={client['class']}"]
    with open(path, "w") as f:
        json.dump(session, f)
    close_all()
    wake("restore", "t")
    settled()
    same(session_before)


@case
def floating_and_fullscreen():
    launch("a")
    launch("f")
    do("move-window-to-floating", "--id", ident("f"))
    width("f", 500)
    height("f", 300)
    settled()
    at = windows()["f"]["layout"]["tile_pos_in_workspace_view"]
    do("move-floating-window", "--id", ident("f"), "-x", f"{100 - at[0]:+}", "-y", f"{80 - at[1]:+}")
    launch("w", 2)
    do("fullscreen-window", "--id", ident("w"))
    settled()
    before = picture()
    assert before["f"][4] == [100, 80], before["f"]
    wake("save", "t")
    close_all()
    wake("restore", "t")
    settled()
    same(before)


@case
def layout_only():
    desk()
    before = picture()
    wake("save", "t")
    do("focus-window", "--id", ident("a"))
    # Out of its column, to the far end, and one on the wrong workspace.
    do("consume-or-expel-window-left", "--id", ident("c"))
    do("move-column-to-last")
    do("move-window-to-workspace", "--window-id", ident("d"), "--focus", "false", 2)
    width("b", 700)
    settled()
    assert picture() != before
    ids = {app: w["id"] for app, w in windows().items()}
    wake("restore", "t", "--layout-only")
    settled()
    same(before)
    assert ids == {app: w["id"] for app, w in windows().items()}, "nothing was reopened"
    assert "already as saved" in wake("restore", "t", "--layout-only", "-v")


@case
def contexts():
    desk()
    do("focus-workspace", 2)
    assert "2 windows" in wake("save", "work", "--workspace", "2")
    wake("close", "work")
    wait("e and f to close", lambda: not {"e", "f"} & windows().keys())
    assert {"a", "b", "c", "d", "g"} <= windows().keys()
    wake("open", "work")
    assert {"e", "f"} <= windows().keys()


@case
def watcher():
    launch("a")
    watch = subprocess.Popen(["hyprwake", "watch"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    assert "Watching" in watch.stdout.readline()
    launch("b", 2)

    def saved():
        try:
            return {c["class"]: c["workspace"]["name"] for c in stored("latest")["clients"]}
        except OSError:
            return {}

    # It opens on 1 and is then moved, which may be two saves.
    wait("both to be saved", lambda: saved() == {"a": "winit:1", "b": "winit:2"})
    do("move-window-to-workspace", "--window-id", ident("b"), "--focus", "false", 1)
    wait("the move to be saved", lambda: saved().get("b") == "winit:1")
    watch.terminate()
    watch.wait(5)


@case
def doctor_and_dry_run():
    desk()
    wake("save", "t")
    out = subprocess.run(["hyprwake", "doctor"], capture_output=True, text=True).stdout
    assert "niri" in out and "26" in out, out
    close_all()
    out = wake("restore", "t", "--dry-run", "-v")
    assert "niri msg action" in out and "hl.dsp" not in out, out
    assert not windows()


if __name__ == "__main__":
    if sys.argv[1:] == ["--list"]:
        print("\n".join(CASES))
    else:
        config()
        CASES[sys.argv[1]]()
