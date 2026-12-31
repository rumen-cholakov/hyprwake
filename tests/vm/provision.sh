# Run once in the guest, as root, by build.sh.
set -euo pipefail
trap 'echo "provision.sh: line $LINENO failed"; tail -5 /var/log/provision.log' ERR
systemctl is-system-running --wait >/dev/null || true  # pacman-init makes the keyring

growpart /dev/vda "$(cat /sys/class/block/vda?/partition | sort -n | tail -1)" >/dev/null || true
btrfs filesystem resize max / >/dev/null 2>&1 || resize2fs "$(findmnt -no SOURCE /)" >/dev/null 2>&1 || true

echo "Server = $MIRROR/\$repo/os/\$arch" >/etc/pacman.d/mirrorlist
# Down as well as up, for a VM_DATE before the image's own; a package that has
# been split since then leaves files in the way.
pacman -Syyuu --noconfirm --noprogressbar --needed --overwrite '/usr/lib/*' \
  hyprland foot uwsm greetd ttf-dejavu python btrfs-progs \
  cage bubblewrap gcc sway niri git which >/var/log/provision.log 2>&1

# The session user is not the one ssh logs in as: that login would keep its
# user manager alive, and a logout would not be a real one.
useradd -m -s /bin/bash tester
mkdir -p /run/greetd /home/tester/{.config/hypr,work}
cat >/etc/greetd/config.toml <<'E'
[terminal]
vt = 1
# Once per boot, as a display manager's autologin. After a logout, a greeter.
[initial_session]
user = "tester"
command = "uwsm start -e -D Hyprland hyprland.desktop"
[default_session]
user = "greeter"
command = "agreety --cmd /bin/false"
E
systemctl -q enable greetd sshd
systemctl -q set-default graphical.target

# as-user cmd...: what a terminal in the session would run, without a login.
cat >/usr/local/bin/as-user <<'E'
#!/bin/bash
id=$(id -u tester); run=/run/user/$id
env=(HOME=/home/tester USER=tester SHELL=/bin/bash LANG=C.UTF-8 PATH=/usr/local/bin:/usr/bin
  XDG_RUNTIME_DIR="$run" DBUS_SESSION_BUS_ADDRESS="unix:path=$run/bus" XDG_CURRENT_DESKTOP=Hyprland)
sig=$(ls -t "$run/hypr" 2>/dev/null | head -1)
display=$(cd "$run" 2>/dev/null && ls -t wayland-? 2>/dev/null | head -1)
cd /home/tester
exec setpriv --reuid tester --regid tester --init-groups \
  env -i "${env[@]}" HYPRLAND_INSTANCE_SIGNATURE="$sig" WAYLAND_DISPLAY="$display" "$@"
E
chmod +x /usr/local/bin/as-user
touch /home/tester/.config/hypr/hyprland.lua  # each case writes its own
chown -R tester: /home/tester

# Only what mounts the disk. virtio-gpu waits for the real root: the EDIDs
# that stand in for its own are there.
sed -i 's/^HOOKS=.*/HOOKS=(base systemd)/; s/^MODULES=.*/MODULES=(virtio_pci? virtio_blk? btrfs? ext4?)/' /etc/mkinitcpio.conf
mkinitcpio -P >/dev/null 2>&1
printf '[Match]\nType=ether\n[Network]\nDHCP=yes\n' >/etc/systemd/network/50-any.network

systemctl disable cloud-init.target cloud-init-local cloud-init-network cloud-init-main cloud-config cloud-final 2>/dev/null || true
touch /etc/cloud/cloud-init.disabled
# A run has no network, so nothing may wait for one.
systemctl disable systemd-networkd-wait-online systemd-time-wait-sync systemd-timesyncd pacman-init \
  archlinux-keyring-wkd-sync.timer 2>/dev/null
# A dump of Hyprland takes a minute here, and it stays half alive meanwhile.
systemctl mask systemd-coredump.socket systemd-coredumpd.service systemd-coredump-register.service >/dev/null 2>&1
echo 'kernel.core_pattern=|/usr/bin/false' >/etc/sysctl.d/50-coredump.conf
pacman -Scc --noconfirm >/dev/null

echo "root=UUID=$(findmnt -no UUID /) rw rootflags=$(findmnt -no FSROOT / | sed 's|^/$||; s|^/|subvol=|') console=ttyS0" |
  sed 's/rootflags= //' >/etc/kernel-args
{
  pacman -Q hyprland aquamarine linux mesa uwsm glibc cage sway niri | sed 's/ /=/'
} >/etc/hyprwake-vm
ldconfig
touch /etc/.updated /var/.updated # or the first boot of every case catches up
sync
