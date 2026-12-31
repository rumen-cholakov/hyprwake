# Compatibility matrix

This tracks environments confirmed by a real reboot, rather than assuming
that a package build or a unit test proves a desktop setup works. Please file a
[compatibility report](https://github.com/rumen-cholakov/hyprwake/issues/new?template=compatibility_report.md)
with the requested details; maintainers add confirmed reports here with a link
to their evidence.

| Omarchy | Hyprland | Architecture | Terminal | Browser | Monitor setup | Result | Evidence |
|---|---|---|---|---|---|---|---|
| 4.5.0 | 0.56.2 | x86_64 | foot | Google Chrome | Laptop panel only | 27 and 28 December 2026: 15 and 13 windows launched on 7 workspaces, layouts rebuilt; none failed, none missing | Maintainer's own machine, from `hyprwake.log` |

## Automated coverage

| Coverage | Architectures | What it establishes |
|---|---|---|
| Unit and CLI tests | x86_64, aarch64 | Capture, matching, restore planning, and package build logic work without a compositor |
| Arch package validation | x86_64 | The PKGBUILD passes `makepkg --printsrcinfo` and `namcap` |
| Headless Hyprland (`tests/headless`) | x86_64 | 37 real save and restore round trips, one sandboxed compositor per case: dwindle, master, scrolling, floating and special workspaces, two monitors, hotplug, groups, late windows, contexts, history, the watcher, Chromium with its web apps, two Firefox profiles, a real ssh server, and what the save guards refuse. Hyprland 0.56.2, and 0.57.2 without Firefox |
| Headless sway and niri | x86_64 | 7 cases each, on sway 1.12, and on niri 26.04 and 26.12 |
| Virtual machine (`tests/vm`) | x86_64 | 14 cases with a real login through uwsm and monitors that have a make, model and serial: reboots, four ways to log out, power cuts, a crash of Hyprland, hotplug, exchanged, rotated and scaled monitors, and two that look the same. Hyprland 0.56.2 and 0.57.2. A 15th runs the headless suites without a GPU, on 0.57.2 |

None of these is a reboot of somebody's computer, so none is a row above.
