#!/bin/sh
# Package target/release/rexc as an AppImage, with GTK4, libadwaita, and the
# libraries they need. Runs in the build container (`make appimage`); the
# AppImage lands in target/appimage/.
#
# It bundles Ubuntu 24.04's libraries but not glibc, so it runs on systems
# with glibc 2.39 or newer.
set -eu
cd "$(dirname "$0")/.."
target="${CARGO_TARGET_DIR:-target}"
version="$(cargo pkgid -p rexc | sed 's/.*[#@]//')"
commit="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
dir="$target/appimage"
appdir="$dir/AppDir"
out="$dir/Rexc-$version-$commit-x86_64.AppImage"

rm -rf "$appdir"
mkdir -p "$dir"
# A PNG icon, as desktops expect for an AppImage.
icon="$dir/dev.rexc.Rexc.png"
rsvg-convert -w 256 -h 256 packaging/dev.rexc.Rexc.svg -o "$icon"
# First pass: the binary, its libraries, and GTK's runtime files.
DEPLOY_GTK_VERSION=4 linuxdeploy --appdir "$appdir" \
  --executable "$target/release/rexc" \
  --desktop-file packaging/dev.rexc.Rexc.desktop \
  --icon-file "$icon" \
  --plugin gtk

# The GTK plugin's start-up hook forces X11 (losing Wayland and its input
# methods) and a fixed GTK theme; let GTK and libadwaita choose instead.
hook="$appdir/apprun-hooks/linuxdeploy-plugin-gtk.sh"
sed -i -e '/^export GDK_BACKEND=/d' -e '/^export GTK_THEME=/d' "$hook"

# Second pass: pack the AppDir. Write beside the old AppImage, then rename
# over it: one that is running keeps its copy, where writing in place fails
# with "Text file busy".
LDAI_OUTPUT="$out.new" linuxdeploy --appdir "$appdir" --output appimage
chmod +x "$out.new"
mv -f "$out.new" "$out"
echo "built: $out" >&2
