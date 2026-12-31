# Feature suggestions from related projects

Two surveys of session save and restore tools, compared against hyprwake: one
in October 2026 against 0.1.3, one in December 2026 against the development
version. This is where ideas came from and what became of them. What comes next
is in the [roadmap](ROADMAP.md).

## First survey: October 2026

| # | Suggestion | Status |
|---|---|---|
| 1 | Recover the tiling | **Done**, and the default |
| 2 | Put open windows back in place | **Done**: `restore --layout-only` |
| 3 | `.desktop` fallback, Flatpak, AppImage | **Done**, Nix wrappers too |
| 4 | Monitor hotplug and display profiles | **Done**, opt-in: `[monitors] hotplug`, `[[monitors.profiles]]` |
| 5 | Skip the next restore; snapshot at shutdown | **Done**: `restore --skip-next`, and the watcher unit's last save |
| 6 | Hooks and notifications | **Done** |
| 7 | More terminals; terminals hosting sessions | **Done** for tmux, zellij, screen, shpool, abduco and dtach, as adapters. WezTerm can be declared as a provider and is not built in |
| 8 | ssh and mosh reconnect | **Done**, as adapters that ask first |
| 9 | Rules to rewrite launch commands | **Dropped**: `[apps]`, `[providers]` and `[paths]` cover the cases that came up |
| 10 | Confirm before running again | **Done**: `[tui] confirm` |
| 11 | Snapshot history | **Done**: `history`, `restore --at`, `undo` |
| 12 | Session picker | **Done**: `pick`, and `pick --history` |
| 13 | Waybar module | **Done**: `status --waybar` |
| 14 | A session for one workspace | **Done**: contexts |
| 15 | Track `xdg-session-management` | **Partly**: `doctor` reports it. No supported compositor has it built in |
| 16 | Close programs cleanly before a shutdown | **Done**: `close --all` |
| 17 | Programs without a window | **Done**: `[launch] background` |
| 18 | Encryption | **Done** for what leaves the machine: `export`. Not for sessions at rest, which an encrypted disk covers |
| 19 | Rebuild window groups | **Done**, opt-in: `[restore] groups = "regroup"` |

## Second survey: December 2026

The field has grown from about five tools for Hyprland to dozens, most of them
Omarchy plugins. [Encore](https://github.com/cgranier/encore) (MIT) is the one
to watch.

| Idea | From | Status |
|---|---|---|
| Rebuild a workspace's tiling in one step, without touching focus or pointer | Encore | **Done** |
| End browsers as a whole, not window by window, so they keep all windows | omarchy-last-session | **Done**: `close --all` |
| Do not close a terminal in which something runs | Encore | **Done** for contexts, with `--force` |
| Say what became of each window, for scripts | PowerToys' command line, Encore's issues | **Done**: `--json`, exit code 3 |
| Restore only some of it | Encore's issues | **Done**: `restore --only` |
| Place windows that come after the restore is over | Encore's issues | **Done** |
| Put windows back after a program restarts itself | PowerToys' issues | **Done**: `[restore] follow_restarts` |
| Stop after several restores in a row | hypr-session-restore by VX1D | **Done** |
| Programs say themselves how to reopen them | Windows' restart API | **Done**: `resume-with` |
| Scrolling columns with their widths | hypr-recall, omarchy-last-session | **Done** |
| Groups through Hyprland's Lua objects | Hyprland's own tests | **Done** |
| A context per git worktree | sesh, smug | **Done**: `open --branch` |
| Back to the last context | kitty | **Done**: `switch -` |
| Web apps as themselves | nirinit's issues | **Done** |
| A session shared between machines, encrypted | resurrect.wezterm | **Done** |
| Someone else's adapters, pinned by hash | yazi's packages | **Done**: `adapters add` |
| Several monitor setups in one context | PowerToys' issues | **Dropped**: `[[monitors.profiles]]` covers it |
| Mark Chromium as cleanly ended before starting it | Encore | **Not done**: it means writing into the browser's own files |
| kitty tabs and splits | omarchy-last-session | **Not done**: kitty can save them with its own sessions |
| Editor windows to project folders from the editors' databases | Encore | **Not done**: these editors reopen their folders themselves |
| Draw a layout by hand | omaplace, omarchy-workspace-layout | **Not planned**: a different kind of tool |

## What was reviewed in October

**Hyprland**

- [hyprflow](https://github.com/isorensen/hyprflow) and both [hypr-session-restore](https://github.com/UpayanChatterjee/hypr-session-restore) versions ([upstream](https://github.com/UpayanChatterjee/hypr-session-restore) and the [Omarchy fork](https://github.com/SotoAugusto/hypr-session-restore)), the projects hyprwake comes from
- [hyprsession](https://github.com/joshurtree/hyprsession), the most popular, which its author has stopped developing
- [hyprdrover](https://github.com/S-Sigdel/hyprdrover)
- [saveland](https://github.com/MAX-786/saveland)

**Other compositors**

- [i3-resurrect](https://github.com/JonnyHaystack/i3-resurrect), [i3-layout-manager](https://github.com/klaxalk/i3-layout-manager)
- [swayrst](https://github.com/Nama/swayrst), [sway-session](https://github.com/gumieri/sway-session)
- [nirinit](https://github.com/amaanq/nirinit) for niri

**Desktop environments**

- KDE Plasma 6.7
- GNOME's session restore work
- [Another Window Session Manager](https://github.com/nlpsuge/gnome-shell-extension-another-window-session-manager), a GNOME extension
- macOS Resume

**Terminals and editors**

- [tmux-resurrect](https://github.com/tmux-plugins/tmux-resurrect) and [tmux-continuum](https://github.com/tmux-plugins/tmux-continuum)
- [zellij](https://zellij.dev/documentation/session-resurrection)
- [kitty sessions](https://github.com/kovidgoyal/kitty/blob/master/docs/sessions.rst)
- [resurrect.wezterm](https://github.com/MLFlexer/resurrect.wezterm)
- [auto-session](https://github.com/rmagatti/auto-session) and [persistence.nvim](https://github.com/folke/persistence.nvim)

**Protocol**

- The [xdg-session-management](https://isaacfreund.com/docs/wayland/xdg-session-management-v1) Wayland protocol

### Where hyprwake was already ahead in October

Most of the issues people open against other Hyprland tools are already solved
in hyprwake:

| Request elsewhere | Where | hyprwake |
|---|---|---|
| Restore the active workspace and window | hypr-session-restore #2 | done (0.1.2) |
| Magic and special workspaces | hypr-session-restore #1, hyprsession #16 | done |
| Multi-monitor | hyprdrover #6, hypr-session-restore PR #5 | done (0.1.2) |
| Never overwrite a good snapshot with an empty one | hypr-session-restore PR #4 | done, plus a guard against collapsing snapshots |
| Ghostty support | hyprflow #3 | done |
| Don't relaunch windows that are already open | hyprdrover #5 | `--missing-only` |
| Flattened Chromium argv | hypr-session-restore PR #3 | fixed in 0.1.0 |

Resuming TUI sessions by id (Claude Code, codex) has no equivalent in any
window-manager tool reviewed then. The closest analogue is the per-program
strategies in tmux-resurrect.

## Not recommended

- **Scrollback capture** (zellij, wezterm). hyprwake does not own the terminal, so this would mean per-terminal scraping. tmux and zellij users get it from their session manager.
- **Diff-based placement after each launch** (hyprflow's model). hyprwake's exec-rule placement replaced it on purpose.
- **Restoring every process** (`:all:` in tmux-resurrect). Even tmux documents this mode as dangerous; keep the allowlist model.
