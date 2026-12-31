"""Cases run inside the box, each against a Hyprland of its own.

A case arranges real windows, has hyprwake save and restore them, and judges
the result by what Hyprland reports, not by what hyprwake says it did.
"""
import json
import os
import subprocess
import sys
import time

CASES = {}


def case(f):
    CASES[f.__name__] = f
    return f


# ── Hyprland ──

def ctl(*args):
    return subprocess.run(["hyprctl", *args], capture_output=True, text=True).stdout.strip()


def do(call):
    reply = ctl("dispatch", call)
    assert reply == "ok", f"{call}: {reply}"


def ask(what):
    for _ in range(20):
        try:
            return json.loads(ctl("-j", what))
        except ValueError:  # hyprctl gave up on a busy compositor
            time.sleep(0.05)
    raise AssertionError(f"hyprctl {what} gives no answer")


def clients():
    return [c for c in ask("clients") if c["mapped"]]


def window(cls):
    return next((c for c in clients() if c["class"] == cls), None)


def wait(what, test, seconds=10):
    deadline = time.time() + seconds
    while time.time() < deadline:
        found = test()
        if found:
            return found
        time.sleep(0.03)
    raise AssertionError(f"timed out waiting for {what}: {shape()}")


def launch(cls, ws, rules=""):
    do(f"hl.dsp.exec_cmd([[foot --app-id={cls}]], {{ workspace = '{ws} silent'{rules} }})")
    return wait(cls, lambda: window(cls))


def focus(cls):
    do(f"hl.dsp.focus({{ window = 'address:{window(cls)['address']}' }})")


def send(cls, ws):
    do(f"hl.dsp.window.move({{ workspace = '{ws}', follow = false, window = 'address:{window(cls)['address']}' }})")


def close(*names):
    for cls in names:
        do(f"hl.dsp.window.close({{ window = 'address:{window(cls)['address']}' }})")
    for cls in names:
        wait(f"{cls} to close", lambda: window(cls) is None)


def close_all():
    close(*[c["class"] for c in clients()])


def shape():
    """Everything a restore is supposed to bring back."""
    return {
        c["class"]: (c["workspace"]["name"], tuple(c["at"]), tuple(c["size"]), c["floating"], c["monitor"])
        for c in clients()
    }


def same(before, slack=2):
    now = shape()
    assert now.keys() == before.keys(), f"windows differ:\n  was {before}\n  now {now}"
    for cls, (ws, at, size, floating, monitor) in before.items():
        got = now[cls]
        near = all(abs(a - b) <= slack for a, b in zip(at + size, got[1] + got[2]))
        assert got[0] == ws and near and got[3:] == (floating, monitor), f"{cls}:\n  was {before[cls]}\n  now {got}"


def second_monitor():
    ctl("output", "create", "headless", "SIDE")
    wait("SIDE", lambda: any(m["name"] == "SIDE" for m in ask("monitors")))


# ── hyprwake ──

def wake(*args, ok=True, env=None):
    r = subprocess.run(["hyprwake", *args], capture_output=True, text=True, env={**os.environ, **(env or {})})
    out = r.stdout + r.stderr
    print(f"$ hyprwake {' '.join(args)}\n{out}")
    want = ok if type(ok) is int else 0 if ok else 1
    assert r.returncode == want, f"hyprwake {args} exited with {r.returncode}"
    return out


def config(text, general="", patience=6):
    os.makedirs("/run/w/config/hyprwake", exist_ok=True)
    with open("/run/w/config/hyprwake/config.toml", "w") as f:
        f.write(f"[general]\nsweep_timeout_secs = {patience}\n" + general + "[launch]\nuse_uwsm = false\n" + text)


def stored(name):
    with open(f"/run/w/data/hyprwake/sessions/{name}.json") as f:
        return json.load(f)


def rewrite(name, change):
    """Change a stored session's windows, by class."""
    session = stored(name)
    for client in session["clients"]:
        change(client["class"], client)
    with open(f"/run/w/data/hyprwake/sessions/{name}.json", "w") as f:
        json.dump(session, f)


def starts_with(cls, argv):
    return lambda c, client: c == cls and client["launch"].update(argv=argv)


def watching():
    w = subprocess.Popen(["hyprwake", "watch"], stdout=subprocess.DEVNULL)
    wait("the watcher", lambda: os.path.exists("/run/w/state/hyprwake/watch.pid"))
    time.sleep(0.3)
    return w


def tree():
    """a | (b over (c | d)), with uneven splits."""
    launch("a", 3)
    do("hl.dsp.focus({ workspace = '3' })")
    launch("b", 3)
    focus("a")
    do("hl.dsp.layout('splitratio 0.6 exact')")
    focus("b")
    do("hl.dsp.layout('preselect d')")
    launch("c", 3)
    focus("c")
    do("hl.dsp.layout('preselect r')")
    launch("d", 3)
    focus("b")
    do("hl.dsp.layout('splitratio 1.3 exact')")


# ── cases ──

@case
def dwindle():
    config("")
    tree()
    before = shape()
    wake("save", "t")
    close_all()
    wake("restore", "t")
    same(before)


@case
def layout_only():
    config("")
    tree()
    launch("f", 2, ", float = true, move = {200, 120}, size = {640, 400}")
    before, addresses = shape(), {c["class"]: c["address"] for c in clients()}
    wake("save", "t")
    # Scramble: other workspaces, another order, floating and not.
    for cls, ws in (("b", 5), ("d", 6), ("a", 5), ("f", 3)):
        send(cls, ws)
    do(f"hl.dsp.window.float({{ action = 'off', window = 'address:{addresses['f']}' }})")
    do(f"hl.dsp.window.float({{ action = 'on', window = 'address:{addresses['c']}' }})")
    assert shape() != before
    out = wake("restore", "t", "--layout-only")
    assert "1 workspace layout put back" in out, out
    same(before)
    assert addresses == {c["class"]: c["address"] for c in clients()}, "nothing may be relaunched"
    again = wake("restore", "t", "--layout-only")
    assert "put back" not in again and "5 already there" in again, again


@case
def master():
    config("")
    ctl("eval", "hl.config({ general = { layout = 'master' } })")
    launch("a", 4)
    do("hl.dsp.focus({ workspace = '4' })")
    for cls in ("b", "c"):
        launch(cls, 4)
    do("hl.dsp.layout('mfact exact 0.65')")
    before = shape()
    wake("save", "t")
    close_all()
    wake("restore", "t")
    same(before)


def quarters():
    """(a over c) | (b over d): no window of it can be put in without focus."""
    launch("a", 3)
    do("hl.dsp.focus({ workspace = '3' })")
    for beside, cls, side, ratio in (("a", "b", "r", 1.2), ("a", "c", "d", 0.6), ("b", "d", "d", 1.4)):
        focus(beside)
        do(f"hl.dsp.layout('preselect {side}')")
        launch(cls, 3)
        focus(beside)
        do(f"hl.dsp.layout('splitratio {ratio} exact')")


@case
def quarters_behind_your_back():
    config("")
    quarters()
    launch("here", 1)
    focus("here")
    before = shape()
    wake("save", "t")
    close("a", "b", "c", "d")
    wake("restore", "t", "--missing-only")
    same(before)
    assert ask("activewindow")["class"] == "here", ask("activewindow")
    assert ask("activeworkspace")["name"] == "1"
    options = [ctl("getoption", f"dwindle.{o}") for o in ("force_split", "default_split_ratio", "use_active_for_splits")]
    assert ["int: 0", "float: 1.000000", "bool: true"] == [o.splitlines()[0] for o in options], options
    assert not [c for c in clients() if c["tags"]], "marks left on windows"


@case
def a_stack_of_long_rows():
    """Rows many times wider than high, split into more rows: past what
    Hyprland does by itself."""
    config("")
    launch("a", 3)
    do("hl.dsp.focus({ workspace = '3' })")
    for n, cls in enumerate("bcde"):
        focus("abcd"[n])
        do("hl.dsp.layout('preselect d')")
        launch(cls, 3)
    launch("here", 1)
    focus("here")
    before = shape()
    assert max(size[0] / size[1] for _, _, size, _, _ in before.values()) > 6, before
    wake("save", "t")
    close("a", "b", "c", "d", "e")
    wake("restore", "t", "--missing-only")
    same(before)
    assert ask("activewindow")["class"] == "here", ask("activewindow")


@case
def a_workspace_in_view():
    config("")
    tree()
    before = shape()
    wake("save", "t")
    for cls in ("c", "a"):
        send(cls, 5)
        send(cls, 3)
    focus("b")
    assert shape() != before
    assert "1 workspace layout put back" in wake("restore", "t", "--layout-only")
    same(before)


@case
def a_window_that_never_comes():
    config("")
    tree()
    wake("save", "t")
    rewrite("t", starts_with("b", ["true"]))
    close_all()
    out = wake("restore", "t", "-v", ok=3)
    assert "without b, which did not open" in out, out
    now = shape()
    # a | (c | d): what is left of b's split takes its whole box.
    assert now["a"][2][0] < now["c"][2][0] + now["d"][2][0] + 40 and now["c"][1][1] == now["a"][1][1], now


@case
def what_became_of_each_window():
    config("", patience=2)
    launch("here", 1)
    launch("gone", 2)
    launch("bad", 2)
    wake("save", "t")
    rewrite("t", starts_with("bad", ["true"]))
    close("gone", "bad")
    said = json.loads(subprocess.run(["hyprwake", "restore", "t", "--missing-only", "--json"],
                                     capture_output=True, text=True, check=False).stdout)
    became = {w["class"]: w["result"] for w in said["windows"]}
    assert became == {"here": "already-open", "gone": "restored", "bad": "never-appeared"}, said
    assert not said["complete"] and said["session"] == "t", said
    address = {w["class"]: w.get("address") for w in said["windows"]}
    assert address["gone"] == window("gone")["address"] and address["bad"] is None, said


@case
def a_window_that_comes_late():
    """After the restore gave up on it, and from a process it knows nothing of."""
    config("", "debounce_ms = 200\n", patience=1)
    launch("a", 1)
    launch("b", 4)
    do(f"hl.dsp.window.float({{ window = 'address:{window('b')['address']}' }})")
    before = shape()
    wake("save", "t")
    w = watching()
    try:
        rewrite("t", starts_with("b", ["true"]))
        close_all()
        out = wake("restore", "t", ok=3)
        assert "1 never appeared" in out, out
        launch("b", 1)
        wait("b on 4", lambda: window("b")["workspace"]["name"] == "4" and window("b")["floating"])
        same(before)
        launch("b2", 1)
        time.sleep(0.6)
        assert window("b2")["workspace"]["name"] == "1", shape()
    finally:
        w.terminate()
        w.wait()


@case
def a_program_that_restarts_itself():
    """One process with three windows ends, and comes back with all of them
    in one place."""
    config("", "debounce_ms = 400\n")
    titles = {"News": "2", "Mail": "3", "Docs": "4"}

    def web(places):
        server = subprocess.Popen(["foot", "--server=/run/w/foot.sock"], stderr=subprocess.DEVNULL)
        wait("foot's server", lambda: os.path.exists("/run/w/foot.sock"))
        for title in titles:
            subprocess.Popen(["footclient", "-s", "/run/w/foot.sock", "--app-id=web", f"--title={title}", "sleep", "99"])
        wait("its windows", lambda: len(clients()) == 4)
        for c in clients():
            if c["class"] == "web" and places(c["title"]) != "1":
                do(f"hl.dsp.window.move({{ workspace = '{places(c['title'])}', follow = false, "
                   f"window = 'address:{c['address']}' }})")
        return server

    def where():
        return {c["title"]: c["workspace"]["name"] for c in clients() if c["class"] == "web"}

    launch("other", 1)
    do("hl.dsp.focus({ workspace = '1' })")  # where new windows open
    w = watching()
    try:
        server = web(titles.get)
        assert where() == titles, where()
        time.sleep(1)
        server.terminate()
        server.wait()
        wait("them to go", lambda: len(clients()) == 1)
        server = web(lambda _: "1")
        wait("them to be back", lambda: where() == titles, 5)
        # Closed one by one and opened again: that was you.
        for title in titles:
            address = next(c["address"] for c in clients() if c["title"] == title)
            do(f"hl.dsp.window.close({{ window = 'address:{address}' }})")
            time.sleep(1.6)
        server.terminate()
        server.wait()
        web(lambda _: "1")
        time.sleep(1.5)
        assert set(where().values()) == {"1"}, where()
    finally:
        w.terminate()
        w.wait()


@case
def a_group_in_a_tree():
    config("[restore]\ngroups = 'regroup'\n")
    tree()
    for cls in ("x", "y"):
        launch(cls, 3)
    members = [window(c)["address"] for c in ("b", "x", "y")]
    do(f"hl.dsp.group.toggle({{ window = 'address:{members[0]}' }})")
    for n, address in enumerate(members[1:], 2):
        assert ctl("eval", f"hl.get_window('address:{members[0]}').group:add(hl.get_window('address:{address}'), {n})") == "ok"
    do(f"hl.dsp.group.active({{ index = 2, window = 'address:{members[0]}' }})")
    before, front = shape(), window("x")["visible"]
    assert front and tabs("b") == ["b", "x", "y"]
    wake("save", "t")
    close_all()
    wake("restore", "t")
    same(before)
    assert tabs("b") == ["b", "x", "y"], tabs("b")
    assert window("x")["visible"] and not window("b")["visible"], "another tab is in front"


@case
def scrolling():
    config("")
    ctl("eval", "hl.workspace_rule({ workspace = '4', layout = 'scrolling' })")
    ctl("eval", "hl.config({ scrolling = { column_width = 0.5 } })")
    for cls, width in (("a", 0.3), ("b", 0.7), ("c", 0.5), ("d", 1.0)):
        ctl("eval", f"hl.config({{ scrolling = {{ column_width = {width} }} }})")
        launch(cls, 4)
    ctl("eval", "hl.config({ scrolling = { column_width = 0.5 } })")
    before = {c: v[2] for c, v in shape().items()}
    wake("save", "t")
    kept = stored("t")["workspaces"][0]
    assert [c["width"] for c in kept["columns"]] == [0.3, 0.7, 0.5, 1.0], kept
    close_all()
    wake("restore", "t")
    now = shape()
    assert {c: v[2] for c, v in now.items()} == before, now
    assert sorted(now, key=lambda c: now[c][1][0]) == ["a", "b", "c", "d"], now
    # Two in one column.
    focus("b")
    do("hl.dsp.layout('consume')")
    before = {c: v[2] for c, v in shape().items()}
    wake("save", "u")
    close_all()
    wake("restore", "u")
    assert {c: v[2] for c, v in shape().items()} == before, shape()


@case
def behind_a_fullscreen_window():
    config("")
    tree()
    before = shape()
    focus("c")
    do("hl.dsp.window.fullscreen({ mode = 'fullscreen', action = 'set' })")
    wait("c to fill the screen", lambda: window("c")["size"] == [1920, 1080])
    wake("save", "t")
    close_all()
    wake("restore", "t")
    wait("c to fill the screen again", lambda: window("c")["size"] == [1920, 1080])
    do(f"hl.dsp.window.fullscreen({{ mode = 'fullscreen', action = 'unset', window = 'address:{window('c')['address']}' }})")
    wait("c to shrink", lambda: window("c")["size"] != [1920, 1080])
    same(before)


@case
def a_tree_on_a_scratchpad():
    config("")
    for cls in ("a", "b", "c"):
        launch(cls, "special:magic")
    before = shape()
    launch("here", 1)
    wake("save", "t")
    close("a", "b", "c")
    wake("restore", "t", "--missing-only")
    now = shape()
    del now["here"]
    assert now == before, now
    assert not [m for m in ask("monitors") if m["specialWorkspace"]["name"]], "the scratchpad was left open"


@case
def two_masters_on_the_right():
    config("")
    ctl("eval", "hl.config({ general = { layout = 'master' } })")
    launch("a", 4)
    do("hl.dsp.focus({ workspace = '4' })")
    for cls in ("b", "c", "d"):
        launch(cls, 4)
    do("hl.dsp.layout('addmaster')")
    do("hl.dsp.layout('orientationright')")
    do("hl.dsp.layout('mfact exact 0.6')")
    before = shape()
    wake("save", "t")
    close_all()
    wake("restore", "t")
    same(before)


@case
def floating_and_special():
    config("")
    launch("f", 2, ", float = true, move = {300, 200}, size = {700, 500}")
    launch("s", "special:magic")
    launch("n", "name:mail")
    before = shape()
    wake("save", "t")
    close_all()
    wake("restore", "t")
    same(before)


@case
def two_monitors():
    config("")
    second_monitor()
    launch("a", 1)
    launch("b", 7)
    launch("f", 7, ", float = true, move = {300, 200}, size = {500, 300}")
    do("hl.dsp.workspace.move({ workspace = '7', monitor = 'SIDE' })")
    before = shape()
    assert before["a"][4] != before["b"][4], "the case needs them apart"
    side = next(m for m in ask("monitors") if m["name"] == "SIDE")
    assert before["f"][1] == (side["x"] + 300, side["y"] + 200), before["f"]
    wake("save", "t")
    close_all()
    wake("restore", "t")
    same(before)


@case
def groups():
    config("[restore]\ngroups = 'regroup'\n")
    for cls in ("a", "b", "c"):
        launch(cls, 3)
    do("hl.dsp.focus({ workspace = '3' })")
    session_tabs(["a", "b", "c"])
    wake("save", "t")
    close_all()
    wake("restore", "t")
    assert tabs("a") == ["a", "b", "c"], tabs("a")
    # And from windows that are open but apart.
    do(f"hl.dsp.group.toggle({{ window = 'address:{window('a')['address']}' }})")
    wait("the group to dissolve", lambda: not window("a")["grouped"])
    wake("restore", "t", "--layout-only", "-v")
    assert tabs("a") == ["a", "b", "c"], tabs("a")


def tabs(cls):
    names = {c["address"]: c["class"] for c in clients()}
    return [names[a] for a in window(cls)["grouped"]]


def session_tabs(names):
    do(f"hl.dsp.group.toggle({{ window = 'address:{window(names[0])['address']}' }})")
    for last, cls in zip(names, names[1:]):
        send(cls, 9)
        focus(last)
        send(cls, 3)
        for side in "lrud":
            if len(window(names[0])["grouped"]) > names.index(cls):
                break
            ctl("dispatch", f"hl.dsp.window.move({{ into_group = '{side}', window = 'address:{window(cls)['address']}' }})")
    assert tabs(names[0]) == names, tabs(names[0])


@case
def refusals_keep_what_is_stored():
    config("")
    for cls in ("a", "b", "c", "d"):
        launch(cls, 1)
    wake("save", "whole")
    wake("restore", "whole", "--force")
    kept = stored("prerestore")
    wake("save", "one", "--workspace", "1")
    wake("restore", "one", ok=False)
    assert stored("prerestore") == kept, "a refused restore replaced the kept copy"
    wake("delete", "../../../victim", ok=False)


@case
def another_login_keeps_the_last_one():
    config("")
    for cls in ("a", "b", "c"):
        launch(cls, 1)
    wake("save")
    path = "/run/w/data/hyprwake/sessions/latest.json"
    old = stored("latest")
    old["instance"] = "an earlier login"
    with open(path, "w") as f:
        json.dump(old, f)
    close("a", "b")
    wake("save")
    assert len(stored("previous")["clients"]) == 3
    assert len(stored("latest")["clients"]) == 1
    close("c")
    wake("restore", "--reason", "boot")
    assert sorted(shape()) == ["a", "b", "c"]


@case
def watcher():
    config("", "debounce_ms = 200\nsave_drop_window_secs = 3\nsave_drop_fraction = 0.9\n")
    w = watching()
    try:
        for cls in ("a", "b", "c", "d"):
            launch(cls, 1)

        def held():
            try:
                return len(stored("latest")["clients"])
            except (OSError, ValueError):
                return 0

        wait("a save", lambda: held() == 4)
        # A logout: most of them at once. The snapshot stays whole …
        close("a", "b", "c")
        time.sleep(1.2)
        assert held() == 4, "a collapsing desktop was saved"
        # … until they have stayed gone.
        wait("the retry", lambda: held() == 1)
        out = wake("undo")
        assert sorted(shape()) == ["a", "b", "c", "d"], out
        wait("a save", lambda: held() == 4)
        assert w.poll() is None, "the watcher died"
    finally:
        w.terminate()
        w.wait()


@case
def contexts():
    config("")
    launch("mail", 1)
    launch("x", 5)
    launch("y", 5)
    before = shape()
    wake("save", "thesis", "--workspace", "5")
    wake("open", "thesis")
    assert shape() == before, "everything was open already"
    wake("close", "thesis")
    assert list(shape()) == ["mail"]
    wake("open", "thesis")
    same(before)


@case
def contexts_that_are_busy_or_stay():
    config("[contexts]\nkeep = ['music']\n")
    launch("music", 5)
    do("hl.dsp.exec_cmd([[foot --app-id=foot bash -i -c 'sleep 97; exec bash']], { workspace = '5 silent' })")
    wait("the terminal", lambda: window("foot"))
    wake("save", "one", "--workspace", "5")
    launch("other", 6)
    wake("save", "two", "--workspace", "6")
    close("other")
    wake("open", "one")
    wait("the job", lambda: subprocess.run(["pgrep", "-x", "sleep"], capture_output=True).stdout)
    out = wake("switch", "two", ok=False)
    assert "sleep 97 (workspace 5)" in out and sorted(shape()) == ["foot", "music"], out
    wake("switch", "two", "--force")
    assert sorted(shape()) == ["music", "other"], shape()
    wake("switch", "-")
    assert sorted(shape()) == ["foot", "music"], shape()
    wake("close")
    assert list(shape()) == ["music"], "a shell with nothing to do is closed"


@case
def a_watcher_that_was_away():
    """What changed before a watcher started is saved, but not over the session of the last login."""
    config("", "debounce_ms = 200\n")
    launch("a", 1)
    wake("save")
    launch("b", 1)
    classes = lambda: sorted(c["class"] for c in stored("latest")["clients"])
    w = watching()
    try:
        wait("a save", lambda: classes() == ["a", "b"])
    finally:
        w.terminate()
        w.wait()
    session = stored("latest")
    session["instance"] = "the login before"
    with open("/run/w/data/hyprwake/sessions/latest.json", "w") as f:
        json.dump(session, f)
    launch("c", 1)
    w = watching()
    try:
        time.sleep(1.5)
        assert classes() == ["a", "b"], "saved before the restore had its turn"
    finally:
        w.terminate()
        w.wait()


@case
def a_moment_from_a_menu():
    config("", "debounce_ms = 200\nsave_drop_fraction = 0\n")
    w = watching()
    try:
        for cls in ("a", "b"):
            launch(cls, 2)
        wait("a save of both", lambda: os.path.exists("/run/w/data/hyprwake/sessions/latest.json")
             and len(stored("latest")["clients"]) == 2)
        close("a", "b")
        launch("c", 1)
        wait("a save of the third", lambda: [c["class"] for c in stored("latest")["clients"]] == ["c"])
        out = wake("pick", "--history", "--menu", "grep -m1 '2 windows'")
        assert sorted(shape()) == ["a", "b", "c"], out
        wake("pick", "--history", "--menu", "true")
    finally:
        w.terminate()
        w.wait()


@case
def a_program_without_a_window():
    config("background = ['tray-thing']\n")
    os.makedirs("/run/w/home/bin", exist_ok=True)
    thing = "/run/w/home/bin/tray-thing"
    with open(thing, "w") as f:
        f.write("#!/bin/bash\nwhile sleep 1; do :; done\n")
    os.chmod(thing, 0o755)

    def runs():
        return subprocess.run(["pgrep", "-f", "bin/tray-thing"], capture_output=True, text=True).stdout.split()

    p = subprocess.Popen([thing, "--quiet"])
    launch("a", 2)
    wake("save", "t")
    assert [b["program"] for b in stored("t")["background"]] == ["tray-thing"], stored("t")["background"]
    close("a")
    wake("restore", "t")
    assert len(runs()) == 1, "it was running already"
    close("a")
    p.kill()
    p.wait()
    assert "tray-thing, without a window" in wake("restore", "t", "--dry-run")
    wake("restore", "t")
    wait("the program", lambda: len(runs()) == 1)
    assert list(shape()) == ["a"]
    assert "0 windows" in wake("restore", "t", "--missing-only", "--dry-run"), "it is known to run"


@case
def only_some_of_it():
    config("")
    tree()
    launch("else", 4)
    before = shape()
    wake("save", "t")
    close("c", "d", "else")
    do("hl.dsp.focus({ workspace = '7' })")
    wake("restore", "t", "--only", "c", "--only", "d")
    now = shape()
    del before["else"]
    same(before)
    assert next(m for m in ask("monitors") if m["focused"])["activeWorkspace"]["name"] == "7"
    wake("restore", "t", "--only", "4")
    assert window("else")["workspace"]["name"] == "4"
    assert "no window and no workspace called" in wake("restore", "t", "--only", "nope", ok=False)


@case
def a_program_that_says_how():
    config("")
    do("""hl.dsp.exec_cmd([[foot --app-id=foot bash -c 'cd /usr; hyprwake resume-with --pid $$ -- agent --resume "x 1"; exec sleep 98']], { workspace = '2 silent' })""")
    wait("the terminal", lambda: window("foot"))

    def said():
        wake("save", "t", "--force")
        return stored("t")["clients"][0]["launch"]["argv"]

    wait("what it said", lambda: said()[-3:] == ["agent", "--resume", "x 1"])
    assert "/usr" in said(), said()
    close("foot")
    launch("foot", 2)
    assert "agent" not in said(), said()


@case
def a_template_for_a_branch():
    config("")
    app = "/run/w/home/app"
    git = ["git", "-C", app, "-c", "user.name=t", "-c", "user.email=t@t"]
    for args in (["init", "-qb", "main", app], [*git[1:], "commit", "-qm", "x", "--allow-empty"], [*git[1:], "branch", "fix"]):
        subprocess.run(["git", *args], check=True)
    do(f"hl.dsp.exec_cmd([[foot --app-id=foot -D {app}]], {{ workspace = '3 silent' }})")
    wait("the terminal", lambda: window("foot"))
    time.sleep(0.3)
    wake("save", "app", "--workspace", "3", "--project", app)
    close("foot")
    assert f"fix would be checked out in {app}-fix" in wake("open", "app", "--branch", "fix", "--dry-run")
    wake("open", "app", "--branch", "fix")

    def stands():
        pid = window("foot")["pid"]
        shells = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True).stdout.split()
        return shells and os.readlink(f"/proc/{shells[0]}/cwd")

    wait("the shell", lambda: stands() == f"{app}-fix")
    assert "is no worktree" not in wake("open", "app", "--branch", "nope", ok=False)


@case
def web_apps():
    """A browser with a web app comes back as both, with its tabs."""
    if subprocess.run(["which", "chromium"], capture_output=True).returncode:
        return print("skipped: no chromium")
    config("", patience=15)
    chromium = ["chromium", "--no-sandbox", "--no-first-run", "--ozone-platform=wayland", "--password-store=basic",
                "--disable-gpu", "--user-data-dir=/run/w/udd"]
    os.makedirs("/run/w/udd/Default")
    with open("/run/w/udd/Default/Preferences", "w") as f:
        json.dump({"session": {"restore_on_startup": 1}}, f)
    site = "chrome-mail.example.test__box-Default"

    def browse(*args):
        subprocess.Popen([*chromium, *args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def titles():
        return sorted(c["title"] for c in clients() if c["class"] == "chromium")

    for n in (1, 2):
        browse("--new-window", f"data:text/html,<title>page {n}</title>")
        wait("the browser", lambda: len(titles()) == n, 15)
        time.sleep(0.5)
    browse("--app=https://mail.example.test/box?x=1")
    send_to = wait("the web app", lambda: window(site))
    do(f"hl.dsp.window.move({{ workspace = '4', follow = false, window = 'address:{send_to['address']}' }})")
    time.sleep(1.5)
    pages = titles()
    wake("close", "--all")
    assert clients() == []
    argv = {c["class"]: c["launch"]["argv"] for c in stored("latest")["clients"]}[site]
    assert argv[-2:] == ["--profile-directory=Default", "--app=https://mail.example.test/box"], argv
    rewrite("latest", lambda c, client: c == "chromium" and client["launch"].update(
        argv=[a for a in client["launch"]["argv"] if "page" not in a and a != "--new-window"]))
    wake("restore")
    wait("both pages", lambda: titles() == pages, 10)
    assert window(site)["workspace"]["name"] == "4", shape()


@case
def firefox():
    """Two windows of one Firefox profile and one of another come back, each to its workspace."""
    if subprocess.run(["which", "firefox"], capture_output=True).returncode:
        return print("skipped: no firefox")
    config("", patience=20)
    prefs = {"browser.startup.page": 3, "browser.aboutwelcome.enabled": False, "browser.shell.checkDefaultBrowser": False,
             "browser.startup.homepage_override.mstone": "ignore", "datareporting.policy.dataSubmissionEnabled": False,
             "termsofuse.bypassNotification": True, "browser.sessionstore.interval": 1000}

    def titles():
        return {c["title"].split(" \u2014 ")[0]: c["workspace"]["name"] for c in clients() if c["class"] == "firefox"}

    # The way Firefox starts what its profile manager made: by path.
    for name, pages in (("one", (1, 2)), ("two", (3,))):
        os.makedirs(f"/run/w/fx/{name}")
        with open(f"/run/w/fx/{name}/user.js", "w") as f:
            f.writelines(f"user_pref({json.dumps(k)}, {json.dumps(v)});\n" for k, v in prefs.items())
        args = []
        for n in pages:
            with open(f"/run/w/page{n}.html", "w") as f:
                f.write(f"<title>page {n}</title>page {n}")
            args += ["--new-window", f"file:///run/w/page{n}.html"]
        subprocess.Popen(["firefox", "--no-remote", "--profile", f"/run/w/fx/{name}", *args],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    wait("Firefox", lambda: {"page 1", "page 2", "page 3"} <= set(titles()), 30)
    for page, ws in (("page 2", 4), ("page 3", 5)):
        address = next(c["address"] for c in clients() if c["title"].startswith(page))
        do(f"hl.dsp.window.move({{ workspace = '{ws}', follow = false, window = 'address:{address}' }})")
    time.sleep(2)
    before = titles()
    assert before == {"page 1": "1", "page 2": "4", "page 3": "5"}, before
    wake("close", "--all")
    assert clients() == []
    rewrite("latest", lambda c, client: client["launch"].update(argv=client["launch"]["argv"][:4]))
    said = wake("restore")
    wait("all pages", lambda: titles() == before, 10)
    assert "saved order" not in said, said  # by their titles, not by luck


@case
def over_ssh():
    """A terminal reconnects to a real ssh server, after asking, and `send` stores a session through it."""
    config("[adapters]\nenable = ['ssh']\n[share]\nhost = 'laptop'\n")
    ssh = "/run/w/ssh"
    there = f"{ssh}/home"
    os.makedirs(there)
    for key in ("host", "me"):
        subprocess.run(["ssh-keygen", "-qt", "ed25519", "-N", "", "-f", f"{ssh}/{key}"], check=True)
    with open(f"{ssh}/sshd_config", "w") as f:
        f.write(f"Port 2222\nListenAddress 127.0.0.1\nHostKey {ssh}/host\nAuthorizedKeysFile {ssh}/me.pub\n"
                f"StrictModes no\nUsePAM no\nPidFile none\n"
                f"SetEnv HOME={there} PATH=/run/bin:/usr/bin XDG_DATA_HOME={there}/data\n")
    with open(f"{ssh}/config", "w") as f:
        f.write(f"Host desk\nHostName 127.0.0.1\nPort 2222\nIdentityFile {ssh}/me\nUserKnownHostsFile {ssh}/known\n"
                "StrictHostKeyChecking accept-new\n"
                # The group a server gives a terminal to does not exist in here.
                "RequestTTY no\n")
    server = subprocess.Popen(["/usr/bin/sshd", "-De", "-f", f"{ssh}/sshd_config"], stderr=open(f"{ssh}/log", "w"))
    try:
        wait("sshd", lambda: "listening" in open(f"{ssh}/log").read())
        do(f"hl.dsp.exec_cmd([[foot --app-id=foot ssh -F {ssh}/config desk]], {{ workspace = '3 silent' }})")

        def logins():
            return open(f"{ssh}/log").read().count("Accepted publickey")

        wait("the connection", lambda: logins() == 1, 10)
        time.sleep(0.5)
        wake("save", "t")
        close("foot")
        wake("restore", "t")
        time.sleep(1)
        assert logins() == 1, "it connected without asking"
        assert window("foot")["workspace"]["name"] == "3"
        # There is no keyboard in here, so the answer goes to the same command outside of the terminal.
        argv = stored("t")["clients"][0]["launch"]["argv"]
        subprocess.run(argv[argv.index("hyprwake"):], input="\n", text=True, timeout=10, stdout=subprocess.DEVNULL)
        assert logins() == 2
        with open("/run/w/config/hyprwake/config.toml", "a") as f:
            f.write(f"send = ['ssh', '-F', '{ssh}/config', '{{host}}', 'hyprwake', 'import', '-', '--yes', '--force']\n")
        print(wake("send", "desk", "t"))
        with open(f"{there}/data/hyprwake/sessions/t.json") as f:
            assert json.load(f)["clients"][0]["class"] == "foot"
    finally:
        server.terminate()
        server.wait()


@case
def hotplug():
    config("[monitors]\nhotplug = true\n", "debounce_ms = 200\n")
    second_monitor()
    launch("a", 1)
    launch("b", 7)
    launch("c", 8)
    for ws in (7, 8):
        do(f"hl.dsp.workspace.move({{ workspace = '{ws}', monitor = 'SIDE' }})")
    docked = shape()
    wake("save")
    w = subprocess.Popen(["hyprwake", "watch"], stdout=subprocess.DEVNULL)
    try:
        wait("the watcher", lambda: os.path.exists("/run/w/state/hyprwake/watch.pid"))
        time.sleep(0.3)
        ctl("output", "remove", "SIDE")
        wait("the workspaces to move", lambda: len({x[4] for x in shape().values()}) == 1)
        time.sleep(2.5)
        # Sent somewhere by hand while away, so that Hyprland's own memory of
        # where it belongs is gone and only the record is left.
        for ws in (7, 8):
            ctl("dispatch", f"hl.dsp.workspace.move({{ workspace = '{ws}', monitor = 'MAIN' }})")
        second_monitor()
        side = next(m["id"] for m in ask("monitors") if m["name"] == "SIDE")
        wait("the workspaces to come back",
             lambda: [shape()[c][4] for c in "abc"] == [docked["a"][4], side, side])
    finally:
        w.terminate()
        w.wait()
    log = open("/run/w/state/hyprwake/hyprwake.log").read()
    assert "hotplug: " in log, log


@case
def close_before_shutdown():
    config("")
    for cls in ("a", "b", "c"):
        launch(cls, 1)
    wake("close", "--all")
    assert shape() == {}
    assert len(stored("latest")["clients"]) == 3
    # What the unit runs as the session stops, with the windows gone.
    wake("save", "--final")
    assert len(stored("latest")["clients"]) == 3
    wake("restore", "--skip-next")
    assert "skip" in wake("restore", "--max-age", "7d")
    assert shape() == {}
    wake("restore", "--max-age", "7d")
    assert sorted(shape()) == ["a", "b", "c"]
    assert json.loads(wake("verify", "--json"))["open"] == 3


@case
def close_all_saves_what_is_open_now():
    # No watcher: what is stored is older than the desktop, and fuller.
    config("")
    for cls in ("a", "b", "c"):
        launch(cls, 1)
    wake("save")
    close("b")
    close("c")
    launch("d", 2)
    wake("close", "--all")
    assert shape() == {}
    kept = lambda: sorted(c["class"] for c in stored("latest")["clients"])
    assert kept() == ["a", "d"], kept()
    # Again, as when a program had asked first: one window is no session.
    launch("a", 1)
    wake("close", "--all")
    assert kept() == ["a", "d"], kept()


@case
def asks_before_reconnecting():
    config("[adapters]\nenable = ['ssh']\n[providers.t]\nkind = 'terminal'\nclasses = ['term']\n"
           "binary = 'foot'\ncwd_flag = '-D'\nextra_args = ['--app-id=term']\n")
    # -F none: in here root is somebody else, and ssh trusts no config of
    # somebody else's. An ssh that needs no other machine: it waits for one to answer.
    listener = subprocess.Popen(["python3", "-c",
        "import socket; s=socket.create_server(('127.0.0.1',2222)); c=[]\nwhile True: c.append(s.accept())"])
    try:
        import socket
        def up():
            try:
                socket.create_connection(("127.0.0.1", 2222)).close()
                return True
            except OSError:
                return False
        wait("the listener", up)
        do("hl.dsp.exec_cmd([[foot --app-id=term ssh -F none -p 2222 127.0.0.1]], { workspace = '1 silent' })")
        wait("term", lambda: window("term"))
        ssh = lambda: subprocess.run(["pgrep", "-x", "ssh"], capture_output=True).returncode == 0
        wait("ssh", ssh)
        wake("save", "s")
        assert stored("s")["clients"][0]["launch"]["argv"][-9:] == [
            "hyprwake", "confirm", "--", "ssh", "-F", "none", "-p", "2222", "127.0.0.1"], stored("s")["clients"][0]
        close("term")
        wake("restore", "s")
        wait("the question", lambda: subprocess.run(["pgrep", "-f", "hyprwake confirm"], capture_output=True).returncode == 0)
        assert not ssh(), "reconnected without asking"
        # Saved again unanswered, it is still the same terminal.
        wake("save", "again")
        assert stored("again")["clients"][0]["launch"] == stored("s")["clients"][0]["launch"]
    finally:
        listener.kill()


@case
def doctor_and_status():
    config("")
    launch("a", 1)
    wake("save")
    checks = {c["name"]: c for c in json.loads(wake("doctor", "--json"))}
    assert checks["windows"]["status"] == "ok", checks["windows"]
    assert checks["config"]["status"] == "ok", checks["config"]
    assert json.loads(wake("status", "--json"))["current"] is True


if __name__ == "__main__":
    if sys.argv[1] == "--list":
        print("\n".join(CASES))
    else:
        CASES[sys.argv[1]]()
