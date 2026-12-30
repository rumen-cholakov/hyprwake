#!/bin/bash
# Inside the box: a headless sway with two monitors, then "$@" against it.
[ -f "$XDG_CONFIG_HOME/sway/config" ] || install -D /run/hl/sway.conf "$XDG_CONFIG_HOME/sway/config"
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=2
LD_LIBRARY_PATH=/run/x/usr/lib sway -c "$XDG_CONFIG_HOME/sway/config" >/run/w/sway.log 2>&1 &
sway=$!
for _ in $(seq 100); do
  SWAYSOCK=$(ls /run/n/sway-ipc.*.sock 2>/dev/null | head -1)
  [ -n "$SWAYSOCK" ] && SWAYSOCK=$SWAYSOCK swaymsg -t get_version >/dev/null 2>&1 && break
  SWAYSOCK=
  sleep 0.05
done
[ -n "$SWAYSOCK" ] || { echo "sway did not start:"; tail -20 /run/w/sway.log; exit 1; }
WAYLAND_DISPLAY=$(cd /run/n && ls -t wayland-? | head -1)
export SWAYSOCK WAYLAND_DISPLAY
"$@"
code=$?
kill $sway 2>/dev/null
exit $code
