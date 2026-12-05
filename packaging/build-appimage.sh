#!/usr/bin/env bash
# Packs a release build of Task Center into an AppImage.
#   packaging/build-appimage.sh [path/to/task-center] [out-dir]
# Needs curl and desktop-file-validate (package "desktop-file-utils"); zsyncmake (package "zsync") makes the .zsync file for delta updates.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-$ROOT/target/release/task-center}"
OUT="${2:-$ROOT/dist}"
ARCH="${ARCH:-$(uname -m)}"
NAME="Task_Center-$ARCH.AppImage"
TOOLS="${TOOLS_DIR:-$ROOT/target/appimage-tools}"
APPIMAGETOOL_VERSION="${APPIMAGETOOL_VERSION:-1.9.1}"

[ -x "$BIN" ] || { echo "no binary at $BIN (run cargo build --release)" >&2; exit 1; }
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

APPDIR="$(mktemp -d)/AppDir"
trap 'rm -rf "$(dirname "$APPDIR")"' EXIT
install -Dm755 "$BIN" "$APPDIR/usr/bin/task-center"
install -Dm644 "$ROOT/packaging/io.github.TaskCenter.desktop" "$APPDIR/usr/share/applications/io.github.TaskCenter.desktop"
install -Dm644 "$ROOT/data/io.github.TaskCenter.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/io.github.TaskCenter.svg"
install -Dm644 "$ROOT/data/icon-256.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/io.github.TaskCenter.png"
cp "$APPDIR/usr/share/applications/io.github.TaskCenter.desktop" "$APPDIR/"
cp "$ROOT/data/icon-256.png" "$APPDIR/io.github.TaskCenter.png"
ln -s io.github.TaskCenter.png "$APPDIR/.DirIcon"
# The program needs nothing but the system's own libraries (libc, and OpenGL,
# Wayland and X11, which it loads at run time), so AppRun is the program itself.
ln -s usr/bin/task-center "$APPDIR/AppRun"

mkdir -p "$TOOLS"
TOOL="$TOOLS/appimagetool-$APPIMAGETOOL_VERSION-$ARCH.AppImage"
if [ ! -x "$TOOL" ]; then
  curl -fsSL -o "$TOOL.part" \
    "https://github.com/AppImage/appimagetool/releases/download/$APPIMAGETOOL_VERSION/appimagetool-$ARCH.AppImage"
  chmod +x "$TOOL.part" && mv "$TOOL.part" "$TOOL"
fi

mkdir -p "$OUT"
# AppImageUpdate / Gear Lever can find new releases on GitHub from this
UPDATE_INFO="gh-releases-zsync|DiverOfDark|task-center|latest|Task_Center-$ARCH.AppImage.zsync"
# --appimage-extract-and-run: works where FUSE isn't available (containers, CI)
(cd "$OUT" && ARCH="$ARCH" "$TOOL" --appimage-extract-and-run -n -u "$UPDATE_INFO" "$APPDIR" "$OUT/$NAME")
echo "built $OUT/$NAME"
