# Roadmap

Where hyprwake goes next, and why. Reliability is the product: every item has
to make a reboot come back more exactly, more often, or say more precisely why
it did not.

This was rewritten on 30 December 2026. Most of the old phases 1 to 4 is
built, some of the rest turned out to be impossible or already there, and a
second survey of related projects brought new ideas
([FEATURE_SUGGESTIONS.md](FEATURE_SUGGESTIONS.md)).

## End goal: the desktop never loses your place

A person's working desktop becomes **durable, editable and portable**, like a
document. It survives a reboot, a crash or a kernel update. It can be read and
changed, and it moves between machines.

By 1.0, hyprwake should be:

1. **The session layer for tiling Wayland compositors.** One core, a backend
   for each of Hyprland, sway and niri.
2. **A home for contexts**: named sets of windows, terminals, sessions and
   browser profiles that open, close, switch and travel as one thing.
3. **A good neighbour of `xdg-session-management`.** Programs that speak the
   protocol restore their own windows, and hyprwake does the rest.

These do not change:

- never steal focus;
- never destroy a good snapshot;
- private by default;
- every automatic action can be dry-run, explained and undone;
- Hyprland first. A feature lands there and is ported. Nothing is designed
  for what all compositors have in common.

## Where it stands

Everything here is on the development branch and not in a release yet.
"Headless" means against the real compositor, in a sandbox nobody sees
(`tests/headless`): 37 cases for Hyprland, 7 for sway and 7 for niri.

| Area | What works | How it is known |
|---|---|---|
| Placement on Hyprland | Workspaces, floating windows, dwindle, master and scrolling layouts, groups, scratchpads, fullscreen, two monitors, hotplug | Headless on 0.56.2, in the virtual machine of the next row, and seven real reboots on one laptop |
| Hyprland 0.57 | The same | Headless on 0.57.2, and in a virtual machine (`tests/vm`): reboots, four ways to log out, a crash of Hyprland, monitors that are exchanged, unplugged, rotated, scaled or alike |
| sway and niri | Everything each of them can do | Headless on sway 1.12, and on niri 26.04 and 26.12. No real reboot |
| Late and restarting windows | Placed when they come, also after the restore gave up on them | Headless |
| Browsers | Profiles, web apps, several windows of one process, a clean end with `close --all` | Headless with Chromium 157 and Firefox 158, without a network |
| Programs in terminals | claude, codex, opencode and herdr built in, 27 adapters, `resume-with` for programs that say it themselves | Each adapter against the real program in a sandbox, `ssh` with a real server |
| Contexts | Open, close, switch, templates, git branches | Headless |
| History | `--at`, `undo`, `diff`, a menu. A test holds a busy day under 1 MB | Headless |
| Other machines | Encrypted export and import, `send` over ssh, a synced folder | Through a real ssh server, between two home directories on one machine |
| Power cuts | What `save` said is saved is there | A virtual machine switched off right after it |
| Packages | Arch, Debian, Fedora, Nix, manual pages, completions | Each was built with its tests and installed in a container of its distribution: Arch, Ubuntu 24.04, Fedora 45 and Nix. The scripts of the release, package and compositor workflows were run the same way. The workflows themselves have not run on GitHub, nor anything on ARM |

## What is next

Nothing large is left that can be built and tested on one computer. Two small
things are:

- **A history browser** with a preview, if the menu (`pick --history`) proves
  too little.
- **niri's tabs**, once niri says which columns show them.

One known gap has no good answer yet: Hyprland announces no resizes, so a tiled
window resized seconds before a logout can come back in its old size. The case
`last_change_before_a_logout` in `tests/vm` shows it, and is not in the default
list because it fails.

### Needs real machines

None of this can be settled by a test on one computer:

- **Rows for [COMPATIBILITY.md](COMPATIBILITY.md).** It has one. The aim is
  ten, with three terminals, two browsers and several monitors.
- **Monitors as they are sold**: displays with wrong or missing serials,
  docks, a rotated or scaled panel. The virtual machine imitates the
  first.
- **Two machines** for `send` and a synced folder, and `mosh` over a network that
  comes and goes.

### Needs a decision

| Decision | What speaks for it | What is missing |
|---|---|---|
| `missing = "remap"` by default | Without it, a missing monitor's workspaces land where the compositor puts them | Reports from docked laptops |
| `groups = "regroup"` by default | Needs no focus changes any more, and groups are part of the layout | Only headless tests so far |
| The name | It works on three compositors, and "hypr" names one | A maintainer's taste |
| A release | There has been none since 0.2.0 | Rows in the matrix would help |
| Where to publish | The packaging is there for COPR, a Debian archive and nixpkgs | Accounts. The AUR takes no new users at the moment |

### Needs other projects

- **The split tree from Hyprland itself.** hyprwake reads it back from where
  the windows are. A read-only tree has been asked for
  ([#13035](https://github.com/hyprwm/Hyprland/discussions/13035)) without an
  answer from a maintainer. Hyprland does not accept issues, comments or pull
  requests written by an AI, so asking is up to a person.
- **`xdg-session-management` in Hyprland, sway and niri.** A third-party plugin
  has it for Hyprland 0.57
  ([hypr-xdg-session](https://github.com/bvobart/hypr-xdg-session), since
  28 December 2026). A window the compositor has already put on its workspace is
  recognised there and left alone, so the two should get along. Nobody has
  tried it yet.

## 1.0 means

- The session schema and the adapter format are stable.
- The [security model](SECURITY_MODEL.md) is reviewed by somebody else.
- `remap` and `regroup` are decided.
- Packages for Arch, Fedora, Nix and Debian are published.
- The compatibility matrix has its ten rows.

## After that

- **A direct link between machines** with
  [tailcat](https://github.com/tailscale/tailcat), for those without ssh
  between them. It was looked at and left out for now: `send` and a synced
  folder cover the need, and some networks block it.
- **A place to find adapters.** `hyprwake adapters add` takes them in safely.
  An index is worth having once people write some.

## Corrections to the old roadmap

Things it said that were wrong or are no longer true:

- *"Hyprland cannot add a window to a group by address."* The dispatcher
  cannot. Hyprland's Lua can since 0.56.0 (`group:add`), and that is what
  rebuilds groups now.
- *"The headless suite cannot run in CI without a GPU."* It can: the kernel's
  `vgem` device is enough for Mesa to draw in software.
- *"Become the session store behind the protocol."* The compositor is the
  store. Nothing in the protocol lets another program be it.
- *"Restore every browser profile with one launch."* The browser follows
  `--restore-last-session` for one profile only, so each is started for
  itself.
- *"Compositor-specific placement moves into its own section of the schema."*
  It was not needed. Sessions carry over between the three as they are, and
  what one of them cannot do is left out. The session names its compositor.
- *"Split the crate."* Not needed either: the seam is a trait
  (`src/compositor`), and nobody has asked for the core as a library.

## Not planned

- **Memory images** (CRIU and the like). Programs restore their own state
  better than a process image can, and survive upgrades an image does not.
- **Scrollback.** hyprwake does not own the terminal. tmux and zellij users
  get it from their session manager.
- **Restoring every process.** Even tmux documents that mode as dangerous.
  What to run again is a list, and it stays one.
- **Launch rewrite rules** (`~match->replacement`). `[apps]`, `[providers]` and
  `[paths]` cover the cases that came up.
- **Reports that send themselves.** `verify` scores a restore and
  `support-bundle` writes a file. Sending either is up to you.
- **A compositor plugin** for what IPC cannot do. It breaks with every
  release, and reading the layout from geometry works.

## Work that never ends

- **Keep up with the compositors.** 0.57 changed enough to break saving. The
  headless suites run against whatever version they are given, so a new one
  is tested by naming it (`tests/headless/run.sh`).
- **Say what new state is stored, whether it can be executed, and whether it
  can leave the machine**, in the [security model](SECURITY_MODEL.md), before
  it is added.
- **Spread the knowledge.** One maintainer is the biggest risk here. Adapters
  are data so that others can write them.
