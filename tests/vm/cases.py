"""Cases run on the host, each against a VM of its own.

A case logs a real user in to a real Hyprland on real (virtual) monitors, then
reboots, logs out, or pulls the plug. The helpers that arrange windows are the
headless suite's; here they reach the compositor over ssh. As there, a case is
judged by what Hyprland reports, not by what hyprwake says it did.
"""
import ctypes
import json
import os
import shlex
import signal
import socket
import subprocess
import sys
import time

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, "../headless")]
import edid  # noqa: E402
import suite  # noqa: E402
from suite import ask, clients, close, do, focus, same, send, wait, window  # noqa: E402

IMAGE = os.environ.get("VM_IMAGE")
QEMU = shlex.split(os.environ.get("VM_QEMU", ""))
SSH = shlex.split(os.environ.get("VM_SSH", ""))
CASES, GAPS = {}, {}


def case(f):
    CASES[f.__name__] = f
    return f


def gap(f):
    """What hyprwake cannot do yet: run by name only."""
    GAPS[f.__name__] = f
    return f


# ── the machine ──

class VM:
    """One machine with up to two monitors, named as in edid.py. With none, it
    has no graphics at all, and nobody is logged in."""

    def __init__(self, *monitors, hotplug=False):
        self.work = os.environ["VM_WORK"]
        self.monitors, self.hotplug = monitors, hotplug
        self.qemu = self.bus = None
        with socket.create_server(("127.0.0.1", 0)) as s:
            self.port = s.getsockname()[1]

    def __enter__(self):
        suite.ctl = lambda *args: self.user("hyprctl", *args, ok=None).strip()
        self.power_on()
        self.root("install -m755 /dev/stdin /usr/local/bin/hyprwake", stdin=open(os.environ["VM_BIN"], "rb"))
        return self

    def __exit__(self, *_):
        if self.monitors and self.qemu.poll() is None:
            print(f"hyprwake.log:\n{self.log()}", flush=True)
            with open(f"{self.work}/journal.txt", "w") as f:
                f.write(self.root("journalctl -q --no-pager -b -o short-precise", ok=None))
        for p in (self.qemu, self.bus):
            if p:
                p.kill()
                p.wait()

    def spawn(self, *args):
        # Whatever happens to this process, the machine goes with it.
        die = lambda: ctypes.CDLL(None).prctl(1, signal.SIGKILL)
        log = open(f"{self.work}/qemu.log", "a")
        return subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=log, stderr=log, preexec_fn=die)

    def power_on(self, *monitors):
        self.monitors = monitors or self.monitors
        gpu, extra = [], "systemd.unit=multi-user.target"
        if self.monitors:
            outputs = [dict(zip(("name", "xres", "yres"), (m, *edid.MONITORS[m][-2:]))) for m in self.monitors]
            gpu = ["-device", json.dumps({"driver": "virtio-gpu-pci", "max_outputs": 3, "outputs": outputs})]
            extra = "drm.edid_firmware=" + ",".join(
                f"Virtual-{i}:edid/{m}.bin" for i, m in enumerate(self.monitors, 1))
        display = "none"
        if self.hotplug:
            display = f"dbus,addr={self.private_bus()}"
        with open(f"{IMAGE}/cmdline") as f:
            cmdline = f.read().strip()
        self.qemu = self.spawn(
            *QEMU, "-name", "hyprwake-vm", "-nodefaults", "-enable-kvm", "-cpu", "host", "-smp", "4", "-m", "2560",
            "-kernel", f"{IMAGE}/vmlinuz", "-initrd", f"{IMAGE}/initrd",
            "-append", f"{cmdline} quiet audit=0 {extra}",
            "-drive", f"file={self.work}/disk.qcow2,if=virtio", "-device", "virtio-rng-pci",
            "-netdev", f"user,id=n0,restrict=on,hostfwd=tcp:127.0.0.1:{self.port}-:22",
            "-device", "virtio-net-pci,netdev=n0,romfile=", "-vga", "none", *gpu,
            "-display", display, "-serial", f"file:{self.work}/serial.log")
        wait_until("the machine", lambda: self.boot_id() or self.qemu.poll() is not None, 60)
        assert self.qemu.poll() is None, open(f"{self.work}/qemu.log").read()
        if self.monitors:
            wait_until("a desktop", self.has_desktop, 40)

    def power_cut(self):
        self.qemu.kill()
        self.qemu.wait()

    def power_off(self):
        self.root("poweroff", ok=None)
        self.qemu.wait(60)

    def private_bus(self):
        """A bus of our own for QEMU's D-Bus display, which plugs monitors."""
        path = f"{self.work}/bus"
        if not self.bus:
            with open(f"{path}.conf", "w") as f:
                f.write(f"<busconfig><listen>unix:path={path}</listen><auth>EXTERNAL</auth><policy context='default'>"
                        "<allow user='*'/><allow own='*'/><allow send_destination='*'/><allow receive_sender='*'/>"
                        "</policy></busconfig>")
            self.bus = self.spawn("dbus-daemon", "--nofork", f"--config-file={path}.conf")
            wait_until("the bus", lambda: os.path.exists(path))
        return f"unix:path={path}"

    def unplug(self, port):
        self.set_output(port, 0, 0)

    def plug(self, port, monitor):
        ports = {i: m for i, m in enumerate(self.monitors, 1) if m != monitor} | {port: monitor}
        files = ",".join(f"Virtual-{i}:edid/{m}.bin" for i, m in ports.items())
        self.root(f"echo {files} >/sys/module/drm/parameters/edid_firmware")
        self.set_output(port, *edid.MONITORS[monitor][-2:])
        wait("the monitor", self.has_desktop)

    def set_output(self, port, width, height):
        subprocess.run(["busctl", f"--address=unix:path={self.work}/bus", "call", "org.qemu",
                        f"/org/qemu/Display1/Console_{port - 1}", "org.qemu.Display1.Console", "SetUIInfo",
                        "qqiiuu", "527", "296", "0", "0", str(width), str(height)], check=True, capture_output=True)

    # ── inside ──

    def root(self, cmd, ok=True, stdin=subprocess.DEVNULL, seconds=60):
        # The socket's path has to be short, so it is a relative one.
        r = subprocess.run([*SSH, "-p", str(self.port), "-o", "ControlPath=ssh", "-o", "ControlMaster=auto",
                            "-o", "ControlPersist=20", "127.0.0.1", cmd], cwd=self.work,
                           stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=seconds)
        assert ok is None or (r.returncode == 0) == ok, f"{cmd}: {r.returncode}\n{r.stdout}"
        return r.stdout

    def user(self, *args, ok=True):
        return self.root("as-user " + shlex.join(args), ok)

    def write(self, path, text):
        self.user("sh", "-c", 'mkdir -p "$(dirname "$1")" && printf %s "$2" >"$1"', "sh", path, text)

    def read(self, path):
        return self.user("cat", path)

    def boot_id(self):
        try:
            return self.root("cat /proc/sys/kernel/random/boot_id")
        except (AssertionError, subprocess.TimeoutExpired):
            return None

    def reboot(self):
        old = self.boot_id()
        self.root("systemctl reboot", ok=None)
        wait_until("another boot", lambda: (self.boot_id() or old) != old, 60)
        wait_until("a desktop", self.has_desktop, 40)

    def has_desktop(self):
        try:
            return len(json.loads(suite.ctl("-j", "monitors"))) == len(self.monitors)
        except ValueError:
            return False

    def wait_for_logout(self):
        """Until nothing of the session is left, its systemd included."""
        wait_until("the logout", lambda: not self.root("pgrep -u tester", ok=None), 40)

    def login(self):
        self.root("rm -f /run/greetd.run; systemctl restart greetd")
        wait_until("a desktop", self.has_desktop, 40)

    # ── hyprwake in it ──

    def install(self, config="", lua=""):
        """hyprwake as its README has you install it on plain Hyprland."""
        with open(f"{HERE}/../headless/hyprland.lua") as f:
            lua = f.read() + "hl.config({ ecosystem = { no_update_news = true, no_donation_nag = true } })\n" + lua
        if config:
            self.write(".config/hyprwake/config.toml", config)
        said = self.user("hyprwake", "install")
        self.write(".config/hypr/hyprland.lua", lua + said[said.index("hl.on("):said.index("end)") + 4])
        suite.ctl("reload")
        wait("the watcher", lambda: "Watching for" in self.root(
            "journalctl --no-pager _SYSTEMD_USER_UNIT=hyprwake-watch.service"))
        self.root("sync")  # as one installed long ago

    def stored(self, name="latest"):
        try:
            return json.loads(self.read(f".local/share/hyprwake/sessions/{name}.json"))
        except AssertionError:
            return {"clients": []}

    def log(self):
        return self.user("cat", ".local/state/hyprwake/hyprwake.log", ok=None)

    def wait_for_save(self):
        """Until the watcher has seen the desktop as it is now, in this login."""
        login = self.root("ls -t /run/user/1000/hypr | head -1").strip()
        places = lambda windows: {c["class"]: (c["at"], c["size"]) for c in windows}
        now = places(clients())
        def held():
            s = self.stored()
            return s.get("instance") == login and places(s["clients"]) == now
        wait("a save", held, 15)

    def wait_for_restore(self, seconds=60):
        """Until the restore of this login is over, however it ended."""
        ended = """start=$(date -d "@$(stat -c %Y "$(ls -td /run/user/1000/hypr/* | head -1)/hyprland.lock")" "+%F %T")
            awk -v s="$start" '$1 " " $2 >= s && /restore (done|aborted|refused)/' /home/tester/.local/state/hyprwake/hyprwake.log 2>/dev/null"""
        print(wait_until("the restore", lambda: self.root(ended, ok=None), seconds), flush=True)


def wait_until(what, test, seconds=10):
    deadline = time.time() + seconds
    while time.time() < deadline:
        found = test()
        if found:
            return found
        time.sleep(0.1)
    raise AssertionError(f"timed out waiting for {what}")


def shape():
    """The headless suite's, but each window relative to its monitor, and the
    monitor by what it is: neither depends on which port it is in."""
    monitors = {m["id"]: m for m in ask("monitors")}
    found = {}
    for c in clients():
        m = monitors[c["monitor"]]
        at = (c["at"][0] - m["x"], c["at"][1] - m["y"])
        name = c["workspace"]["name"]
        # A scratchpad opens on whichever monitor is in use.
        where = None if name.startswith("special") else f"{m['model']} {m['serial']}"
        found[c["class"]] = (name, at, tuple(c["size"]), c["floating"], where)
    return found


def launch(cls, ws, rules="", args=""):
    """As a user of uwsm starts a program: in a unit of its own."""
    do(f"hl.dsp.exec_cmd([[uwsm-app -- foot --app-id={cls} {args}]], {{ workspace = '{ws} silent'{rules} }})")
    return wait(cls, lambda: window(cls))


suite.shape, suite.launch = shape, launch


def arrange():
    """Everything a session has: an uneven tree, floating windows, a
    scratchpad, a terminal somewhere, and a second monitor in use."""
    suite.tree()
    launch("f", 2, ", float = true, move = {200, 120}, size = {640, 400}")
    launch("s", "special:magic")
    launch("x", 7)
    do("hl.dsp.workspace.move({ workspace = '7', monitor = 'Virtual-2' })")
    do("hl.dsp.focus({ workspace = '7' })")
    launch("y", 7)
    focus("x")
    do("hl.dsp.layout('splitratio 0.7 exact')")
    # And one out of sight on it.
    launch("v", 8)
    do("hl.dsp.workspace.move({ workspace = '8', monitor = 'Virtual-2' })")
    do("hl.dsp.focus({ workspace = '8' })")
    launch("w", 8)
    focus("v")
    do("hl.dsp.layout('splitratio 0.6 exact')")
    for ws in (3, 7):
        do(f"hl.dsp.focus({{ workspace = '{ws}' }})")
    launch("foot", 5, args="-D /home/tester/work")  # last: a resize alone tells the watcher nothing
    return shape()


def view():
    """What each monitor shows, and which window has the focus."""
    shown = {f"{m['model']} {m['serial']}": m["activeWorkspace"]["name"] for m in ask("monitors")}
    return shown, ask("activewindow").get("class")


def visit():
    """Show every workspace once. A workspace moved to another monitor while
    hidden is laid out there only when it is next seen."""
    was = view()
    for ws in ask("workspaces"):
        if ws["name"].isdigit():
            do(f"hl.dsp.focus({{ workspace = '{ws['name']}' }})")
    for name in was[0].values():
        do(f"hl.dsp.focus({{ workspace = '{name}' }})")
    if was[1]:
        focus(was[1])


def back(vm, before, seen):
    """The restore of this login is over, and everything is where it was."""
    vm.wait_for_restore()
    now = view()
    visit()
    same(before)
    assert now == seen, f"shown and focused:\n  was {seen}\n  now {now}"


# ── cases ──

@case
def reboot():
    with VM("dell", "aoc") as vm:
        vm.install()
        before, seen = arrange(), view()
        vm.wait_for_save()
        for boot in ("first", "second"):  # with nothing touched in between
            print(f"── {boot} reboot")
            vm.reboot()
            back(vm, before, seen)
            foot = window("foot")["pid"]
            shell = lambda: vm.root(f"readlink /proc/$(pgrep -o -x bash -P {foot})/cwd", ok=None).strip()
            try:
                wait("its shell", lambda: shell() == "/home/tester/work")
            except AssertionError:
                raise AssertionError(shell() + vm.root("ps -u tester -o pid,ppid,stat,etimes,args"))
            vm.wait_for_save()


@case
def floating_out_of_sight():
    # On a workspace that opens on the first monitor and is then moved to the
    # second, which is larger: 0.57 fits a window into the one it opens on.
    with VM("eizo", "dell") as vm:
        vm.install()
        launch("a", 1)
        launch("g", 8, ", float = true, move = {300, 200}, size = {500, 300}")
        do("hl.dsp.workspace.move({ workspace = '8', monitor = 'Virtual-2' })")
        do("hl.dsp.focus({ workspace = '8' })")
        launch("h", 8, ", float = true, move = {1350, 700}, size = {520, 340}")
        for ws in (2, 1):
            do(f"hl.dsp.focus({{ workspace = '{ws}' }})")
        before, seen = shape(), view()
        assert before["h"][1:3] == ((1350, 700), (520, 340)), before
        vm.wait_for_save()
        vm.reboot()
        vm.wait_for_restore()
        assert view() == seen, view()
        same(before)  # as it is, and as it is once seen
        visit()
        same(before)


# How people leave. Omarchy closes every window first.
WAYS = {
    "uwsm stop": "as-user uwsm stop",
    "Omarchy": """as-user sh -c 'nohup sh -c "sleep 2; uwsm stop" >/dev/null 2>&1 &
        hyprctl -j clients | grep -o "0x[0-9a-f]*" | sort -u | while read -r a; do
            hyprctl dispatch "hl.dsp.window.close({ window = \\"address:$a\\" })"; done'""",
    "exit": "as-user hyprctl dispatch 'hl.dsp.exit()'",
    "terminate": "loginctl terminate-user tester",
}


@case
def logout():
    with VM("dell", "aoc") as vm:
        vm.install()
        before, seen = arrange(), view()
        vm.wait_for_save()
        for way, cmd in WAYS.items():
            print(f"── {way}")
            # Four restores in as many minutes look like a login that crashes.
            vm.user("rm", "-f", ".local/state/hyprwake/unattended-restores")
            vm.root(cmd, ok=None)
            vm.wait_for_logout()
            held = sorted(c["class"] for c in vm.stored()["clients"])
            assert held == sorted(before), f"{way}: the snapshot has only {held}"
            vm.login()
            back(vm, before, seen)
            vm.wait_for_save()


@gap
def last_change_before_a_logout():
    # Resizing a tiled window is announced to nobody: only the snapshot the
    # unit takes as it stops can have it.
    with VM("dell", "aoc") as vm:
        vm.install()
        arrange()
        vm.wait_for_save()
        focus("x")
        do("hl.dsp.layout('splitratio 0.45 exact')")
        before, seen = shape(), view()
        vm.root(WAYS["uwsm stop"], ok=None)
        vm.wait_for_logout()
        vm.login()
        back(vm, before, seen)


def leave_after_the_restore(seconds):
    # What the watcher and the unit find as the desktop goes down is not to
    # replace what the restore came from.
    with VM("dell", "aoc") as vm:
        vm.install()
        before, seen = arrange(), view()
        vm.wait_for_save()
        vm.reboot()
        vm.wait_for_restore()
        time.sleep(seconds)
        # A browser takes its time to go: the last to be seen when all else has.
        do("hl.dsp.exec_cmd([[systemd-run --user --scope -p KillSignal=SIGCONT -p TimeoutStopSec=3 "
           "foot --app-id=slow]], { workspace = '1 silent' })")
        wait("slow", lambda: window("slow"))
        vm.reboot()
        vm.wait_for_restore()
        if window("slow"):
            close("slow")
        now = view()
        visit()
        same(before)
        assert now[0] == seen[0], f"shown: was {seen[0]}, now {now[0]}"


@case
def reboot_as_the_restore_ends():
    leave_after_the_restore(0)


@case
def reboot_two_seconds_after_the_restore():
    leave_after_the_restore(2)


def lost_power(busy):
    with VM("dell", "aoc") as vm:
        vm.install()
        before = arrange()
        vm.wait_for_save()
        launch("late", 9)
        if busy:
            vm.root("as-user sh -c 'while :; do hyprwake save --force; hyprwake save other; done' >/dev/null 2>&1 &")
            time.sleep(1.7)
        else:
            vm.user("hyprwake", "save")
        vm.power_cut()
        vm.power_on()
        for path in vm.user("find", ".local/share/hyprwake", "-type", "f").split():
            print(path)
            text = vm.read(path)
            for line in [text] if ".json" in path and ".jsonl" not in path else text.splitlines():
                json.loads(line)
        print("latest:", sorted(c["class"] for c in vm.stored("latest")["clients"]))
        vm.wait_for_restore()
        found = shape()
        assert "late" in found, "a save that had reported success is gone"
        close("late")
        visit()
        same(before)


@case
def power_cut_after_a_save():
    lost_power(busy=False)


@case
def power_cut_during_saves():
    lost_power(busy=True)


def on_other_ports(first, second):
    with VM(first, second) as vm:
        vm.install("[monitors]\nmissing = 'remap'\n")
        before, seen = arrange(), view()
        vm.wait_for_save()
        vm.power_off()
        vm.power_on(second, first)
        back(vm, before, seen)
        print(vm.user("hyprwake", "verify", ok=None))


@case
def monitors_on_other_ports():
    on_other_ports("dell", "aoc")


@case
def same_model_on_other_ports():
    on_other_ports("hp1", "hp2")


@case
def monitors_that_look_the_same():
    # One model, one dummy serial, nothing moved: only the port tells them apart.
    with VM("twin", "twin") as vm:
        vm.install("[monitors]\nmissing = 'remap'\n")
        launch("a", 1)
        launch("b", 7)
        do("hl.dsp.workspace.move({ workspace = '7', monitor = 'Virtual-2' })")
        on = lambda: {c["class"]: c["monitor"] for c in clients()}
        before = on()
        vm.user("hyprwake", "save", "t")
        suite.close_all()
        vm.user("hyprwake", "restore", "t")
        assert on() == before, f"was {before}, now {on()}"


@case
def rotated_and_scaled():
    lua = """
hl.monitor({ output = 'desc:Dell Inc. DELL P2419H 7WL3QQ2', mode = 'preferred', position = '0x0', scale = 1.25, transform = 1 })
hl.monitor({ output = 'desc:AOC 24G2W1G4 ATNL81A011221', mode = 'preferred', position = '864x200', scale = 1.5 })
"""
    with VM("dell", "aoc") as vm:
        vm.install(lua=lua)
        got = [(m["transform"], m["scale"]) for m in ask("monitors")]
        assert got == [(1, 1.25), (0, 1.5)], got
        before, seen = arrange(), view()
        vm.wait_for_save()
        vm.reboot()
        back(vm, before, seen)


def unplug_and_plug(port):
    with VM("dell", "aoc", hotplug=True) as vm:
        vm.install("[monitors]\nhotplug = true\n")
        docked = arrange()
        vm.wait_for_save()
        vm.unplug(2)
        wait("the workspaces to move", lambda: len({c["monitor"] for c in clients()}) == 1)
        time.sleep(5)
        # Sent somewhere by hand while away, so that Hyprland's own memory of
        # where they belong is gone and only the record is left.
        for ws in (2, 5, 7, 8):
            suite.ctl("dispatch", f"hl.dsp.workspace.move({{ workspace = '{ws}', monitor = 'Virtual-1' }})")
        vm.plug(port, "aoc")
        wait("hyprwake", lambda: "attached;" in vm.log(), 15)
        monitors = lambda s: {cls: s[cls][4] for cls in s}
        wait("the workspaces to come back", lambda: monitors(shape()) == monitors(docked), 15)
        visit()
        same(docked)


@case
def hotplug():
    unplug_and_plug(2)


@case
def hotplug_into_another_port():
    unplug_and_plug(3)


@case
def compositor_crash():
    with VM("dell", "aoc") as vm:
        vm.install()
        before = arrange()
        vm.wait_for_save()

        def crash(signal_name):
            print(f"── SIG{signal_name}")
            old = vm.root("pgrep -x Hyprland")
            vm.root(f"pkill -{signal_name} -x Hyprland")
            # start-hyprland starts another, without your configuration.
            wait_until("another Hyprland", lambda: vm.root("pgrep -x Hyprland", ok=None) not in ("", old), 30)
            wait_until("a desktop", vm.has_desktop, 30)

        def all_back():
            """Not to the pixel: Hyprland has a bar of its own on one monitor, and other borders."""
            visit()
            now = shape()
            place = lambda s: {c: (w[0], w[3], w[4]) for c, w in s.items()}
            assert place(now) == place(before), f"was {before}\nnow {now}"
            assert vm.log().count("layout on workspace 7 rebuilt"), vm.log()

        crash("ABRT")
        suite.ctl("reload")  # the dialog's "Load config"
        wait("word of it", lambda: "The session it had, 11 windows, is kept" in vm.log(), 20)
        launch("term", 1)  # one opens a terminal to see what is left
        time.sleep(4)
        print(vm.user("hyprwake", "list"))
        vm.user("hyprwake", "restore", "--reason", "crash")
        close("term")
        all_back()
        wait("a save", lambda: len(vm.stored()["clients"]) == 11, 15)
        vm.write(".config/hyprwake/config.toml", "[restore]\nafter_crash = true\n")
        vm.user("systemctl", "--user", "restart", "hyprwake-watch.service")
        crash("KILL")
        vm.wait_for_restore()
        all_back()


@case
def headless_suite():
    # tests/headless where there is no GPU, as on a CI runner: vgem has the
    # device that Mesa wants, and draws nothing itself.
    with VM() as vm:
        vm.root("ls /dev/dri | grep renderD", ok=False)
        vm.root("modprobe vgem && udevadm settle && chmod a+rw /dev/dri/*")
        repo = os.path.realpath(f"{HERE}/../..")
        tar = subprocess.Popen(["tar", "-C", repo, "-c", "tests/headless"], stdout=subprocess.PIPE)
        vm.root("mkdir /opt/hyprwake && tar -C /opt/hyprwake --no-same-owner -x", stdin=tar.stdout)
        said = ""
        for suite_name in ("", "sway", "niri"):
            out = vm.root("as-user env HEADLESS_BIN=/usr/local/bin HEADLESS_JOBS=2 HEADLESS_TIMEOUT=120 TMPDIR=/home/tester "
                          f"/opt/hyprwake/tests/headless/run.sh {suite_name}", ok=None, seconds=280)
            print(out, flush=True)
            assert "ok " in out
            said += out
        assert "FAIL" not in said


if __name__ == "__main__":
    if sys.argv[1] == "--list":
        print("\n".join(CASES))
    else:
        (CASES | GAPS)[sys.argv[1]]()
