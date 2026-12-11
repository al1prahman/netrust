#!/usr/bin/env bash
# install.sh — build netRust and register it in the desktop menu.
# Everything lands in the user's own XDG dirs; no root needed.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="${HOME}/.local/bin"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
ICONS="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"

mkdir -p "$BIN_DIR" "$APPS" "$ICONS"

# --- build -------------------------------------------------------------------
if [ -x "${HERE}/target/release/netrust-desktop" ] && [ "${1:-}" != "--rebuild" ]; then
  echo "binary: sudah ada (pakai --rebuild untuk kompilasi ulang)"
else
  if command -v cargo >/dev/null; then
    echo "build: cargo build --release (pertama kali ~3 menit)"
    ( cd "${HERE}" && cargo build --release )
  else
    echo "cargo tidak ada — install rustup dulu" >&2
    exit 1
  fi
fi
install -m 755 "${HERE}/target/release/netrust-desktop" "${BIN_DIR}/netrust-desktop"
install -m 755 "${HERE}/target/release/netrust" "${BIN_DIR}/netrust"

# --- runtime data (ui.html + assets) so the binary works from any cwd ---------
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/netrust"
mkdir -p "${DATA}/assets"
install -m 644 "${HERE}/ui.html" "${DATA}/ui.html"
cp -f "${HERE}"/assets/* "${DATA}/assets/"
echo "data: ${DATA}"

# --- desktop entry -----------------------------------------------------------
sed "s|@BIN@|${BIN_DIR}/netrust-desktop|g; s|@ICON@|${ICONS}/netrust.svg|g" \
  "${HERE}/netrust.desktop" > "${APPS}/netrust.desktop"
chmod 644 "${APPS}/netrust.desktop"
install -m 644 "${HERE}/assets/netrust.svg" "${ICONS}/netrust.svg"

# legacy entries from earlier names — drop them so the menu has one entry
rm -f "${APPS}/Idlix.desktop" "${APPS}/layar.desktop" "${APPS}/flick.desktop" "${APPS}/idlix-linux.desktop"

desktop-file-validate "${APPS}/netrust.desktop" && echo "desktop file: valid"
command -v update-desktop-database >/dev/null && update-desktop-database "$APPS" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -f -t "${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor" 2>/dev/null || true

echo "installed:"
echo "  ${BIN_DIR}/netrust-desktop   (window)"
echo "  ${BIN_DIR}/netrust           (cli)"
echo "  ${APPS}/netrust.desktop"
echo "  ${ICONS}/netrust.svg"
echo
echo "codec webview (sekali saja, butuh sudo):"
echo "  sudo pacman -S --needed gst-plugins-good gst-plugins-bad gst-libav"
