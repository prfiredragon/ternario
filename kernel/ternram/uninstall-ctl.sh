#!/usr/bin/env bash
set -euo pipefail

PKG_NAME="ternram-ctl"
PKG_VER="0.2.0"
MOD_NAME="ternram_ctl"
MODULES_LOAD_CONF="/etc/modules-load.d/${PKG_NAME}.conf"
UDEV_RULE="/etc/udev/rules.d/99-${PKG_NAME}.rules"

if [[ "${EUID}" -ne 0 ]]; then
    echo "Error: ejecuta este script con sudo:"
    echo "  sudo $0"
    exit 1
fi

echo "==> [1/4] Descargando módulo ${MOD_NAME} (si está cargado)..."
if lsmod | grep -q "^${MOD_NAME}\b"; then
    modprobe -r "${MOD_NAME}" 2>/dev/null || rmmod "${MOD_NAME}"
fi

echo "==> [2/4] Eliminando configuración de arranque y regla udev..."
rm -f "${MODULES_LOAD_CONF}" "${UDEV_RULE}"
if command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules
fi

echo "==> [3/4] Removiendo ${PKG_NAME}/${PKG_VER} de DKMS..."
if command -v dkms >/dev/null 2>&1; then
    if dkms status -m "${PKG_NAME}" -v "${PKG_VER}" | grep -q "${PKG_NAME}"; then
        dkms remove -m "${PKG_NAME}" -v "${PKG_VER}" --all
    fi
fi

echo "==> [4/4] Borrando fuentes en /usr/src/${PKG_NAME}-*..."
rm -rf /usr/src/"${PKG_NAME}"-*

echo "Desinstalación completa de ${MOD_NAME} (/dev/ternram-ctl)."
