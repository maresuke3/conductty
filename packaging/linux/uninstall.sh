#!/bin/sh
set -eu

PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="${PREFIX}/bin"
APP_DIR="${PREFIX}/share/applications"
ICON_DIR="${PREFIX}/share/icons/hicolor/256x256/apps"
DOC_DIR="${PREFIX}/share/doc/conductty"

rm -f "${BIN_DIR}/conductty" "${BIN_DIR}/conductty-server"
rm -f "${APP_DIR}/conductty.desktop"
rm -f "${ICON_DIR}/conductty.png"
rm -rf "${DOC_DIR}"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true
fi

echo "Uninstalled conductty from ${PREFIX}"
