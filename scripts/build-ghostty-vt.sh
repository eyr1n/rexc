#!/bin/sh
# Build libghostty-vt from the pinned third_party/ghostty submodule.
#
# Uses `zig` from PATH when it is the version Ghostty requires (the Docker
# build image has it); otherwise downloads that version into .tools/zig,
# checked against the sha256 in ziglang.org's index.json. Installs the
# library into third_party/ghostty-vt-out.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC="$ROOT/third_party/ghostty"
OUT="$ROOT/third_party/ghostty-vt-out"
TOOLS="$ROOT/.tools"

if [ ! -f "$SRC/build.zig.zon" ]; then
  git -C "$ROOT" submodule update --init --depth 1 third_party/ghostty
fi

ZIG_VERSION=$(sed -n 's/.*\.minimum_zig_version = "\(.*\)".*/\1/p' "$SRC/build.zig.zon")
ZIG="$TOOLS/zig/zig"
if command -v zig >/dev/null 2>&1 && [ "$(zig version)" = "$ZIG_VERSION" ]; then
  ZIG=$(command -v zig)
fi

if [ ! -x "$ZIG" ] || [ "$("$ZIG" version)" != "$ZIG_VERSION" ]; then
  case "$(uname -m)" in
    x86_64) ARCH=x86_64 ;;
    aarch64 | arm64) ARCH=aarch64 ;;
    *) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;;
  esac
  echo "fetching Zig $ZIG_VERSION ($ARCH-linux)" >&2
  rm -rf "$TOOLS/zig" "$TOOLS/dl"
  mkdir -p "$TOOLS/dl" "$TOOLS/zig"
  curl -fsSL https://ziglang.org/download/index.json -o "$TOOLS/dl/index.json"
  set -- $(python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))[sys.argv[2]][sys.argv[3] + "-linux"]
print(d["tarball"], d["shasum"])' "$TOOLS/dl/index.json" "$ZIG_VERSION" "$ARCH")
  curl -fsSL "$1" -o "$TOOLS/dl/zig.tar.xz"
  echo "$2  $TOOLS/dl/zig.tar.xz" | sha256sum -c - >&2
  tar -xJf "$TOOLS/dl/zig.tar.xz" -C "$TOOLS/zig" --strip-components=1
fi

cd "$SRC"
"$ZIG" build -Demit-lib-vt -Doptimize=ReleaseFast --prefix "$OUT"
echo "libghostty-vt installed to $OUT" >&2
