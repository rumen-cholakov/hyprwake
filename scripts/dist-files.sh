#!/bin/sh
# dist-files.sh <hyprwake> <dir>: what a package ships beside the program,
# written by the program itself: manual pages and shell completions.
set -e
bin=$(realpath "$1")
mkdir -p "$2/man"
"$bin" man "$2/man"
"$bin" completions bash >"$2/hyprwake.bash"
"$bin" completions zsh >"$2/_hyprwake"
"$bin" completions fish >"$2/hyprwake.fish"
