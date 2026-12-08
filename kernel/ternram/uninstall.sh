#!/usr/bin/env bash
set -euo pipefail

<<<<<<< HEAD
PKG_NAME="ternram-ctl"
MOD_NAME="ternram_ctl"
PKG_VER="0.3.0"
DKMS_SRC="/usr/src/${PKG_NAME}-${PKG_VER}"
MODULES_LOAD_CONF="/etc/modules-load.d/${PKG_NAME}.conf"
UDEV_RULE="/etc/udev/rules.d/99-${PKG_NAME}.rules"
MODPROBE_CONF="/etc/modprobe.d/${PKG_NAME}.conf"
=======
PKG_NAME="ternram"
PKG_VER="0.1.0"
DKMS_SRC="/usr/src/${PKG_NAME}-${PKG_VER}"
MODULES_LOAD_CONF="/etc/modules-load.d/${PKG_NAME}.conf"
UDEV_RULE="/etc/udev/rules.d/99-${PKG_NAME}.rules"
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897

if [[ "${EUID}" -ne 0 ]]; then
    echo "Error: ejecuta este script con sudo:"
    echo "  sudo $0"
    exit 1
fi

echo "==> [1/4] Descargando módulo ${PKG_NAME} (si está cargado)..."
<<<<<<< HEAD
if lsmod | grep -q "^${MOD_NAME}\b"; then
    if ! modprobe -r "${MOD_NAME}" 2>/dev/null; then
        rmmod "${MOD_NAME}"
=======
if lsmod | grep -q "^${PKG_NAME}\b"; then
    if ! modprobe -r "${PKG_NAME}" 2>/dev/null; then
        rmmod "${PKG_NAME}"
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    fi
fi

echo "==> [2/4] Eliminando configuración de arranque y regla udev..."
<<<<<<< HEAD
rm -f "${MODULES_LOAD_CONF}" "${UDEV_RULE}" "${MODPROBE_CONF}"
=======
rm -f "${MODULES_LOAD_CONF}" "${UDEV_RULE}"
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
if command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules
fi

echo "==> [3/4] Removiendo ${PKG_NAME}/${PKG_VER} de DKMS..."
if command -v dkms >/dev/null 2>&1; then
    if dkms status -m "${PKG_NAME}" -v "${PKG_VER}" | grep -q "${PKG_NAME}"; then
        dkms remove -m "${PKG_NAME}" -v "${PKG_VER}" --all
    fi
fi

echo "==> [4/4] Borrando fuentes en ${DKMS_SRC}..."
rm -rf "${DKMS_SRC}"

echo ""
echo "Desinstalación completa: ${PKG_NAME} removido de DKMS, arranque y udev (RAM liberada)."
