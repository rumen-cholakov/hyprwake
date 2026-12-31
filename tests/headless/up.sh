#!/bin/bash
# Inside the box: Hyprland inside a headless cage, then "$@" against it.
#
# Hyprland's own headless backend has no allocator without a real or a nested
# output, so it is nested in cage, which wlroots can run with no output at
# all. The shim is for cage offering an older xdg_wm_base than Hyprland asks.
[ -f "$XDG_CONFIG_HOME/hypr/hyprland.lua" ] || cp /run/hl/hyprland.lua "$XDG_CONFIG_HOME/hypr/"
# Hyprland needs the shim too where there is no GPU, and only there.
own=(-u LD_PRELOAD); case $HL_RENDER in */card*) own=() ;; esac
cc -shared -fPIC -o /tmp/shim.so /run/hl/shim.c -ldl || exit 1
LD_LIBRARY_PATH=/run/x/usr/lib LD_PRELOAD=/tmp/shim.so \
  WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 \
  WLR_RENDERER=${HL_RENDER:+gles2} WLR_RENDER_DRM_DEVICE=$HL_RENDER WLR_RENDERER_ALLOW_SOFTWARE=1 \
  cage -- env -u LD_LIBRARY_PATH "${own[@]}" Hyprland >/run/w/hyprland.log 2>&1 &
for _ in $(seq 100); do
  sig=$(ls /run/n/hypr 2>/dev/null | head -1)
  [ -n "$sig" ] && HYPRLAND_INSTANCE_SIGNATURE=$sig hyprctl version >/dev/null 2>&1 && break
  sig=
  sleep 0.1
done
[ -n "$sig" ] || { echo "Hyprland did not start:"; tail -20 /run/w/hyprland.log; exit 1; }
export HYPRLAND_INSTANCE_SIGNATURE=$sig
WAYLAND_DISPLAY=$(cd /run/n && ls -t wayland-? | head -1); export WAYLAND_DISPLAY
# The nested output draws only when cage does. One of its own always does.
hyprctl output create headless MAIN >/dev/null
for _ in $(seq 50); do hyprctl -j monitors | grep -q '"MAIN"' && break; sleep 0.05; done
hyprctl dispatch "hl.dsp.focus({ monitor = 'MAIN' })" >/dev/null
"$@"
