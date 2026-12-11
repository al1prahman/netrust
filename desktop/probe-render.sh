#!/usr/bin/env bash
# Try webkit render backends under the headless sway and report page brightness.
# Bright (>0.5) means the white test page actually painted.
set -u
cd /home/al1p/Projects/netrust || exit 1
export XDG_RUNTIME_DIR=/tmp/swaytest
export WAYLAND_DISPLAY=wayland-1
URL='data:text/html,<body style="background:white"><h1 style="color:red;font-size:60px">HALO TEST 789</h1></body>'

run_case() {
  local name="$1"; shift
  local pid
  pid=$(pgrep -x netrust-desktop || true)
  [ -n "$pid" ] && kill "$pid" 2>/dev/null
  sleep 1
  env "$@" NETRUST_URL="$URL" ./desktop/target/release/netrust-desktop >/tmp/swaytest/case.log 2>&1 &
  sleep 9
  grim -o HEADLESS-1 "/tmp/swaytest/case-$name.png" 2>/dev/null
  local mean
  mean=$(convert "/tmp/swaytest/case-$name.png" -colorspace Gray -format "%[fx:mean]" info: 2>/dev/null)
  echo "$name -> brightness=$mean"
  pid=$(pgrep -x netrust-desktop || true)
  [ -n "$pid" ] && kill "$pid" 2>/dev/null
  sleep 1
}

run_case baseline
run_case nodmabuf WEBKIT_DISABLE_DMABUF_RENDERER=1
run_case nocomp WEBKIT_DISABLE_COMPOSITING_MODE=1
run_case software LIBGL_ALWAYS_SOFTWARE=1
run_case both WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DISABLE_COMPOSITING_MODE=1 LIBGL_ALWAYS_SOFTWARE=1
echo done
