#!/bin/bash
# build.sh: make the image the VM cases run on, once, in target/scratch/vm.
#
# Arch's own cloud image, checked against its signature, with current packages
# and a session user added. Nothing is installed here and nothing needs root:
# a missing QEMU is unpacked from signed packages beside the image.
# VM_DATE=2026/10/20 makes a second image, of Arch as it was that day.
set -euo pipefail
. "$(dirname "$0")/qemu.sh"
mirror=${VM_MIRROR:-https://fastly.mirror.pkgbuild.com}
mkdir -p "$vm/pkgs" "$img"
cd "$vm"
[ -s "$img/base.qcow2" ] && [ "$(cat "$img/recipe" 2>/dev/null)" = "$(recipe)" ] && { echo "up to date: $img"; exit; }

# ── QEMU, 11.0 or newer: the first that can light a second output at boot ──

fetch() {
  file=$1 url=$2 name=${1%-*-*-*}
  # A mirror may have dropped a version; the archive keeps them all.
  for part in "" .sig; do
    [ -s "$file$part" ] && continue
    curl -fsSL -o "$file$part.new" "$url$part" 2>/dev/null ||
      curl -fsSL -o "$file$part.new" "https://archive.archlinux.org/packages/${name::1}/$name/$file$part"
    mv "$file$part.new" "$file$part"
  done
  gpgv --quiet --keyring /etc/pacman.d/gnupg/pubring.gpg "$file.sig" "$file" 2>/dev/null || { echo "bad signature: $file"; exit 1; }
}
export -f fetch
if ! "${qemu[@]}" -display help 2>/dev/null | grep -qx dbus; then
  echo "unpacking QEMU"
  mapfile -t want < <(pacman -Sp --print-format '%f %l' qemu-system-x86 qemu-img \
    qemu-hw-display-virtio-gpu-pci qemu-ui-dbus qemu-ui-opengl | grep ://)
  (cd pkgs && printf '%s\n' "${want[@]}" | xargs -P 6 -d '\n' -I{} bash -ec 'fetch $1' _ {})
  mkdir -p qemu
  for w in "${want[@]}"; do tar -C qemu --zstd -xf "pkgs/${w%% *}" --exclude='.*'; done
  find_qemu
fi

# ── the image ──

if [ ! -s cloudimg.qcow2 ]; then
  echo "downloading the Arch cloud image"
  image=$mirror/images/latest/Arch-Linux-x86_64-cloudimg.qcow2
  curl -fsSL -o cloudimg.sig "$image.sig"
  curl -fsSL -o cloudimg.new "$image"
  gpg --dearmor <"$here/arch-boxes.asc" >boxes.gpg
  gpgv --quiet --keyring ./boxes.gpg cloudimg.sig cloudimg.new
  mv cloudimg.new cloudimg.qcow2
fi
[ -s key ] || ssh-keygen -q -t ed25519 -N '' -C hyprwake-vm -f key </dev/null
"${qemu_img[@]}" create -q -f qcow2 -F qcow2 -b "$vm/cloudimg.qcow2" "$img/new.qcow2" 12G

port=$(free_port)
guest() { "${ssh[@]}" -p "$port" 127.0.0.1 "$@"; }
"${qemu[@]}" -name hyprwake-build -nodefaults -enable-kvm -cpu host -smp 4 -m 3072 \
  -drive "file=$img/new.qcow2,if=virtio,discard=unmap" \
  -netdev user,id=n0,hostfwd=tcp:127.0.0.1:"$port"-:22 -device virtio-net-pci,netdev=n0,romfile= \
  -device virtio-rng-pci -vga none -display none -serial "file:$img/build-serial.log" \
  -smbios "type=11,value=io.systemd.credential.binary:ssh.authorized_keys.root=$(base64 -w0 key.pub)" \
  -smbios "type=11,value=io.systemd.credential:network.network.50-any=$(printf '[Match]\nType=ether\n[Network]\nDHCP=yes\n')" \
  </dev/null &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
echo "waiting for the guest"
for _ in $(seq 90); do
  kill -0 $pid || exit 1
  guest true 2>/dev/null && up=1 && break
  sleep 1
done
[ -n "${up:-}" ] || { echo "no ssh; see $img/build-serial.log"; exit 1; }

cd "$img"
mkdir -p edid && python3 -I "$here/edid.py" edid
tar -C edid -c . | guest 'mkdir -p /usr/lib/firmware/edid && tar --no-same-owner -C /usr/lib/firmware/edid -x'
[ -z "${VM_DATE:-}" ] || mirror=https://archive.archlinux.org/repos/$VM_DATE
guest "MIRROR=$mirror bash -s" <"$here/provision.sh"
# Started from outside the disk, so that a run can choose the command line.
guest cat /boot/vmlinuz-linux >vmlinuz
guest cat /boot/initramfs-linux.img >initrd
guest cat /etc/hyprwake-vm >versions
guest cat /etc/kernel-args >cmdline
guest poweroff || true
wait $pid
trap - EXIT
mv new.qcow2 base.qcow2
recipe >recipe
cat versions
