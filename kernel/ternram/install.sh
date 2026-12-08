#!/usr/bin/env bash
set -euo pipefail

PKG_NAME="ternram"
PKG_VER="0.1.0"
SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DKMS_SRC="/usr/src/${PKG_NAME}-${PKG_VER}"
MODULES_LOAD_CONF="/etc/modules-load.d/${PKG_NAME}.conf"
UDEV_RULE="/etc/udev/rules.d/99-${PKG_NAME}.rules"

if [[ "${EUID}" -ne 0 ]]; then
    echo "Error: ejecuta este script con sudo:"
    echo "  sudo $0"
    exit 1
fi

if ! command -v dkms >/dev/null 2>&1; then
    echo "Error: 'dkms' no está instalado. Instálalo primero en Arch Linux con:"
    echo "  sudo pacman -S dkms"
    exit 1
fi

if [[ ! -x /usr/bin/rustc ]]; then
    echo "Error: no se encontró /usr/bin/rustc (requerido para coincidir con el kernel de Arch)."
    exit 1
fi

KVER="$(uname -r)"
if [[ ! -d "/lib/modules/${KVER}/build" ]]; then
    echo "Error: faltan los headers del kernel para ${KVER}. Instálalos con:"
    echo "  sudo pacman -S linux-headers"
    exit 1
fi

echo "==> [1/6] Limpiando instalación previa de ${PKG_NAME} (si existe)..."
if lsmod | grep -q "^${PKG_NAME}\b"; then
    modprobe -r "${PKG_NAME}" || rmmod "${PKG_NAME}"
fi
if dkms status -m "${PKG_NAME}" -v "${PKG_VER}" | grep -q "${PKG_NAME}"; then
    dkms remove -m "${PKG_NAME}" -v "${PKG_VER}" --all
fi
rm -rf "${DKMS_SRC}"

echo "==> [2/6] Copiando fuentes a ${DKMS_SRC}..."
mkdir -p "${DKMS_SRC}"
cp "${SRC_DIR}/Kbuild" \
   "${SRC_DIR}/Makefile" \
   "${SRC_DIR}/ternram.rs" \
   "${SRC_DIR}/dkms.conf" \
   "${DKMS_SRC}/"

echo "==> [3/6] Registrando, compilando e instalando en DKMS..."
dkms add -m "${PKG_NAME}" -v "${PKG_VER}"
dkms build -m "${PKG_NAME}" -v "${PKG_VER}"
dkms install -m "${PKG_NAME}" -v "${PKG_VER}"

echo "==> [4/6] Configurando carga automática al inicio (${MODULES_LOAD_CONF})..."
printf '%s\n' "${PKG_NAME}" > "${MODULES_LOAD_CONF}"

echo "==> [5/6] Configurando regla udev para permisos 0666 (${UDEV_RULE})..."
printf 'KERNEL=="%s", MODE="0666"\n' "${PKG_NAME}" > "${UDEV_RULE}"
udevadm control --reload-rules

echo "==> [6/6] Cargando módulo ${PKG_NAME} y verificando /dev/${PKG_NAME}..."
modprobe "${PKG_NAME}"
udevadm trigger --name-match="${PKG_NAME}" || true
sleep 0.2

if [[ -c "/dev/${PKG_NAME}" ]]; then
    ls -l "/dev/${PKG_NAME}"
    echo ""
    echo "Instalación completada. ${PKG_NAME} se recompilará automáticamente con DKMS al actualizar el kernel."
else
    echo "Advertencia: el módulo cargó pero /dev/${PKG_NAME} no apareció todavía. Revisa: sudo dmesg | tail -n 10"
    exit 1
fi
