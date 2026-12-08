#!/usr/bin/env bash
set -euo pipefail

<<<<<<< HEAD
PKG_NAME="ternram-ctl"      # paquete DKMS (no choca con el ternram v0.2 original)
MOD_NAME="ternram_ctl"      # nombre del módulo del kernel
DEV_NAME="ternram-ctl"      # /dev/ternram-ctl
PKG_VER="0.3.0"
OWNER_USER="${SUDO_USER:-robert}"
=======
PKG_NAME="ternram"
PKG_VER="0.1.0"
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DKMS_SRC="/usr/src/${PKG_NAME}-${PKG_VER}"
MODULES_LOAD_CONF="/etc/modules-load.d/${PKG_NAME}.conf"
UDEV_RULE="/etc/udev/rules.d/99-${PKG_NAME}.rules"
<<<<<<< HEAD
MODPROBE_CONF="/etc/modprobe.d/${PKG_NAME}.conf"
=======
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897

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
<<<<<<< HEAD
if lsmod | grep -q "^${MOD_NAME}\b"; then
    modprobe -r "${MOD_NAME}" || rmmod "${MOD_NAME}"
fi
if dkms status -m "${PKG_NAME}" | grep -q "${PKG_NAME}"; then
    for old_ver in "${PKG_VER}"; do
        if dkms status -m "${PKG_NAME}" -v "${old_ver}" | grep -q "${PKG_NAME}"; then
            dkms remove -m "${PKG_NAME}" -v "${old_ver}" --all || true
        fi
        rm -rf "/usr/src/${PKG_NAME}-${old_ver}"
    done
=======
if lsmod | grep -q "^${PKG_NAME}\b"; then
    modprobe -r "${PKG_NAME}" || rmmod "${PKG_NAME}"
fi
if dkms status -m "${PKG_NAME}" -v "${PKG_VER}" | grep -q "${PKG_NAME}"; then
    dkms remove -m "${PKG_NAME}" -v "${PKG_VER}" --all
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
fi
rm -rf "${DKMS_SRC}"

echo "==> [2/6] Copiando fuentes a ${DKMS_SRC}..."
mkdir -p "${DKMS_SRC}"
cp "${SRC_DIR}/Kbuild" \
   "${SRC_DIR}/Makefile" \
<<<<<<< HEAD
   "${SRC_DIR}/ternram_ctl.rs" \
=======
   "${SRC_DIR}/ternram.rs" \
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
   "${SRC_DIR}/dkms.conf" \
   "${DKMS_SRC}/"

echo "==> [3/6] Registrando, compilando e instalando en DKMS..."
dkms add -m "${PKG_NAME}" -v "${PKG_VER}"
dkms build -m "${PKG_NAME}" -v "${PKG_VER}"
dkms install -m "${PKG_NAME}" -v "${PKG_VER}"

echo "==> [4/6] Configurando carga automática al inicio (${MODULES_LOAD_CONF})..."
<<<<<<< HEAD
printf '%s\n' "${MOD_NAME}" > "${MODULES_LOAD_CONF}"

echo "==> [5/6] Configurando regla udev para permisos 0600 de ${OWNER_USER} (${UDEV_RULE})..."
printf 'KERNEL=="%s", OWNER="%s", MODE="0600"\n' "${DEV_NAME}" "${OWNER_USER}" > "${UDEV_RULE}"
udevadm control --reload-rules

if [[ ! -f "${MODPROBE_CONF}" ]]; then
    cat > "${MODPROBE_CONF}" <<CONF
# ternram_ctl: límites de RAM ternaria (se aplican al cargar el módulo).
# Defaults: 4 GiB en total, 2 GiB por pool, 64 pools. Ejemplo para un modelo de IA de 16 GiB:
#   options ternram_ctl max_total_mb=20480 max_pool_mb=16384
# Después: sudo modprobe -r ternram_ctl && sudo modprobe ternram_ctl   (sin pools en uso)
options ternram_ctl max_total_mb=4096 max_pool_mb=2048 max_pools=64
CONF
    echo "    Creado ${MODPROBE_CONF} con los límites por defecto (4 GiB)."
else
    echo "    Conservando ${MODPROBE_CONF} existente (tus límites no se sobrescriben)."
fi

echo "==> [6/6] Cargando módulo ${MOD_NAME} y verificando /dev/${DEV_NAME}..."
modprobe "${MOD_NAME}"
udevadm trigger --name-match="${DEV_NAME}" || true
sleep 0.2

if [[ -c "/dev/${DEV_NAME}" ]]; then
    ls -l "/dev/${DEV_NAME}"
    echo ""
    echo "Instalación completada. ${PKG_NAME} se recompilará automáticamente con DKMS al actualizar el kernel."
else
    echo "Advertencia: el módulo cargó pero /dev/${DEV_NAME} no apareció todavía. Revisa: sudo dmesg | tail -n 10"
=======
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
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    exit 1
fi
