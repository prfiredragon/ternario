#!/usr/bin/env bash
set -euo pipefail

PKG_NAME="ternram"
PKG_VER="0.1.0"
MOD_NAME="ternram"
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
if lsmod | grep -q "^${MOD_NAME}\b"; then
    modprobe -r "${MOD_NAME}" || rmmod "${MOD_NAME}"
fi
for ver in "${PKG_VER}" "0.2.0"; do
    if dkms status -m "${PKG_NAME}" -v "${ver}" | grep -q "${PKG_NAME}"; then
        dkms remove -m "${PKG_NAME}" -v "${ver}" --all
    fi
    rm -rf "/usr/src/${PKG_NAME}-${ver}"
done

echo "==> [2/6] Copiando fuentes de ${MOD_NAME} (experimento histórico) a ${DKMS_SRC}..."
mkdir -p "${DKMS_SRC}"
cp "${SRC_DIR}/Makefile" "${SRC_DIR}/ternram.rs" "${SRC_DIR}/dkms.conf" "${DKMS_SRC}/"
cat > "${DKMS_SRC}/Kbuild" <<'EOF'
obj-m := ternram.o
RUSTFLAGS_ternram.o := -C target-feature=+popcnt,+bmi2
EOF

echo "==> [3/6] Registrando, compilando e instalando en DKMS..."
dkms add -m "${PKG_NAME}" -v "${PKG_VER}"
dkms build -m "${PKG_NAME}" -v "${PKG_VER}"
dkms install -m "${PKG_NAME}" -v "${PKG_VER}"

echo "==> [4/6] Configurando carga automática al inicio (${MODULES_LOAD_CONF})..."
printf '%s\n' "${MOD_NAME}" > "${MODULES_LOAD_CONF}"

echo "==> [5/6] Configurando regla udev para permisos 0666 (${UDEV_RULE})..."
printf 'KERNEL=="%s", MODE="0666"\n' "${MOD_NAME}" > "${UDEV_RULE}"
udevadm control --reload-rules

echo "==> [6/6] Cargando ${MOD_NAME} y verificando /dev/${MOD_NAME}..."
modprobe "${MOD_NAME}"
udevadm trigger --name-match="${MOD_NAME}" || true
sleep 0.2

if [[ -c "/dev/${MOD_NAME}" ]]; then
    ls -l "/dev/${MOD_NAME}"
    echo "Instalación de ${MOD_NAME} completada."
else
    echo "Advertencia: revisa sudo dmesg | tail -n 10"
    exit 1
fi
