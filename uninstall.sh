#!/usr/bin/env sh
set -eu

PURGE=0
if [ "${1:-}" = "--purge" ]; then
  PURGE=1
fi

BIN_DIR="${HOME}/.local/bin"
CONFIG_DIR="${HOME}/.config/filepass"
OS="$(uname -s)"

echo ">>> FilePass leállítása és eltávolítása..."
if [ -x "${BIN_DIR}/filepass" ]; then
  "${BIN_DIR}/filepass" uninstall-autostart >/dev/null 2>&1 || true
fi

if [ "${OS}" = "Darwin" ]; then
  PLIST="${HOME}/Library/LaunchAgents/id.skillpass.filepass.plist"
  UID_NUM="$(id -u)"
  launchctl bootout "gui/${UID_NUM}" "${PLIST}" >/dev/null 2>&1 || true
  rm -f "${PLIST}"
elif [ "${OS}" = "Linux" ]; then
  systemctl --user disable --now filepass.service >/dev/null 2>&1 || true
  rm -f "${HOME}/.config/systemd/user/filepass.service"
  systemctl --user daemon-reload >/dev/null 2>&1 || true
fi

pkill -x filepass >/dev/null 2>&1 || true
rm -f "${BIN_DIR}/filepass" "${BIN_DIR}/filepass.exe"

if [ "${PURGE}" = "1" ] && [ -d "${CONFIG_DIR}" ]; then
  rm -rf "${CONFIG_DIR}"
  echo ">>> Konfiguráció törölve: ${CONFIG_DIR}"
fi

echo "=================================================="
echo " FilePass sikeresen eltávolítva!"
echo "=================================================="
echo " A szinkronizált fájljaid megmaradtak: ${HOME}/FilePass"
