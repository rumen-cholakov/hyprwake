#!/bin/bash
# run.sh [case...]: hyprwake against a real compositor that nobody can see.
# Hyprland by default; the cases called sway_… and niri_… run against those.
# Without arguments, every case for Hyprland; `run.sh sway` and `run.sh niri`
# are every one for sway and for niri.
#
# Each case gets a compositor of its own, a few at a time. Needs Hyprland,
# cage, bubblewrap, foot, python and a C compiler. HEADLESS_EXTRA may name an
# unpacked tree that has cage, HEADLESS_SWAY and HEADLESS_NIRI ones that have
# sway, and niri and cage; HEADLESS_BIN a directory with the hyprwake to test,
# by default the debug build.
cd "$(dirname "$0")/../.." || exit 1
: "${HEADLESS_BIN:=$PWD/target/debug}"
export HEADLESS_BIN HEADLESS_EXTRA
out=$(mktemp -d "${TMPDIR:-/tmp}/hyprwake-headless.XXXXXX")
cases=("$@")
[ $# -gt 0 ] || mapfile -t cases < <(python3 -I tests/headless/suite.py --list)
case "$*" in sway | niri) mapfile -t cases < <(python3 -I "tests/headless/$1.py" --list) ;; esac
one() {
  up=up.sh suite=suite.py extra=$HEADLESS_EXTRA
  case $1 in
    sway_*) up=sway.sh suite=sway.py extra=${HEADLESS_SWAY:-$extra} ;;
    niri_*) up=niri.sh suite=niri.py extra=${HEADLESS_NIRI:-$extra} ;;
  esac
  timeout -k 2 "${HEADLESS_TIMEOUT:-60}" env HEADLESS_EXTRA="$extra" tests/headless/box.sh "$out/$1" \
    /run/hl/$up python3 -I /run/hl/$suite "$1" >"$out/$1.txt" 2>&1
  code=$?
  if [ $code = 0 ]; then echo "ok    $1"; else echo "FAIL  $1 ($code)"; tail -${HEADLESS_TAIL:-40} "$out/$1.txt" | sed 's/^/      /'; fi
  return $code
}
export -f one; export out HEADLESS_TIMEOUT
printf '%s\n' "${cases[@]}" | xargs -P "${HEADLESS_JOBS:-4}" -I{} bash -c 'one {}'
code=$?
echo "logs: $out"
exit $code
