#!/usr/bin/env bash
# Builds target/HaulMP-Control-<version>-x86_64.AppImage. Used by CI; works locally too.
# Env: VERSION (default: Cargo.toml), UPDATE_INFO (zsync update string, optional).
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=${VERSION:-$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)}
BIN=target/release/haulmp-control
[ -x "$BIN" ] || cargo build --release --locked

APPDIR=target/AppDir
rm -rf "$APPDIR"
install -Dm755 "$BIN" "$APPDIR/usr/bin/haulmp-control"
install -Dm644 packaging/haulmp-control.desktop "$APPDIR/usr/share/applications/haulmp-control.desktop"
install -Dm644 assets/haulmp-control.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/haulmp-control.svg"
ln -s usr/share/applications/haulmp-control.desktop "$APPDIR/haulmp-control.desktop"
ln -s usr/share/icons/hicolor/scalable/apps/haulmp-control.svg "$APPDIR/haulmp-control.svg"
ln -s haulmp-control.svg "$APPDIR/.DirIcon"
cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
exec "$(dirname "$(readlink -f "$0")")/usr/bin/haulmp-control" "$@"
EOF
chmod 755 "$APPDIR/AppRun"

TOOL=target/appimagetool
if [ ! -x "$TOOL" ]; then
    curl -fsSL -o "$TOOL" https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
    chmod +x "$TOOL"
fi

OUT="target/HaulMP-Control-$VERSION-x86_64.AppImage"
# extract-and-run: CI containers have no FUSE
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$TOOL" --no-appstream ${UPDATE_INFO:+-u "$UPDATE_INFO"} "$APPDIR" "$OUT"
# appimagetool writes the .zsync into the working directory
[ -f "$(basename "$OUT").zsync" ] && mv -f "$(basename "$OUT").zsync" target/
echo "built $OUT"
