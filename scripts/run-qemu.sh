#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

TARGET="${1:-cluster}"
QEMU_ROOT="${STARSHIP_QEMU_ROOT:-.protostar/qemu}"
CLUSTER_BOARD_PORT="${STARSHIP_QEMU_CLUSTER_BOARD_PORT:-19400}"
INFOTAINMENT_BOARD_PORT="${STARSHIP_QEMU_INFOTAINMENT_BOARD_PORT:-19401}"
DRY_RUN="${STARSHIP_QEMU_DRY_RUN:-0}"

if [ "${TARGET}" = "both" ]; then
    CLUSTER_IMG="${STARSHIP_QEMU_CLUSTER_IMAGE:-${QEMU_ROOT}/cluster/starship-cluster-dev.qcow2}"
    INFOTAINMENT_IMG="${STARSHIP_QEMU_INFOTAINMENT_IMAGE:-${QEMU_ROOT}/infotainment/starship-infotainment-dev.qcow2}"
    if [ "${DRY_RUN}" = "1" ]; then
        STARSHIP_QEMU_IMAGE="${CLUSTER_IMG}" "$0" cluster
        STARSHIP_QEMU_IMAGE="${INFOTAINMENT_IMG}" "$0" infotainment
        exit 0
    fi
    missing=0
    if [ ! -f "${CLUSTER_IMG}" ]; then
        echo "Cluster QEMU disk image not found: ${CLUSTER_IMG} (run 'make setup-dev-cluster')" >&2
        missing=1
    fi
    if [ ! -f "${INFOTAINMENT_IMG}" ]; then
        echo "Infotainment QEMU disk image not found: ${INFOTAINMENT_IMG} (run 'make setup-dev-infotainment')" >&2
        missing=1
    fi
    if [ "${missing}" -ne 0 ]; then
        exit 1
    fi

    cluster_pid=""
    infotainment_pid=""
    cleanup() {
        local status=$?
        trap - EXIT INT TERM
        for pid in "${cluster_pid}" "${infotainment_pid}"; do
            if [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null; then
                kill -TERM "${pid}" 2>/dev/null || true
            fi
        done
        local deadline=$((SECONDS + 3))
        while [ "${SECONDS}" -lt "${deadline}" ]; do
            local alive=0
            for pid in "${cluster_pid}" "${infotainment_pid}"; do
                if [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null; then
                    alive=1
                fi
            done
            [ "${alive}" -eq 0 ] && break
            sleep 0.1
        done
        for pid in "${cluster_pid}" "${infotainment_pid}"; do
            if [ -n "${pid}" ] && kill -0 "${pid}" 2>/dev/null; then
                kill -KILL "${pid}" 2>/dev/null || true
            fi
        done
        for pid in "${cluster_pid}" "${infotainment_pid}"; do
            if [ -n "${pid}" ]; then
                wait "${pid}" 2>/dev/null || true
            fi
        done
        exit "${status}"
    }
    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM

    STARSHIP_QEMU_IMAGE="${CLUSTER_IMG}" "$0" cluster &
    cluster_pid=$!
    STARSHIP_QEMU_IMAGE="${INFOTAINMENT_IMG}" "$0" infotainment &
    infotainment_pid=$!

    wait -n "${cluster_pid}" "${infotainment_pid}"
    exit $?
fi

BOARD_NET_ARGS=()
GPU_AUTO_VENUS="0"
case "${TARGET}" in
    cluster)
        PROFILE="cluster"
        PROFILE_DIR="${QEMU_ROOT}/cluster"
        IMAGE="${STARSHIP_QEMU_IMAGE:-${PROFILE_DIR}/starship-cluster-dev.qcow2}"
        DEFAULT_SSH_PORT="2222"
        SSH_PORT="${STARSHIP_QEMU_CLUSTER_SSH_PORT:-${STARSHIP_QEMU_SSH_PORT:-${DEFAULT_SSH_PORT}}}"
        # Constrained Radxa Zero 3E-class Cluster SBC budget
        MEMORY="${STARSHIP_QEMU_CLUSTER_MEMORY:-${STARSHIP_QEMU_MEMORY:-1024}}"
        CPUS="${STARSHIP_QEMU_CLUSTER_CPUS:-${STARSHIP_QEMU_CPUS:-2}}"
        GPU_DEVICE="${STARSHIP_QEMU_CLUSTER_GPU_DEVICE:-${STARSHIP_QEMU_GPU_DEVICE:-}}"
        GPU_AUTO_VENUS="1"
        GPU_VENUS_HOSTMEM="256M"
        PROTOSTAR_SOCK="${STARSHIP_QEMU_PROTOSTAR_SOCK:-${QEMU_ROOT}/protostar.sock}"
        MON_SOCK="${STARSHIP_QEMU_MON_SOCK:-${PROFILE_DIR}/qemu-mon.sock}"
        VM_NAME="Starship Cluster"
        BOARD_NET_ARGS=(
            -device virtio-net-pci,netdev=net0,mac=52:54:00:42:00:11
            -netdev "dgram,id=board0,local.type=inet,local.host=127.0.0.1,local.port=${CLUSTER_BOARD_PORT},remote.type=inet,remote.host=127.0.0.1,remote.port=${INFOTAINMENT_BOARD_PORT}"
            -device virtio-net-pci,netdev=board0,mac=52:54:00:42:00:01
        )
        ;;
    infotainment)
        PROFILE="infotainment"
        PROFILE_DIR="${QEMU_ROOT}/infotainment"
        IMAGE="${STARSHIP_QEMU_IMAGE:-${PROFILE_DIR}/starship-infotainment-dev.qcow2}"
        DEFAULT_SSH_PORT="2223"
        SSH_PORT="${STARSHIP_QEMU_INFOTAINMENT_SSH_PORT:-${STARSHIP_QEMU_SSH_PORT:-${DEFAULT_SSH_PORT}}}"
        # Main Compute Unit (QCS6490 / RK3588-class) Infotainment domain budget
        MEMORY="${STARSHIP_QEMU_INFOTAINMENT_MEMORY:-${STARSHIP_QEMU_MEMORY:-4096}}"
        CPUS="${STARSHIP_QEMU_INFOTAINMENT_CPUS:-${STARSHIP_QEMU_CPUS:-4}}"
        GPU_DEVICE="${STARSHIP_QEMU_INFOTAINMENT_GPU_DEVICE:-${STARSHIP_QEMU_GPU_DEVICE:-}}"
        GPU_AUTO_VENUS="1"
        GPU_VENUS_HOSTMEM="256M"
        PROTOSTAR_SOCK=""
        MON_SOCK="${STARSHIP_QEMU_MON_SOCK:-${PROFILE_DIR}/qemu-mon.sock}"
        VM_NAME="Starship Infotainment"
        BOARD_NET_ARGS=(
            -device virtio-net-pci,id=mgmt0,netdev=net0,mac=52:54:00:42:00:12
            -netdev "dgram,id=board0,local.type=inet,local.host=127.0.0.1,local.port=${INFOTAINMENT_BOARD_PORT},remote.type=inet,remote.host=127.0.0.1,remote.port=${CLUSTER_BOARD_PORT}"
            -device virtio-net-pci,netdev=board0,mac=52:54:00:42:00:02
            -netdev "user,id=wan0,net=10.0.3.0/24,dhcpstart=10.0.3.15"
            -device virtio-net-pci,id=iphone_wan,netdev=wan0,mac=52:54:00:42:00:22
        )
        ;;
    *)
        PROFILE="custom"
        PROFILE_DIR="${QEMU_ROOT}"
        IMAGE="${TARGET}"
        SSH_PORT="${STARSHIP_QEMU_SSH_PORT:-2222}"
        MEMORY="${STARSHIP_QEMU_MEMORY:-2048}"
        CPUS="${STARSHIP_QEMU_CPUS:-2}"
        GPU_DEVICE="${STARSHIP_QEMU_GPU_DEVICE:-}"
        GPU_AUTO_VENUS="1"
        GPU_VENUS_HOSTMEM="256M"
        PROTOSTAR_SOCK="${STARSHIP_QEMU_PROTOSTAR_SOCK:-${QEMU_ROOT}/protostar.sock}"
        MON_SOCK="${STARSHIP_QEMU_MON_SOCK:-${PROFILE_DIR}/qemu-mon.sock}"
        VM_NAME="Starship QEMU"
        BOARD_NET_ARGS=(
            -device virtio-net-pci,netdev=net0
        )
        ;;
esac

DISPLAY_BACKEND="${STARSHIP_QEMU_DISPLAY:-gtk,gl=on,show-cursor=on}"

if [ -z "${GPU_DEVICE}" ]; then
    if [ "${GPU_AUTO_VENUS}" = "1" ] \
        && [ -r /dev/udmabuf ] && [ -w /dev/udmabuf ] \
        && qemu-system-x86_64 -device virtio-gpu-gl,help 2>/dev/null | grep 'venus=' >/dev/null; then
        GPU_DEVICE="virtio-gpu-gl,blob=on,venus=on,hostmem=${GPU_VENUS_HOSTMEM}"
    else
        GPU_DEVICE="virtio-gpu-gl"
    fi
fi

print_banner() {
    echo "[starship-qemu] profile=${PROFILE} ram=${MEMORY}MB vcpus=${CPUS} gpu=${GPU_DEVICE}"
}

if [ "${DRY_RUN}" = "1" ]; then
    print_banner
    exit 0
fi

if [ ! -f "${IMAGE}" ]; then
    cat >&2 <<EOF
QEMU disk image not found: ${IMAGE}
Run 'make setup-dev-${PROFILE}' or set STARSHIP_QEMU_IMAGE=<path-to-qcow2>.
EOF
    exit 1
fi

mkdir -p "${QEMU_ROOT}" "${PROFILE_DIR}"

check_stale_socket() {
    local sock="$1"
    python3 - "$sock" <<'PY'
import errno, os, socket, stat, sys

path = sys.argv[1]
if not os.path.lexists(path):
    sys.exit(0)
if not stat.S_ISSOCK(os.lstat(path).st_mode):
    sys.exit(f"Refusing to overwrite non-socket path: {path}")
with socket.socket(socket.AF_UNIX) as probe:
    probe.settimeout(0.5)
    try:
        probe.connect(path)
    except OSError as exc:
        if exc.errno in (errno.ECONNREFUSED, errno.ENOENT):
            os.unlink(path)
        else:
            sys.exit(f"Cannot inspect socket {path}: {exc}")
    else:
        sys.exit(f"Socket already active (QEMU already running?): {path}")
PY
}

check_stale_socket "${MON_SOCK}"

USB_PROTOSTAR_ARGS=()
if [ -n "${PROTOSTAR_SOCK}" ]; then
    mkdir -p "$(dirname "${PROTOSTAR_SOCK}")"
    check_stale_socket "${PROTOSTAR_SOCK}"
    USB_PROTOSTAR_ARGS=(
        -device qemu-xhci,id=xhci
        -chardev "socket,id=protostar,path=${PROTOSTAR_SOCK},server=on,wait=off"
        -device usb-serial,chardev=protostar,id=protostar-usb,always-plugged=on
    )
fi

ACCEL_ARGS=()
if [ "${STARSHIP_QEMU_ACCEL:-auto}" != "tcg" ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
    ACCEL_ARGS=(-enable-kvm -cpu host)
else
    echo "Warning: /dev/kvm unavailable; falling back to TCG software CPU emulation" >&2
    ACCEL_ARGS=(-cpu max)
fi

INPUT_ARGS=(-device virtio-tablet-pci -device virtio-keyboard-pci)
if [ "${STARSHIP_QEMU_MULTITOUCH:-1}" != "0" ] \
    && qemu-system-x86_64 -device help 2>/dev/null | grep 'virtio-multitouch-pci' >/dev/null; then
    INPUT_ARGS+=(-device virtio-multitouch-pci)
fi

print_banner

exec qemu-system-x86_64 \
    -name "${VM_NAME}" \
    "${ACCEL_ARGS[@]}" \
    -m "${MEMORY}" \
    -smp "${CPUS}" \
    -drive "file=${IMAGE},format=qcow2,if=virtio" \
    -vga none \
    -device "${GPU_DEVICE}" \
    -display "${DISPLAY_BACKEND}" \
    "${INPUT_ARGS[@]}" \
    "${USB_PROTOSTAR_ARGS[@]}" \
    -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:${SSH_PORT}-:22" \
    "${BOARD_NET_ARGS[@]}" \
    -monitor "unix:${MON_SOCK},server=on,wait=off"
