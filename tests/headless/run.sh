#!/bin/bash
# run.sh [case...]: hyprwake against a real Hyprland that nobody can see.
#
# Each case gets a compositor of its own, a few at a time. Needs Hyprland,
# cage, bubblewrap, foot, python and a C compiler. HEADLESS_EXTRA may name an
# unpacked tree that has cage; HEADLESS_BIN a directory with the hyprwake to
# test, by default the debug build.
cd "$(dirname "$0")/../.." || exit 1
: "${HEADLESS_BIN:=$PWD/target/debug}"
export HEADLESS_BIN HEADLESS_EXTRA
out=$(mktemp -d "${TMPDIR:-/tmp}/hyprwake-headless.XXXXXX")
[ $# -gt 0 ] || mapfile -t cases < <(python3 -I tests/headless/suite.py --list)
[ $# -gt 0 ] && cases=("$@")
one() {
  timeout -k 2 "${HEADLESS_TIMEOUT:-60}" tests/headless/box.sh "$out/$1" \
    /run/hl/up.sh python3 -I /run/hl/suite.py "$1" >"$out/$1.txt" 2>&1
  code=$?
  if [ $code = 0 ]; then echo "ok    $1"; else echo "FAIL  $1 ($code)"; tail -${HEADLESS_TAIL:-40} "$out/$1.txt" | sed 's/^/      /'; fi
  return $code
}
export -f one; export out HEADLESS_TIMEOUT
printf '%s\n' "${cases[@]}" | xargs -P "${HEADLESS_JOBS:-4}" -I{} bash -c 'one {}'
code=$?
echo "logs: $out"
exit $code
