#!/bin/sh
set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="${PREFIX}/bin"
APP_DIR="${PREFIX}/share/applications"
ICON_DIR="${PREFIX}/share/icons/hicolor/256x256/apps"
DOC_DIR="${PREFIX}/share/doc/conductty"

if [ ! -f "${SCRIPT_DIR}/conductty" ] || [ ! -f "${SCRIPT_DIR}/conductty-server" ]; then
  echo "error: run install.sh from the extracted conductty archive directory" >&2
  exit 1
fi

mkdir -p "${BIN_DIR}" "${APP_DIR}" "${ICON_DIR}" "${DOC_DIR}"

install -m 755 "${SCRIPT_DIR}/conductty" "${BIN_DIR}/conductty"
install -m 755 "${SCRIPT_DIR}/conductty-server" "${BIN_DIR}/conductty-server"

if [ -f "${SCRIPT_DIR}/conductty.desktop" ]; then
  sed "s|^Exec=.*|Exec=${BIN_DIR}/conductty|" "${SCRIPT_DIR}/conductty.desktop" > "${APP_DIR}/conductty.desktop"
  chmod 644 "${APP_DIR}/conductty.desktop"
fi

if [ -f "${SCRIPT_DIR}/conductty.png" ]; then
  install -m 644 "${SCRIPT_DIR}/conductty.png" "${ICON_DIR}/conductty.png"
fi

for doc in README.md config.conductty.template; do
  if [ -f "${SCRIPT_DIR}/${doc}" ]; then
    install -m 644 "${SCRIPT_DIR}/${doc}" "${DOC_DIR}/${doc}"
  fi
done

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true
fi

echo "Installed conductty to ${BIN_DIR}/conductty"
case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *) echo "Note: add ${BIN_DIR} to your PATH to run 'conductty' directly." ;;
esac
