#!/bin/bash
# run.sh [case...]: hyprwake across real reboots, logouts and power cuts, in a
# virtual machine that nobody can see.
#
# One machine at a time, each case with a disk of its own on top of the image
# from build.sh. VM_BIN names the hyprwake to test, by default the debug build;
# VM_DATE=2026/10/20 tests on Arch, and so Hyprland, as of that day.
. "$(dirname "$0")/qemu.sh"
bin=$(realpath "${VM_BIN:-$here/../../target/debug/hyprwake}")
[ -x "$bin" ] || { echo "no hyprwake at $bin: cargo build, or set VM_BIN"; exit 1; }
[ "$(cat "$img/recipe" 2>/dev/null)" = "$(recipe)" ] || "$here/build.sh" || exit 1

need=$(grep -ao 'GLIBC_2\.[0-9]*' "$bin" | sort -uV | tail -1)
have=GLIBC_$(sed -n 's/^glibc=\([0-9.]*\).*/\1/p' "$img/versions")
[ "$(printf '%s\n' "$need" "$have" | sort -V | tail -1)" = "$have" ] ||
  { echo "$bin wants $need, the image has $have: remove $img/recipe and run build.sh"; exit 1; }

mkdir -p "$vm/run"
out=$(mktemp -d "$vm/run/XXXXXX")
cp "$bin" "$out/hyprwake" # a rebuild during the run changes nothing
export VM_IMAGE=$img VM_BIN=$out/hyprwake VM_QEMU="${qemu[*]}" VM_SSH="${ssh[*]}"
grep -E '^(hyprland|linux)=' "$img/versions" | xargs echo "guest:"
[ $# -gt 0 ] || mapfile -t cases < <(python3 -I "$here/cases.py" --list)
[ $# -gt 0 ] && cases=("$@")
code=0
for c in "${cases[@]}"; do
  export VM_WORK=$out/$c
  mkdir "$VM_WORK"
  "${qemu_img[@]}" create -q -f qcow2 -F qcow2 -b "$img/base.qcow2" "$VM_WORK/disk.qcow2"
  start=$SECONDS
  if timeout -k 5 "${VM_TIMEOUT:-300}" python3 -I "$here/cases.py" "$c" >"$VM_WORK/out.txt" 2>&1; then
    echo "ok    $c ($((SECONDS - start)) s)"
  else
    code=1
    echo "FAIL  $c ($((SECONDS - start)) s)"
    tail "-${VM_TAIL:-40}" "$VM_WORK/out.txt" | sed 's/^/      /'
  fi
  [ -n "${VM_KEEP:-}" ] || rm -f "$VM_WORK/disk.qcow2"
done
echo "logs: $out"
exit $code
