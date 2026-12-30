# Sessions on more than one machine

A session is a file. You can take it to another machine through a folder you
already sync, over ssh, or on a USB stick.

```sh
hyprwake key                                    # on the desktop: its public key
hyprwake export work --to "$(cat desktop.key)" -o work.hyprwake   # on the laptop
hyprwake import work.hyprwake                   # on the desktop
```

| Command | What it does |
|---|---|
| `key` | Prints your public key. The first time, it makes the key: `~/.config/hyprwake/age.txt` |
| `export NAME` | Writes the session, encrypted. `-o` names a file, a folder or `-`. `--to KEY` says who can open it, and can be repeated; without it, only your own key can. `--plain` writes readable JSON |
| `import FILE` | Reads what `export` wrote, or a session file. Shows the commands it would run and asks before storing it. `--as NAME` renames it, `--force` replaces a session, `--yes` does not ask |
| `send HOST [NAME]` | Exports, and imports on `HOST`, over ssh |

With `--to`, only the keys you name can open the file. Add your own to be able
to read it back.

A session that a machine saves by itself, such as `latest`, is stored as
`laptop-latest`. The watcher would otherwise save over it. `--as latest` keeps
the name.

## What is protected

- **The file is encrypted** with [age](https://age-encryption.org), to
  post-quantum keys. Window titles, directories and commands cannot be read
  without the key. The name and the size of the file can. `age -d -i
  ~/.config/hyprwake/age.txt FILE` opens it without hyprwake.
- **It is not signed.** Whoever has your public key can make a file that opens
  with your key. A session is a list of commands, so read the ones `import`
  shows. `--yes` skips that; use it only where you know who wrote the file.
- **What is on the machine is not encrypted**: neither the stored sessions, nor
  the key. Other users cannot read them, but your own programs and an
  unencrypted disk can. If the key is lost, so is what was encrypted to it.
- **`send` does not encrypt the session itself.** ssh does.

## Directories

Paths under your home directory follow it to the other machine:
`/home/ann/app` becomes `/home/bob/app`. For anything else that is in another
place, say where, in the config of the machine you import on:

```toml
[paths]
"~/Work" = "/data/work"         # from = to, on this machine
"/mnt/usb" = "~/usb"
```

This applies after the home directory was replaced, and the longest match
counts. Only an argument that is a path, or a flag with one
(`--directory=/path`), is changed. The script in `sh -c '…'` is not, nor is a
path inside other text, nor what an external provider stored for itself.

## A synced folder

```sh
hyprwake export work --to "$(cat laptop.key)" --to "$(cat desktop.key)" -o ~/Sync/hyprwake
hyprwake import ~/Sync/hyprwake
```

Each machine writes `<hostname>-<name>.hyprwake`, so two never write the same
file. `import` lists what is there and takes the newest from another machine;
name a file to take that one. Syncthing's conflict copies and temporary files
are left out. If two machines have the same hostname, set `host` in `[share]`
on one of them.

## Sending

`hyprwake send desktop` runs `ssh desktop hyprwake import - --yes --force`. A
session it replaces there stays in its history. If ssh does not find hyprwake,
write its whole path:

```toml
[share]
send = ["ssh", "{host}", "/home/ann/.cargo/bin/hyprwake", "import", "-", "--yes", "--force"]
```

The command gets the session on standard input, unencrypted, and `{host}` is
what you typed. For something you would not trust with that, encrypt first:
`hyprwake export work --to KEY | …`.
