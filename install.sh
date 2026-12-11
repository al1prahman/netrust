#!/usr/bin/env bash
# install.sh — build the Rust window and register Flick in the desktop menu.
# Everything lands in the user's own XDG dirs; no root needed.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="${HOME}/.local/bin"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
ICONS="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"

chmod +x "${HERE}/flick.py" "${HERE}/flickd.py" "${HERE}/flick-web.py" 2>/dev/null || true
mkdir -p "$BIN_DIR" "$APPS" "$ICONS"

# --- build the native window -------------------------------------------------
if [ -x "${HERE}/desktop/target/release/flick-desktop" ] && [ "${1:-}" != "--rebuild" ]; then
  echo "binary: sudah ada (pakai --rebuild untuk kompilasi ulang)"
else
  if command -v cargo >/dev/null; then
    echo "build: cargo build --release (butuh ~2 menit pertama kali)"
    ( cd "${HERE}/desktop" && cargo build --release )
  else
    echo "cargo tidak ada — lewati build, pakai binary yang sudah ada kalau tersedia" >&2
  fi
fi
install -m 755 "${HERE}/desktop/target/release/flick-desktop" "${BIN_DIR}/flick-desktop"

# --- desktop entry -----------------------------------------------------------
sed "s|@BIN@|${BIN_DIR}/flick-desktop|g; s|@ICON@|${ICONS}/flick.svg|g" \
  "${HERE}/flick.desktop" > "${APPS}/flick.desktop"
chmod 644 "${APPS}/flick.desktop"
install -m 644 "${HERE}/assets/flick.svg" "${ICONS}/flick.svg"

# legacy entries from earlier names — drop them so the menu has one entry
rm -f "${APPS}/Idlix.desktop" "${APPS}/layar.desktop" "${APPS}/idlix-linux.desktop"

desktop-file-validate "${APPS}/flick.desktop" && echo "desktop file: valid"
command -v update-desktop-database >/dev/null && update-desktop-database "$APPS" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -f -t "${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor" 2>/dev/null || true

echo "installed:"
echo "  ${BIN_DIR}/flick-desktop"
echo "  ${APPS}/flick.desktop"
echo "  ${ICONS}/flick.svg"
echo
echo "codec webview (sekali saja, butuh sudo):"
echo "  sudo pacman -S --needed gst-plugins-good gst-plugins-bad gst-libav"
