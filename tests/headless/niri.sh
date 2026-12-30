#!/bin/bash
# Inside the box: niri inside a headless cage, then "$@" against it. niri has
# no headless mode of its own, and nested it has one monitor.
[ -f "$XDG_CONFIG_HOME/niri/config.kdl" ] || install -D /run/hl/niri.kdl "$XDG_CONFIG_HOME/niri/config.kdl"
LD_LIBRARY_PATH=/run/x/usr/lib \
  WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 \
  WLR_RENDERER=${HL_RENDER:+gles2} WLR_RENDER_DRM_DEVICE=$HL_RENDER \
  cage -- env -u LD_LIBRARY_PATH niri >/run/w/niri.log 2>&1 &
for _ in $(seq 100); do
  NIRI_SOCKET=$(ls /run/n/niri.*.sock 2>/dev/null | head -1)
  [ -n "$NIRI_SOCKET" ] && NIRI_SOCKET=$NIRI_SOCKET niri msg version >/dev/null 2>&1 && break
  NIRI_SOCKET=
  sleep 0.05
done
[ -n "$NIRI_SOCKET" ] || { echo "niri did not start:"; tail -20 /run/w/niri.log; exit 1; }
WAYLAND_DISPLAY=$(cd /run/n && ls -t wayland-? | head -1)
export NIRI_SOCKET WAYLAND_DISPLAY
"$@"
