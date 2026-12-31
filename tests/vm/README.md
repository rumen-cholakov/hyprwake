# Virtual machine tests

What `tests/headless` cannot cover, because it takes a whole machine: a
session that a login starts and a reboot, a logout, a power cut or a crash
ends, with hyprwake installed the way its README says. The monitors are
virtual but not anonymous: each has the EDID of a real make, model and serial.

```sh
cargo build
tests/vm/run.sh                  # everything, one machine at a time: 15 minutes
tests/vm/run.sh reboot hotplug   # some of it: about a minute each
python3 tests/vm/cases.py --list
```

`last_change_before_a_logout` is not in the list, because it fails: a tiled
window resized just before the session ends comes back in its old size.

The first run makes the image (`build.sh`: a few minutes, about 1 GB of
downloads, 2 GB on disk) in `target/scratch/vm`. It is made again when
`build.sh`, `provision.sh` or `edid.py` changes.

It needs `/dev/kvm`, 3 GB of free memory, ssh, `dbus-daemon`, `busctl`, python
and QEMU 11 or newer. On Arch a missing QEMU is unpacked beside the image from
signed packages; nothing is installed and nothing needs root. No window opens:
QEMU has no display, and ssh listens on 127.0.0.1 only, with a key made for it.
While cases run the machine has no way out to the network.

| Variable | |
|---|---|
| `VM_BIN` | the hyprwake to test; the debug build by default |
| `VM_DATE=2026/10/20` | on Arch as it was that day, for an older Hyprland (0.56.2 here) |
| `VM_TAIL` | how many lines of a failed case to print; all of it, and the journal, is in the folder named at the end |
| `VM_KEEP=1` | keep the disks of the cases there too |

## How it works

Arch's cloud image with Hyprland, uwsm and greetd. greetd logs `tester` in at
boot; the cases use ssh as root, so a logout ends the session and its systemd
for real. A case runs on the host with the helpers of `tests/headless/suite.py`,
whose `hyprctl` goes through ssh, on a disk that is thrown away. It is judged
by what Hyprland reports.

- A reboot is `systemctl reboot`; a power cut is QEMU killed with SIGKILL, which
  loses what the guest had not flushed.
- `drm.edid_firmware` gives each output its EDID, so a boot with two of them
  exchanged is the same monitors on each other's ports.
- Cables are pulled through QEMU's D-Bus display, on a bus of its own.
- `headless_suite` runs `tests/headless` in a machine without a GPU, where
  `vgem` stands in for one. `.github/workflows/compositor.yml` relies on that.
