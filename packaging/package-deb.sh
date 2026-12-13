#!/usr/bin/env bash
# Build dist/ou-file-manager_<version>_amd64.deb
set -euo pipefail
cd "$(dirname "$0")/.."

PKG=ou-file-manager
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
ARCH=amd64
TARGET="${CARGO_TARGET_DIR:-target}/release"
DIST=dist
STAGE="$(mktemp -d)"
chmod 755 "$STAGE"
trap 'rm -rf "$STAGE"' EXIT

cargo build --release

install -Dm755 "$TARGET/$PKG-gtk" "$STAGE/usr/bin/$PKG"
install -Dm755 "$TARGET/$PKG" "$STAGE/usr/bin/$PKG-egui"
install -Dm644 "$PKG.desktop" "$STAGE/usr/share/applications/$PKG.desktop"
install -Dm644 LICENSE "$STAGE/usr/share/doc/$PKG/copyright"
mkdir -p "$STAGE/DEBIAN"
cat > "$STAGE/DEBIAN/control" <<CONTROL
Package: $PKG
Version: $VERSION
Architecture: $ARCH
Maintainer: OU Linux <164853302+PatrickNoFilter@users.noreply.github.com>
Section: x11
Priority: optional
Depends: libc6, libgcc-s1, libgtk-3-0t64, libglib2.0-0t64, libgdk-pixbuf-2.0-0, libcairo2, libpango-1.0-0, libatk1.0-0t64, libx11-6
Recommends: xdg-utils
Description: OU File Manager - a Rust file manager for OU Linux
 A Thunar-inspired file manager built in Rust with the OU theme palette.
 The default frontend is GTK3; the original egui build is installed as
 ou-file-manager-egui.
CONTROL

mkdir -p "$DIST"
dpkg-deb --build --root-owner-group "$STAGE" "$DIST/${PKG}_${VERSION}_${ARCH}.deb"
echo "built $DIST/${PKG}_${VERSION}_${ARCH}.deb"
