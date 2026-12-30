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
| Nested Hyprland (agent-stack harness) | x86_64 | Real save and restore round trips in a disposable compositor inside the session, never the live one: workspace placement, title pairing, `--missing-only`, external providers, layout rebuilds (dwindle and master), and the multi-monitor release gate cases that need no hardware. Not a reboot, so not a row above. |
| Headless Hyprland (`tests/headless`) | x86_64 | The same kind of round trips from this repository, one sandboxed compositor per case: dwindle, master, floating and special workspaces, two monitors, hotplug, groups, `--layout-only`, contexts, the watcher and `undo`, `close --all`, asking before ssh, and what the save guards refuse. Hyprland 0.56.2. Not a reboot either. |
