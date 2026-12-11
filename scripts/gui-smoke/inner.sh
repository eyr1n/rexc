#!/bin/sh
# In the container: build rexc, start Xvfb and rexc, then source the steps
# file.
set -u
cargo build -q -p rexc || exit 1
OUT=/sock; export LANG=C.UTF-8
Xvfb :99 -screen 0 1100x700x24 -nolisten tcp >/dev/null 2>&1 & XPID=$!
sleep 1
export DISPLAY=:99 GDK_BACKEND=x11 NO_AT_BRIDGE=1 REXC_LOG=${REXC_LOG:-info,rexc=debug}
export XDG_CONFIG_HOME=$(mktemp -d)
mkdir -p "$XDG_CONFIG_HOME/rexc"
echo "host = unix:///sock/rex.sock" > "$XDG_CONFIG_HOME/rexc/config"
"${CARGO_TARGET_DIR:-/work/target}/debug/rexc" open "$2" > $OUT/rexc.log 2>&1 & APID=$!
sleep 5
k() { xdotool key --delay 80 "$@"; sleep 0.7; }
t() { xdotool type --delay 25 "$1"; sleep 0.3; }
shot() { sleep 0.8; import -window root "$OUT/$1.png"; }
click() { xdotool mousemove "$1" "$2" click 1; sleep 1; }
. "/sock/$1"
kill $APID 2>/dev/null; sleep 1; kill $XPID
