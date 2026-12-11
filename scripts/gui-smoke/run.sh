#!/bin/sh
# Drive rexc headless (Xvfb + xdotool in the build container) against a
# real Rex server, and keep screenshots and the log.
#
#   scripts/gui-smoke/run.sh HOST STEPS_FILE SESSION
#
# HOST is an SSH destination running a Rex server. SESSION must be a
# throwaway session (`rexc new -l NAME` with HOST as the configured host):
# the steps type into it, and switching or session-menu steps can reach
# other sessions on the server. Never send keys while the session menu is
# open.
#
# Output goes to $REXC_SMOKE_OUT (default target/gui-smoke). Steps files are
# shell sourced by inner.sh, with helpers k (keys), t (type), shot NAME,
# and click X Y. BOUNCE_AT=N BOUNCE_FOR=M drop the tunnel N seconds in and
# restore it M seconds later, to test reconnecting.
set -eu
[ $# -eq 3 ] || { sed -n '2,15p' "$0" >&2; exit 2; }
HOST=$1 STEPS=$2 SESSION=$3
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OUT=${REXC_SMOKE_OUT:-$ROOT/target/gui-smoke}
mkdir -p "$OUT"
cp "$(dirname "$0")/inner.sh" "$OUT/inner.sh"
cp "$STEPS" "$OUT/steps.sh"

REMOTE=$(ssh -o BatchMode=yes "$HOST" \
  'PATH=$PATH:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin rex server status --json' |
  python3 -c 'import json, sys, urllib.parse
e = json.load(sys.stdin)["endpoint"]
if e.startswith("unix://"): print(urllib.parse.unquote(e[7:]))')
[ -n "$REMOTE" ] || { echo "no Unix socket from rex server status on $HOST" >&2; exit 1; }

tunnel() {
  ssh -o BatchMode=yes -N -o ExitOnForwardFailure=yes -o StreamLocalBindUnlink=yes \
    -o StreamLocalBindMask=0177 -L "$OUT/rex.sock:$REMOTE" "$HOST" &
  echo $! > "$OUT/ssh.pid"
  for _ in $(seq 1 50); do [ -S "$OUT/rex.sock" ] && break; sleep 0.1; done
}
rm -f "$OUT/rex.sock"
tunnel
BOUNCER=
if [ -n "${BOUNCE_AT:-}" ]; then
  ( sleep "$BOUNCE_AT"; kill "$(cat "$OUT/ssh.pid")"; echo "tunnel down" >&2
    sleep "${BOUNCE_FOR:-4}"; tunnel; echo "tunnel up" >&2 ) &
  BOUNCER=$!
fi
make -s -C "$ROOT" run DOCKER_ARGS="-v $OUT:/sock" CMD="sh /sock/inner.sh steps.sh $SESSION" || true
[ -n "$BOUNCER" ] && wait "$BOUNCER"
kill "$(cat "$OUT/ssh.pid")" 2>/dev/null || true
rm -f "$OUT/rex.sock" "$OUT/ssh.pid"
grep -v -E 'dbus|session bus' "$OUT/rexc.log" | tail -5
echo "screenshots and rexc.log: $OUT" >&2
