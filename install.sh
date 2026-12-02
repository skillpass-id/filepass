#!/usr/bin/env sh
set -eu

REPO="skillpass-id/filepass"
BIN_DIR="${HOME}/.local/bin"
CONFIG_DIR="${HOME}/.config/filepass"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "${OS}" in
  Darwin)
    OS_TARGET="apple-darwin"
    EXT="tar.gz"
    BIN_NAME="filepass"
    ;;
  Linux)
    OS_TARGET="unknown-linux-gnu"
    EXT="tar.gz"
    BIN_NAME="filepass"
    ;;
  MINGW*|MSYS*|CYGWIN*)
    OS_TARGET="pc-windows-msvc"
    EXT="zip"
    BIN_NAME="filepass.exe"
    ;;
  *)
    echo "Nem támogatott operációs rendszer: ${OS}" >&2
    exit 1
    ;;
esac

case "${ARCH}" in
  arm64|aarch64)
    ARCH_TARGET="aarch64"
    ;;
  x86_64|amd64)
    ARCH_TARGET="x86_64"
    ;;
  *)
    echo "Nem támogatott processzor architektúra: ${ARCH}" >&2
    exit 1
    ;;
esac

if [ "${OS_TARGET}" = "unknown-linux-gnu" ] && [ "${ARCH_TARGET}" != "x86_64" ]; then
  echo "Jelenleg Linuxra csak x86_64 előfordított bináris érhető el." >&2
  exit 1
fi

if [ "${OS_TARGET}" = "pc-windows-msvc" ]; then
  ARCH_TARGET="x86_64"
fi

TARGET="${ARCH_TARGET}-${OS_TARGET}"
ARCHIVE="filepass-${TARGET}.${EXT}"
URL="https://github.com/${REPO}/releases/latest/download/${ARCHIVE}"

TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "${TMP_DIR}"
}
trap cleanup EXIT

echo ">>> FilePass letöltése (${TARGET})..."
curl -fsSL "${URL}" -o "${TMP_DIR}/${ARCHIVE}"

mkdir -p "${BIN_DIR}"
if [ "${EXT}" = "zip" ]; then
  if command -v unzip >/dev/null 2>&1; then
    unzip -q "${TMP_DIR}/${ARCHIVE}" -d "${TMP_DIR}"
  else
    powershell.exe -NoProfile -Command "Expand-Archive -Path '${TMP_DIR}/${ARCHIVE}' -DestinationPath '${TMP_DIR}' -Force"
  fi
  cp "${TMP_DIR}/${BIN_NAME}" "${BIN_DIR}/${BIN_NAME}"
else
  tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}"
  install -m 755 "${TMP_DIR}/${BIN_NAME}" "${BIN_DIR}/${BIN_NAME}"
fi

if [ "${OS}" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
  xattr -d com.apple.quarantine "${BIN_DIR}/${BIN_NAME}" 2>/dev/null || true
fi

# Ensure ~/.local/bin is in PATH for future shells
case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *)
    EXPORT_LINE='export PATH="$HOME/.local/bin:$PATH"'
    for RC_FILE in "${HOME}/.zshrc" "${HOME}/.bashrc"; do
      if [ -f "${RC_FILE}" ] || { [ "${RC_FILE}" = "${HOME}/.zshrc" ] && [ "${OS}" = "Darwin" ]; }; then
        if ! grep -qs '\.local/bin' "${RC_FILE}" 2>/dev/null; then
          printf '\n%s\n' "${EXPORT_LINE}" >> "${RC_FILE}"
        fi
      fi
    done
    ;;
esac

if [ ! -f "${CONFIG_DIR}/.env" ]; then
  "${BIN_DIR}/${BIN_NAME}" init --auto
else
  echo ">>> Meglévő konfiguráció megtartva: ${CONFIG_DIR}/.env"
fi

echo ">>> Szinkron mappa kitűzése a fájlkezelőbe..."
"${BIN_DIR}/${BIN_NAME}" pin-folder || true

echo ">>> Háttérben futó automatikus indítás beállítása..."
"${BIN_DIR}/${BIN_NAME}" install-autostart

CURRENT_KEY="$("${BIN_DIR}/${BIN_NAME}" key 2>/dev/null || true)"
echo ""
echo "=================================================="
echo " FilePass sikeresen telepítve és elindítva!"
echo "=================================================="
if [ -n "${CURRENT_KEY}" ]; then
  echo " Szinkron kulcs  : ${CURRENT_KEY}"
fi
echo " Szinkron mappa  : ${HOME}/FilePass"
echo " Konfiguráció    : ${CONFIG_DIR}/.env"
echo ""
echo " Másik géphez csatlakozás:"
echo "   Nyisd meg a webes felületet (\`filepass ui\` vagy a tálca ikon),"
echo "   és kattints a „Kulcs beállítása” gombra!"
echo ""
echo " További Mac / Linux gépre telepítés:"
echo "   curl -fsSL https://raw.githubusercontent.com/${REPO}/main/install.sh | sh"
echo " További Windows gépre telepítés (PowerShell):"
echo "   irm https://raw.githubusercontent.com/${REPO}/main/install.ps1 | iex"
echo "=================================================="
