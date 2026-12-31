# hyprwake

[![CI](https://github.com/rumen-cholakov/hyprwake/actions/workflows/ci.yml/badge.svg)](https://github.com/rumen-cholakov/hyprwake/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/rumen-cholakov/hyprwake?display_name=tag&sort=semver)](https://github.com/rumen-cholakov/hyprwake/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Reopen your Hyprland, sway or niri session after a reboot: the same windows, on
the same workspaces, with each terminal back in the directory it was in and
supported TUIs resumed where they can be.

macOS calls this "reopen windows when logging back in". It is not a memory
image — those are bound to the kernel that wrote them and die at the next
kernel update. It is a record of what was open and how to open it again.

```
hyprwake save                 # snapshot now
hyprwake restore              # bring it back
hyprwake install              # do both automatically, forever
hyprwake doctor               # what would happen if you did
```

## What it restores

| | |
|---|---|
| Windows | relaunched from the argv recorded in `/proc`, not guessed from the window class |
| Workspaces | including named workspaces and scratchpads (`special:*`) |
| Terminals | reopened in the shell's working directory |
| TUIs | `nvim`, `yazi`, `btop`, `lazygit`… relaunched inside the terminal, in their own directory |
| Sessions | a program that can reopen its own session is asked to — Claude Code and codex come back on the same conversation, not a blank one |
| Floating windows | pixel-exact position and size |
| Tiling | each workspace's dwindle tree, master layout or scrolling columns, read back from window geometry and put back in one step once its windows are there |
| Window state | pinned, fullscreen, maximized |
| Window groups | opt-in: rebuilt as groups, tabs in their saved order and the same one in front; separate windows otherwise |
| Browser profiles | one window per profile, each on its own workspace — Chromium family via `Local State`, Firefox family via `profiles.ini` |
| Web apps | as themselves, after the browser they belong to |
| Programs without a window | those you name, such as a chat in the tray |
| Focus | never stolen — everything is placed silently, in the background |

## How it works

Windows are not launched and then chased around. Each program is started
through Hyprland's own `exec_cmd` dispatcher carrying window rules, so the
compositor places the window the instant it maps — right workspace, right
geometry, no polling, no race, no focus theft.

That covers every program the compositor can attribute to the process it
spawned. Single-instance programs — browsers, Electron apps, Obsidian — hand
the request to an already-running process instead, and their window arrives
unattributed. A sweep afterwards pairs those strays with their saved entry by
window class — preferring an entry already on the window's workspace, then one
whose title it shares, so two VS Code windows from one process each find
their own folder's workspace — and places them explicitly. `--verbose` says
what decided each pairing, and the report counts any that only saved order
could decide.

A window that comes after all that, or one whose program restarts itself to
update, is put in its place by the watcher.

Saving runs off the compositor's event socket. `hyprwake watch` saves a couple of
seconds after the layout stops changing, so a crash or a power cut costs you
nothing, while an idle desktop writes nothing at all.

### sway and niri

`hyprwake` finds out which compositor it runs under. Under sway, splits, tabs,
floating windows and the scratchpad come back; under niri, columns with their
widths and heights, floating and fullscreen windows, and the order of
workspaces. Two things are different on niri: a window opens in front of you
before it can be moved to its place, and columns that showed tabs come back
stacked, because niri does not say which did.

A session saved under one compositor can be restored under another, as far as
that one can do the same.

## Install

```sh
cargo install --git https://github.com/rumen-cholakov/hyprwake --tag v0.2.0
```

This page describes the development version. What is newer than v0.2.0 is under
*Unreleased* in the [changelog](CHANGELOG.md).

Or take the binary from a [release](https://github.com/rumen-cholakov/hyprwake/releases)
and put it on your PATH, or build a package from the `PKGBUILD` in this repo. It
packages the release it names, so check out that release's tag first:

```sh
makepkg -si
```

There are also a `flake.nix`, a spec file for Fedora and settings for
`cargo deb`; see [Packaging](#packaging).

Then wire it into the desktop:

```sh
hyprwake install
```

That installs a systemd user unit for the watcher — bound to
`graphical-session.target`, `Restart=always`, so a watcher that dies comes
back instead of leaving you unprotected until the next reboot. As the session
stops, the unit takes one last snapshot, which is dropped if windows are
already gone. `doctor` says when the installed unit is from an older version;
`hyprwake install` updates it.

On Omarchy it also drops three hooks: restore and the watcher into
`post-boot.d`, and an exact snapshot into `post-update.d` so the
update-then-reboot path always has a fresh session. Anywhere else the same
command prints what to add to the startup of your compositor.

Take a first snapshot so there is something to come back to:

```sh
hyprwake save
```

### First Omarchy reboot

Before trusting an automatic restore, check the plan it will use:

```sh
hyprwake save
hyprwake restore --dry-run
hyprwake install
hyprwake doctor
```

When `doctor` reports no failures, reboot. Remove the hooks and watcher again
at any time with `hyprwake uninstall`.

## Help test Hyprwake

If it works (or fails) on your desktop, [open a compatibility report](https://github.com/rumen-cholakov/hyprwake/issues/new?template=compatibility_report.md).
Include your Omarchy and Hyprland versions, terminal, browser, monitor setup,
and the result after a reboot. Please remove private paths, window titles, and
command-line arguments before posting logs or snapshots. Confirmed setups are
tracked in [the compatibility matrix](docs/COMPATIBILITY.md).

## Usage

```sh
hyprwake save [NAME]            # snapshot; NAME defaults to "latest"
hyprwake restore [NAME]         # reopen it
hyprwake restore --dry-run      # print the plan instead of running it;
                                # -v shows every dispatch
hyprwake restore --dry-run --json  # the same plan, as structured actions
hyprwake restore --max-age 7d   # skip a session older than this
hyprwake restore --force        # restore even though windows are open
hyprwake restore --missing-only # open only what is missing, leave the rest
hyprwake restore --only slack   # just this class or workspace; can be repeated
hyprwake restore --layout-only  # launch nothing, put open windows back
hyprwake restore --topology saved  # only onto the monitors it was saved on
hyprwake restore --at "yesterday 17:00"  # the desktop as it was then
hyprwake restore --skip-next    # not at the next login, just this once
hyprwake undo                   # reopen what you closed in the last 10 minutes
hyprwake history                # the desktops this session went through
hyprwake diff                   # what is missing, unexpected or moved, by class
hyprwake diff --at 2h           # the same, against two hours ago
hyprwake verify                 # score how closely the desktop matches
hyprwake pick                   # choose a session from a menu
hyprwake pick --history         # or a desktop from the history
hyprwake edit NAME              # in $EDITOR; checked before it is stored
hyprwake list -v                # saved sessions, and what is in them
hyprwake delete NAME
hyprwake key                    # your public key, for exports made to you
hyprwake export NAME -o FILE    # encrypted; --to KEY for another machine
hyprwake import FILE            # shows what it would run, then stores it
hyprwake send HOST [NAME]       # the same over ssh, in one step

hyprwake watch                  # save when the layout settles (event-driven)
hyprwake watch --replace        # take over from a watcher already running
hyprwake daemon                 # save on a timer instead
hyprwake autosave --install     # timestamped snapshots via a systemd timer
hyprwake autosave --now         # snapshot and rotate

hyprwake status                 # concise restore/watcher health summary
hyprwake doctor                 # check the whole pipeline
hyprwake doctor --json          # same checks, structured for local scripts
hyprwake status --waybar        # one line for a Waybar custom module
hyprwake providers [CLASS]      # which provider handles each window class
hyprwake adapters               # support for more programs, and what is on
hyprwake adapters add FILE      # take in somebody else's, after showing what it runs
hyprwake close --all            # save, then close every window before a shutdown
hyprwake completions bash       # or zsh, fish
hyprwake support-bundle         # sanitized diagnostic report for an issue
hyprwake config --init          # write a config seeded from this machine
```

Named sessions are ordinary snapshots you can keep: `hyprwake save work`, then
`hyprwake restore work` whenever you want that layout back.

In scripts, `restore --json` and `open --json` say what became of each window,
and the exit code says how it went:

| Code | Meaning |
|---|---|
| 0 | Everything worked, or there was nothing to do |
| 1 | Nothing was done; the reason is on stderr |
| 2 | The command line was wrong |
| 3 | Some windows or layouts did not come back |

After a 3, `restore --missing-only` tries the rest again. A plain `restore` could
open the others twice.

### Contexts

A context is a session limited to some workspaces, which opens and closes as
one thing beside whatever else is open:

```sh
hyprwake save thesis -w 3 -w 4  # what is on workspaces 3 and 4
hyprwake close thesis           # save it as it is now, close its windows
hyprwake open thesis            # bring it back; the rest is left alone
hyprwake switch on-call         # close the open context, open another
hyprwake switch -               # and back
```

A context is not closed while something runs in one of its terminals that would
not come back, such as a build. hyprwake names what it is, and `--force` closes it
anyway. Windows named in `[contexts] keep` always stay open.

With `--project DIR` it becomes a template. Paths under that directory follow
whichever directory you open it for:

```sh
hyprwake save rust-dev -w 5 --project ~/Work/hyprwake
hyprwake open rust-dev --project ~/Work/other-crate
hyprwake open rust-dev --branch fix-login   # in that branch's git worktree
```

`--branch` makes the worktree if there is none, beside the project:
`~/Work/hyprwake-fix-login`. The branch has to exist.

### History

Every save that finds a changed desktop is also added to a history, kept for
14 days (`[history] days`, 0 for none). `restore --at`, `diff --at` and `undo`
read it, and a session you deleted can be brought back from it. It is stored
beside the sessions, as private as they are.

### Other machines

`hyprwake export` writes a session encrypted with
[age](https://age-encryption.org), to your own key or to the one
`hyprwake key` prints on another machine. `hyprwake import` moves paths to the
home directory there, shows the commands the session would run, and asks
before storing it. `hyprwake send HOST` does both over ssh, without asking.
Several machines can also share a synced folder. See
[docs/SHARING.md](docs/SHARING.md).

## Safety rails

Unattended saving is only safe with guards, and the ones here were learned the
hard way:

- **An empty save never overwrites a populated session.** Logout and reboot
  close every window before the session ends; a periodic save landing in that
  gap would otherwise destroy the snapshot exactly when it is needed.
- **Nor does a collapsing one.** Losing most of the windows seconds after a
  full snapshot is a session being torn down, not rearranged — the same gap,
  caught before it reaches zero. A desktop genuinely emptied over minutes is
  a real change and is recorded. `--force` overrides, and
  `save_drop_fraction = 0.0` turns it off.
- **Restore refuses a populated desktop.** More than a few windows open means
  this is not a fresh login, and restoring would duplicate everything.
  `--force` overrides it; `--missing-only` is usually what you actually
  wanted — it opens what is absent and leaves everything else alone.
- **Sessions age out.** The boot hook passes `--max-age`, so a machine that
  has been off for a week does not reopen last week's work. The session is
  not lost: it is kept as `previous`, and the notification says so.
- **The last login is set aside.** The first save of a login replaces what the
  login before it left, so that is first kept as `previous`.
- **One restore at a time**, and nothing is saved while one runs.
- **Three in five minutes at most**, when nobody asked for them. If something in
  the session keeps ending it, bringing it back does not help.
- **Everything is logged** to `~/.local/state/hyprwake/hyprwake.log`, because
  a restore that runs from a boot hook has nowhere else to complain.

## Privacy

Snapshots in `~/.local/share/hyprwake/sessions/` record window titles (current
and initial), application command lines and executable paths, working
directories, workspace names, and browser profile names so they can be
restored. `history/` in the same directory holds the same kinds of data for
the last 14 days; `[history] days = 0` stops recording. The log lives in
`~/.local/state/hyprwake/`. Treat both directories as private desktop state:
do not share a snapshot or log without reviewing it, and avoid placing secrets
in command-line arguments.

An export is encrypted unless you pass `--plain`. It is not signed, so read
the commands `import` shows before you accept a file. Stored sessions and the
key in `~/.config/hyprwake/age.txt` are not encrypted; only your user can read
them.

[docs/SECURITY_MODEL.md](docs/SECURITY_MODEL.md) says what is stored, what is
run and what leaves the machine.

`hyprwake support-bundle` writes a new owner-only JSON report with platform
metadata and redacted `doctor` checks. It deliberately excludes snapshots,
logs, configuration, command arguments, working directories, and window
titles, so it is the preferred starting point for an issue report.

`hyprwake doctor --json` is intended for local scripts, not for sharing
unchanged: its checks can contain local paths. `hyprwake diff` pairs windows
the way restore does — titles included — but prints only counts by
application class and workspace: what is missing, what is unexpected, and
what is open on the wrong workspace.

## Configuration

Optional; `~/.config/hyprwake/config.toml`. `hyprwake config --init` writes one
describing what is actually installed here.

```toml
[general]
sweep_timeout_secs = 20      # how long to wait for late windows
debounce_ms = 3000           # quiet period before an event-driven save
recheck_secs = 300           # watch: re-capture when quiet, save if changed
                             # (resizing a tiled window emits no event)

[launch]
use_uwsm = true              # launch through uwsm-app (systemd scopes)
background = ["slack"]       # save and start these even without a window

[filters]
ignore_classes = ["waybar", "wofi", "mako"]

# Providers decide how each window class is captured and reopened. The
# built-ins cover foot, the Omarchy terminal, kitty, Alacritty and Ghostty;
# anything else replays its own argv. These add to the built-ins.
# `hyprwake providers` lists what is in effect; docs/PROVIDERS.md has the rest.
[providers.wezterm]
kind = "terminal"
classes = ["org.wezfurlong.wezterm"]
binary = "wezterm"
cwd_flag = "--cwd"           # a trailing "=" joins flag and value
extra_args = []              # e.g. an --app-id that pins the window class

[tui]
programs = ["nvim", "yazi", "btop"]   # relaunched inside their terminal; a
                                      # Node or Python program by its script
                                      # name ("gemini", "aider")

# Programs that can reopen a specific session. Two strategies, tried in
# order; every rule below ships by default, in a longer form that also knows
# older versions of the program.
#
# fd_glob reads the id out of a path the running program holds open — exact,
# so several sessions in one directory each come back as themselves.
[tui.resume.claude]
fd_glob = "/tmp/claude-*/*/{id}/*"    # one segment carries {id}
args = ["--resume", "{id}"]
fallback = ["--continue"]             # when no id could be recovered
strip_flags = ["--resume", "-c", "--continue"]

# id_command suits programs that keep sessions in a database and expose
# nothing per-process. It runs as you, at save time, with a 3s timeout;
# {cwd}, {cwd_sql} (quotes doubled) and {home} are substituted, and the id
# is validated before it reaches a command line. Run the helper directly
# where you can:
[tui.resume.opencode]
id_command = ["sqlite3", "file:{home}/.local/share/opencode/opencode.db?mode=ro",
              "SELECT id FROM session_v2 WHERE directory = '{cwd_sql}' AND parent_id IS NULL ..."]
args = ["--session", "{id}"]
fallback = ["--continue"]

# When a shell is unavoidable, hand values to it as positional parameters —
# never write a placeholder inside the script text. A directory can be named
# `$(...)`, and a script would run it. hyprwake refuses to splice a directory
# name containing shell-active characters into a script, and falls back.
[tui.resume.codex]
id_command = ["sh", "-c", "db=$(ls -t \"$1\"/.codex/state_*.sqlite | head -1); exec sqlite3 \"file:$db?mode=ro\" \"$2\"",
              "sh", "{home}", "SELECT id FROM threads WHERE cwd = '{cwd_sql}' ..."]
args = ["resume", "{id}"]
fallback = ["resume", "--last"]
strip_flags = ["resume", "--last"]
# id_kind = "text" allows an id that is a path or has spaces, "args" several
# arguments. program = "…" starts another program than the one that ran.

[providers.spotify]
kind = "command"             # replay the window's own argv
classes = ["Spotify"]
spawn = false                # record the window, never launch it

[providers.chrome]
kind = "chromium"            # profiles from Local State
classes = ["google-chrome"]
binary = "google-chrome-stable"
local_state = "google-chrome/Local State"
profile_workspaces = { "Default" = "2", "Work" = "6" }

[providers.zen]
kind = "firefox"             # profiles from profiles.ini, by name
classes = ["zen", "zen-alpha"]
binary = "zen-browser"
profiles_ini = ".zen/profiles.ini"
profile_workspaces = { "default" = "2", "work" = "6" }
```

Monitors are matched by connector name unless you ask for more. A snapshot
also records each display's make, model and serial, so a laptop that docks
somewhere else can be told apart from one that docked here:

```toml
[monitors]
missing = "preserve-numbers" # default: a missing monitor's workspaces land
                             # wherever Hyprland puts them, as before 0.2.0
# missing = "remap"          # onto the attached monitor most like it, with
                             # floating windows scaled into it
# missing = "collapse"       # onto the focused monitor

[monitors.remap]             # explicit, whatever `missing` says
"DP-1" = "eDP-1"
```

With `remap` or `collapse`, a display is recognised by serial, then make and
model, then connector — so the same monitor on another port keeps its
workspaces, and a different monitor on a familiar port does not inherit them.

Tiling is recorded at every save: for each workspace, how its tiled windows
shared it, read back from where they sit, and how cleanly they tiled. A
restore puts them back that way:

```toml
[restore]
layout = "best-effort"       # default: put each workspace's tiling back where
                             # it was read with enough confidence
# layout = "strict"          # every recorded one, however unsure
# layout = "reading-order"   # only launch tiled windows in their saved
                             # reading order, each after the one before maps
                             # (or [general] tiled_map_timeout_ms is over)
# layout = "off"             # record nothing, wait for nothing
layout_min_confidence = 0.7
```

A workspace's windows are launched together, in whatever order they come.
Once they are all there, they are tiled in one step, which takes a few
milliseconds and leaves the focus alone. If one never comes, the rest are
arranged without it. `restore --layout-only` does the same with windows that
are already open. The result is checked, and the report says when it is not
what was saved.

This works for Hyprland's dwindle, master and scrolling layouts, whichever
each workspace uses. A workspace is launched in reading order instead, and
`--verbose` says why, when its tiling was read below the confidence bar (a
pseudotiled window, gaps that are not the configured ones), or when other
windows are tiled on it. With `dwindle:preserve_split` off, Hyprland derives
every split's direction from its shape, so a rebuilt tree reflows when a
window is resized; `doctor` warns about it. `hyprwake diff` reports a
workspace whose windows are all open but tiled differently from the snapshot.

Window groups come back as separate windows unless you ask for them:

```toml
[restore]
groups = "regroup"           # rebuild each group, tabs in their saved order
```

This needs Hyprland 0.56. A group that spans workspaces comes back as separate
windows, and the report says why.

More that is off until you ask for it:

```toml
[monitors]
hotplug = true               # when a monitor is attached or detached, move
                             # workspaces back to where they last were with
                             # that set of monitors

[[monitors.profiles]]        # or arrange by a session of your choice when
monitors = ["eDP-1", "Dell"] # exactly these are attached
session = "docked"

[adapters]
enable = ["tmux", "nvim-session", "ssh"]
# 27 come with hyprwake, all off; `hyprwake adapters` lists them:
#   session managers  tmux, zellij, screen, shpool, abduco, dtach
#   editors           nvim (four ways), vim, kakoune, micro, emacsclient
#   file managers     yazi, lf, ranger
#   coding agents     aider, copilot, crush, gemini, goose, grok, kimi,
#                     oh-my-pi, pi, qwen
#   remote            ssh, mosh
# Your own go in ~/.config/hyprwake/adapters/ and are on by being there. One
# somebody else wrote comes in with `hyprwake adapters add FILE`, which shows
# every command it would run, and is off until it is named here.

[tui]
confirm = ["ssh"]            # ask in the terminal before running it again

[paths]                      # for sessions from another machine
"~/Work" = "/data/work"      # directories that are elsewhere on this one

[contexts]
keep = ["Spotify"]           # window classes `close` and `switch` leave open

[share]
host = "laptop"              # this machine's name in a synced folder
send = ["ssh", "{host}", "hyprwake", "import", "-", "--yes", "--force"]

[hooks]                      # shell commands, stopped after timeout_secs (10)
pre_save = "…"               # failing one of the pre_ hooks cancels the
post_save = "…"              # save or the restore
pre_restore = "…"
post_restore = "…"           # HYPRWAKE_EVENT, HYPRWAKE_SESSION and
                             # HYPRWAKE_REASON (boot, crash, manual, update)
```

After a crash of Hyprland, which then starts again without your configuration, a
notification says how to bring the session back. `[restore] after_crash = true`
does it right away.

Two more things are on, and can be turned off in `[restore]`. A restore at login
reports by desktop notification (`notify = false`). Windows of a program that
restarts itself go back to where they were (`follow_restarts = false`).

A program in a terminal can also say itself how to reopen it, with
`hyprwake resume-with -- COMMAND`. See
[docs/PROVIDERS.md](docs/PROVIDERS.md#programs-that-say-it-themselves).

For an application none of the built-in kinds fits, `kind = "external"`
hands capture and relaunch to a helper program you write, speaking JSON;
hyprwake runs it only if nobody but you can change it, and checks what it
returns. The contract is in docs/PROVIDERS.md.

The `[terminals]`, `[apps]` and `[browsers]` tables from earlier releases
still work unchanged — including `[terminals]` replacing the built-in terminal
table when you list any — and are read into the same providers.

## What it cannot do

- **Every tiling, every time.** Hyprland does not say how windows are tiled, as
  sway and niri do. So it is read from their geometry, and put back only where
  that was clear. Centred master and layouts from plugins come back in reading order.
  Floating windows are always exact.
- **In-app state.** Scrollback, unsaved edits, scroll positions — except
  where a program can reopen its own session, which is what `[tui.resume]`
  is for. Content
  restoration rides on each app's own persistence, which is better than you
  would expect: browsers restore their tabs, editors their sessions, document
  viewers their last file. True per-window state restoration needs the Wayland
  `xdg-session-management` protocol, which none of the three compositors has built
  in yet.
- **A tiled window resized seconds before you log out** may come back in its old
  size. Hyprland announces no resizes, so they are seen at the next change or
  within five minutes, and by the last save if your windows are still open then.
- **On niri, a workspace you have not opened since the restore** may be saved with
  its old column widths. A window out of sight takes its new width only when it is
  looked at, and niri tells the old one until then.
- **Programs that cannot be found again.** When `/proc` says nothing useful,
  the application's `.desktop` file is used. If there is none either, `doctor`
  names the window.
- **A different kernel.** Nothing here is a memory image; that is the point.

## Where it is going

[docs/ROADMAP.md](docs/ROADMAP.md): more real machines, so that the opt-ins can
become defaults, and the native session protocol as compositors grow it.

## Development

```sh
cargo test        # no compositor required
cargo clippy --all-targets
tests/headless/run.sh        # round trips in a real Hyprland nobody can see
tests/headless/run.sh sway   # in sway
tests/headless/run.sh niri   # in niri
```

The compositor and `/proc` both sit behind traits with test doubles, so
capture, restore, matching and the sweep are all exercised without a running
compositor. The headless suites cover what a double cannot: each case starts a
compositor of its own in a sandbox, without a window on your screen. They need
the compositor, cage, bubblewrap, foot, python and a C compiler. CI runs them
too. `tests/vm` boots a virtual machine for what a sandbox cannot do: power
cuts, reboots and monitors with a serial number.

### Keeping the installed copy current

```sh
scripts/install-dev-hooks.sh
```

After any commit touching `src/`, `scripts/` or `Cargo.*`, a post-commit hook
rebuilds, reinstalls, refreshes the desktop hooks so they point at the new
binary, restarts the watcher on it and takes a fresh snapshot — detached, so
the commit itself returns immediately. It reports through a desktop
notification and logs to `~/.local/state/hyprwake/dev-install.log`. A failed
build leaves the previously installed binary alone.

The watcher is single-instance: a second `hyprwake watch` refuses to start,
and `--replace` takes over from the running one, so "make sure it is running"
is safe to say twice. That is also what lets the systemd unit take over from
a watcher you started by hand.

## Packaging

Releases are cut by pushing a version tag. CI runs the suite, builds, publishes
a GitHub release with the binary and its checksum, and attaches a package
directory with the version and source checksum already filled in.

Arch users are served by the `PKGBUILD` here. For Omarchy there is the
**Omarchy Package Repository** — the `[omarchy]` pacman repo at
`pkgs.omarchy.org` that every Omarchy machine already has enabled, carrying
around 200 packages across three channels (`edge` → `rc` → `stable`).
Packages are defined in [omacom/omarchy-pkgs](https://github.com/omacom/omarchy-pkgs)
under `pkgbuilds/<name>/`, each with a `PKGBUILD` and an `.omarchy/package.json`;
`{"source": "local"}` means "build from this PKGBUILD" rather than mirroring
the AUR. Its metadata also declares the project's `v<version>` Git tags and
source tarballs, so OPR can detect a later release and prepare the checksum
bump automatically. Submitting is a pull request there, and acceptance is the
Omarchy team's call.

To produce the submission directory for an Omarchy release:

```sh
scripts/opr-bundle.sh v0.2.0
```

For the others, which are not published anywhere yet:

| | |
|---|---|
| Debian, Ubuntu | `cargo build --release && scripts/dist-files.sh target/release/hyprwake target/dist && cargo deb --no-build` |
| Fedora | `make -f .copr/Makefile srpm outdir=.`, which is also what COPR runs |
| Nix | `nix run github:rumen-cholakov/hyprwake` |

`scripts/dist-files.sh` writes the manual pages and shell completions, which
every package includes. CI builds and installs all three when something about
the packaging changes.

## Credits

hyprwake is a derivative work and carries the git history of the project it
started from. It is MIT-licensed, as are all three of its ancestors; see
[LICENSE](LICENSE) for the full attribution.

- [**hyprflow**](https://github.com/isorensen/hyprflow) by iSorensen — the
  crate this is forked from: its layout, the trait-based abstractions, named
  sessions, dry-run, max-age and autosave rotation.
- [**hypr-session-restore**](https://github.com/UpayanChatterjee/hypr-session-restore)
  by Upayan Chatterjee — the restore model ported here: `/proc`-derived launch
  commands, terminal and TUI detection, exec-rule spawning, the sweep pass.
- [**hypr-session-restore (Omarchy fork)**](https://github.com/SotoAugusto/hypr-session-restore)
  by SotoAugusto — uwsm launching, the empty-save guard, magic-workspace
  matching, dispatch-payload checking and the hook wiring.

Two bugs were found while porting, and are fixed here: a browser's argv
arrives from `/proc` as a single space-separated blob, which replayed as one
unusable argument; and a window that has to be floated before being positioned
is re-centred by the resize, so the position has to be applied last and
absolutely.

## License

MIT
