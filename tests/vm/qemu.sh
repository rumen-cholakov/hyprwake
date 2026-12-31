# Sourced by build.sh and run.sh: where things are, QEMU, and ssh.
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
vm=${VM_DIR:-$(realpath -m "$here/../../target/scratch/vm")}
# One image per VM_DATE, a day in Arch's archive; without it, today's packages.
img=${VM_DATE:-latest}
img=$vm/image-${img//\//-}

# What the image is made from; a change here asks for a new one.
recipe() { cat "$here"/{build.sh,provision.sh,edid.py} | sha256sum | cut -d' ' -f1; }

# The QEMU build.sh unpacked, or an installed one.
find_qemu() {
  qemu=(qemu-system-x86_64) qemu_img=(qemu-img)
  if [ -x "$vm/qemu/usr/bin/qemu-system-x86_64" ]; then
    qemu=(env "LD_LIBRARY_PATH=$vm/qemu/usr/lib" "$vm/qemu/usr/bin/qemu-system-x86_64")
    qemu_img=(env "LD_LIBRARY_PATH=$vm/qemu/usr/lib" "$vm/qemu/usr/bin/qemu-img")
  fi
}
find_qemu

ssh=(ssh -F none -i "$vm/key" -o IdentitiesOnly=yes -o IdentityAgent=none -o BatchMode=yes
  -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR
  -o ConnectTimeout=5 -l root)

free_port() { python3 -I -c 'import socket; s = socket.create_server(("127.0.0.1", 0)); print(s.getsockname()[1])'; }
