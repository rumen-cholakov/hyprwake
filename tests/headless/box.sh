#!/bin/bash
# box.sh <work-dir> <cmd...>
#
# Run a command where it cannot reach the session it was started from: no
# Wayland socket, seat, input device, D-Bus, systemd, network or home. It sees
# a read-only /usr and /etc, one GPU render node if there is one, and the work
# directory. Nothing in here can put a window on anybody's screen.
set -e
work=$(realpath -m "$1"); shift
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$work"/{home,config/hypr,state,data,cache}
gpu=()
render=${HEADLESS_RENDER:-$(ls /dev/dri/renderD* 2>/dev/null | tail -1)}
# No GPU but vgem: Mesa in software allocates on its card node only, see shim.c.
case $(readlink -f "/sys/class/drm/${render##*/}") in
  */vgem/drm/render*) render=/dev/dri/$(cd "/sys/class/drm/${render##*/}/device/drm" && echo card*) ;;
esac
[ -n "$render" ] && gpu=(--dev-bind "$render" "$render")
# A tree with cage and its libraries, for a machine that has none installed.
extra=()
[ -n "$HEADLESS_EXTRA" ] && extra=(--ro-bind "$HEADLESS_EXTRA" /run/x)
exec prlimit --core=1:1 bwrap --die-with-parent --unshare-all \
  --ro-bind /usr /usr --ro-bind /etc /etc \
  --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 --symlink usr/bin /sbin \
  --ro-bind /sys /sys --dev /dev "${gpu[@]}" --proc /proc --tmpfs /tmp \
  --tmpfs /run --dir /run/n --chmod 0700 /run/n "${extra[@]}" \
  --ro-bind "$here" /run/hl --ro-bind "$HEADLESS_BIN" /run/bin --bind "$work" /run/w \
  --clearenv --setenv PATH /run/bin:/run/x/usr/bin:/usr/bin \
  --setenv HOME /run/w/home --setenv XDG_RUNTIME_DIR /run/n \
  --setenv XDG_CONFIG_HOME /run/w/config --setenv XDG_STATE_HOME /run/w/state \
  --setenv XDG_DATA_HOME /run/w/data --setenv XDG_CACHE_HOME /run/w/cache \
  --setenv HL_RENDER "$render" --setenv SHELL /bin/bash --setenv LANG C.UTF-8 \
  --setenv HYPRLAND_NO_SD_NOTIFY 1 --setenv HYPRLAND_NO_RT 1 --setenv HYPRLAND_NO_CRASHREPORTER 1 \
  --chdir /run/w "$@"
