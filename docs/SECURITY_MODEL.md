# Security model

What hyprwake stores, what it runs, and what leaves the machine. To report a
vulnerability, open a private
[security advisory](https://github.com/rumen-cholakov/hyprwake/security/advisories/new)
rather than an issue.

## Who is trusted

- **You**, and every program that runs as you. Such a program can read your
  sessions and change your shell's startup files, so hyprwake does not try to
  defend against it.
- **Your compositor**, whose socket is only open to you.

Not trusted: other users of the machine, the names of files and directories,
window titles, what programs write into their own files, and sessions or
adapters that somebody else made.

## What is stored

| Where | What | Who can read it |
|---|---|---|
| `~/.local/share/hyprwake/sessions/` | Sessions: titles, command lines, directories, profile names | Only you (`0600` in a `0700` directory) |
| `…/sessions/history/` | The same, for 14 days | Only you |
| `~/.local/state/hyprwake/` | The log, and small state files | Only you |
| `~/.config/hyprwake/age.txt` | The key exports to you are opened with | Only you |
| `$XDG_RUNTIME_DIR/hyprwake/resume/` | What programs said with `resume-with`. Gone after a reboot | Only you |

None of it is encrypted on the machine; an encrypted disk does that. A secret
on a command line ends up in a session, so do not put any there.

## What is run

| What | When | Checked how |
|---|---|---|
| The commands of a session | At a restore | They are what was running. Each argument is quoted, so a file called `$(…)` stays a name. `restore --dry-run` shows them |
| Your `id_command`s, and those of adapters you turned on | At a save | Three seconds. A placeholder is not put into the text of a script if it has characters a shell acts on |
| External helpers | At a save and a restore | The file has to be yours and writable by nobody else. [Details](PROVIDERS.md#what-a-helper-is-trusted-with) |
| Hooks | Around saves and restores | They are your config |
| `sqlite3`, `git`, `ss`, `ssh`, `notify-send`, a menu, your `$EDITOR` | When a feature needs them | Found on your `PATH` |

Programs with side effects can be asked about first (`[tui] confirm`). A
restore that nobody asked for is refused when many windows are open already,
or for the fourth time within five minutes.

## What comes from other people

- **A session** is a list of commands. `import` shows every one of them and
  asks before it stores anything. An export is encrypted, not signed: that it
  opens with your key does not say who wrote it. `--yes`, and so `send`,
  skips the question.
- **An adapter** can name commands. `adapters add` shows them and asks, refuses
  one that puts a placeholder into a script, and keeps it off until you turn
  it on. A file that changes later is not used until you look at it again.
- **Text from outside** is shown with its control characters escaped, so that
  a command cannot hide on your screen.

## What leaves the machine

Nothing by itself. hyprwake opens no network connection. `send` runs the
command in `[share] send` (ssh), and an export is a file that goes where you
put it.

`support-bundle` contains versions and redacted checks. It leaves out
sessions, logs, the config, command lines, directories and titles.

## Known limits

- Programs that run as you can change what a restore starts, by writing a
  session file or with `resume-with`. They can do the same in `~/.bashrc`.
- A window title or a session name can be shown in a notification on a locked
  screen, if your notification daemon does that.
- No one but its author has reviewed this.
