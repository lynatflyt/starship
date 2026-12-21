#!/usr/bin/env bash
# ==============================================================================
# Starship Main Compute Unit — ARM64 QEMU Xen Type-1 Hypervisor Runner
# ==============================================================================
# Launches `qemu-system-aarch64 -machine virt,virtualization=on,gic-version=3`
# hosting Xen EL2 + Alpine Dom0 + statically partitioned `infotainment` and
# `adas-stub` DomUs.
#
# Network topology exposed to Dom0:
#   - mgmt0  (MAC 52:54:00:42:00:10): QEMU user-net + SSH fwd (127.0.0.1:2224->22)
#   - board0 (MAC 52:54:00:42:00:00): Optional UDP dgram bridge to Cluster VM
#             (127.0.0.1:19401 <-> 127.0.0.1:19400, matching scripts/run-qemu.sh)
#             or Linux TAP device (`--board-tap <ifname>`), bridged in Dom0 via
#             `xenbr-board0` to Infotainment (`10.42.0.2/24`).
#   - wan0   (MAC 52:54:00:42:00:20): Isolated QEMU user-net (`10.0.3.0/24`),
#             bridged in Dom0 via `xenbr-wan0` EXCLUSIVELY to Infotainment.
# ==============================================================================
set -euo pipefail

cd "$(dirname "$0")/.."

XEN_ROOT="${STARSHIP_XEN_ROOT:-.protostar/xen}"
IMAGES_DIR="${XEN_ROOT}/images"
DOM0_IMAGE="${STARSHIP_XEN_DOM0_IMAGE:-${IMAGES_DIR}/starship-xen-dom0.qcow2}"
INFO_IMAGE="${STARSHIP_XEN_INFO_IMAGE:-${IMAGES_DIR}/starship-infotainment.img}"
ADAS_IMAGE="${STARSHIP_XEN_ADAS_IMAGE:-${IMAGES_DIR}/starship-adas-stub.img}"

# Defaults match the 8-core ARM64 static allocation:
#   512 MiB Dom0 + 4096 MiB infotainment + 1024 MiB adas-stub + 512 MiB Xen EL2
MEMORY="${STARSHIP_XEN_MEMORY:-6144}"
CPUS="${STARSHIP_XEN_CPUS:-8}"
SSH_PORT="${STARSHIP_XEN_SSH_PORT:-2224}"
CLUSTER_BOARD_PORT="${STARSHIP_QEMU_CLUSTER_BOARD_PORT:-19400}"
INFOTAINMENT_BOARD_PORT="${STARSHIP_QEMU_INFOTAINMENT_BOARD_PORT:-19401}"
MON_SOCK="${STARSHIP_XEN_MON_SOCK:-${XEN_ROOT}/qemu-mon.sock}"
FIRMWARE="${STARSHIP_XEN_FIRMWARE:-}"

CONNECT_CLUSTER=0
BOARD_TAP=""
HEADLESS=0
DRY_RUN=0
SERIAL_LOG=""

usage() {
    cat <<EOF
Usage: $0 [options]
  --connect-cluster      Bridge board0 to Cluster VM over UDP dgram
                         (127.0.0.1:${INFOTAINMENT_BOARD_PORT} <-> 127.0.0.1:${CLUSTER_BOARD_PORT})
  --board-tap <ifname>   Bridge board0 to a host Linux TAP interface instead of UDP dgram
  --headless             Run without graphical window (-display none -serial mon:stdio)
  --serial-log <path>    Log ARM64 PL011 / Xen serial console output to file (implies headless)
  --memory <MiB>         Total QEMU RAM in MiB (default: ${MEMORY})
  --cpus <N>             Total QEMU vCPUs (default: ${CPUS})
  --ssh-port <port>      Host localhost SSH port forwarded to Dom0:22 (default: ${SSH_PORT})
  --firmware <path>      Explicit ARM64 UEFI firmware path (AAVMF_CODE.fd / QEMU_EFI.fd)
  --dry-run              Print resolved qemu-system-aarch64 command line and exit
  -h, --help             Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --connect-cluster)
            CONNECT_CLUSTER=1
            shift
            ;;
        --board-tap)
            BOARD_TAP="${2:?--board-tap requires an interface name}"
            CONNECT_CLUSTER=1
            shift 2
            ;;
        --headless)
            HEADLESS=1
            shift
            ;;
        --serial-log)
            SERIAL_LOG="${2:?--serial-log requires a file path}"
            HEADLESS=1
            shift 2
            ;;
        --memory)
            MEMORY="${2:?--memory requires MiB value}"
            shift 2
            ;;
        --cpus)
            CPUS="${2:?--cpus requires CPU count}"
            shift 2
            ;;
        --ssh-port)
            SSH_PORT="${2:?--ssh-port requires port}"
            shift 2
            ;;
        --firmware)
            FIRMWARE="${2:?--firmware requires path}"
            shift 2
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

find_arm64_firmware() {
    if [ -n "${FIRMWARE}" ] && [ -r "${FIRMWARE}" ]; then
        printf '%s\n' "${FIRMWARE}"
        return 0
    fi
    local candidate=""
    for candidate in \
        /usr/share/AAVMF/AAVMF_CODE.fd \
        /usr/share/edk2/aarch64/QEMU_EFI.fd \
        /usr/share/qemu-efi-aarch64/QEMU_EFI.fd \
        /usr/share/edk2-armvirt/aarch64/QEMU_EFI.fd \
        /usr/share/OVMF/AAVMF_CODE.fd; do
        if [ -r "${candidate}" ]; then
            printf '%s\n' "${candidate}"
            return 0
        fi
    done
    return 1
}

if ! command -v qemu-system-aarch64 >/dev/null 2>&1; then
    echo "Missing required host tool: qemu-system-aarch64" >&2
    exit 1
fi

if ! FIRMWARE="$(find_arm64_firmware)"; then
    if [ "${DRY_RUN}" -eq 1 ]; then
        FIRMWARE="/usr/share/AAVMF/AAVMF_CODE.fd"
    else
        echo "ARM64 UEFI firmware not found (install qemu-efi-aarch64 / edk2-aarch64 or pass --firmware)." >&2
        exit 1
    fi
fi

if [ "${DRY_RUN}" -eq 0 ] && [ ! -f "${DOM0_IMAGE}" ]; then
    cat >&2 <<EOF
Xen Dom0 disk image not found: ${DOM0_IMAGE}
Run './scripts/setup-xen-dev.sh' first, or set STARSHIP_XEN_DOM0_IMAGE=<path>.
EOF
    exit 1
fi

check_stale_socket() {
    local sock="$1"
    python3 - "$sock" <<'PY'
import errno, os, socket, sys

path = sys.argv[1]
if not os.path.lexists(path):
    sys.exit(0)
if not os.path.stat.S_ISSOCK(os.lstat(path).st_mode):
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

# Build CPU/acceleration arguments:
# Xen requires ARM EL2 (`virtualization=on`). On x86_64 hosts we emulate ARM64
# EL2 via TCG (`-cpu cortex-a76`). On native ARM64 KVM hosts with nested/EL2
# virtualization support, users may opt in via STARSHIP_XEN_ACCEL=kvm.
CPU_ARGS=(-cpu cortex-a76)
if [ "${STARSHIP_XEN_ACCEL:-tcg}" = "kvm" ] && [ "$(uname -m)" = "aarch64" ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
    CPU_ARGS=(-enable-kvm -cpu host)
fi

DRIVE_ARGS=(
    -drive "file=${DOM0_IMAGE},format=qcow2,if=virtio,id=dom0-disk"
)
if [ -f "${INFO_IMAGE}" ] || [ "${DRY_RUN}" -eq 1 ]; then
    DRIVE_ARGS+=(
        -drive "file=${INFO_IMAGE},format=raw,if=virtio,serial=starship-infotainment,id=info-disk"
    )
fi
if [ -f "${ADAS_IMAGE}" ] || [ "${DRY_RUN}" -eq 1 ]; then
    DRIVE_ARGS+=(
        -drive "file=${ADAS_IMAGE},format=raw,if=virtio,serial=starship-adas-stub,id=adas-disk"
    )
fi

NET_ARGS=(
    -netdev "user,id=mgmt0,hostfwd=tcp:127.0.0.1:${SSH_PORT}-:22"
    -device "virtio-net-pci,netdev=mgmt0,mac=52:54:00:42:00:10"
    -netdev "user,id=wan0,net=10.0.3.0/24,dhcpstart=10.0.3.15"
    -device "virtio-net-pci,netdev=wan0,mac=52:54:00:42:00:20"
)

if [ "${CONNECT_CLUSTER}" -eq 1 ]; then
    if [ -n "${BOARD_TAP}" ]; then
        NET_ARGS+=(
            -netdev "tap,id=board0,ifname=${BOARD_TAP},script=no,downscript=no"
            -device "virtio-net-pci,netdev=board0,mac=52:54:00:42:00:00"
        )
    else
        NET_ARGS+=(
            -netdev "dgram,id=board0,local.type=inet,local.host=127.0.0.1,local.port=${INFOTAINMENT_BOARD_PORT},remote.type=inet,remote.host=127.0.0.1,remote.port=${CLUSTER_BOARD_PORT}"
            -device "virtio-net-pci,netdev=board0,mac=52:54:00:42:00:00"
        )
    fi
fi

DISPLAY_ARGS=()
if [ "${HEADLESS}" -eq 1 ]; then
    DISPLAY_ARGS+=(-display none)
    if [ -n "${SERIAL_LOG}" ]; then
        DISPLAY_ARGS+=(-serial "file:${SERIAL_LOG}")
    else
        DISPLAY_ARGS+=(-serial mon:stdio)
    fi
else
    DISPLAY_ARGS+=(
        -device virtio-gpu-pci
        -display "${STARSHIP_XEN_DISPLAY:-gtk}"
        -serial mon:stdio
    )
fi

CMD=(
    qemu-system-aarch64
    -name "Starship Main Compute Unit (Xen Type-1)"
    -machine "virt,virtualization=on,gic-version=3"
    "${CPU_ARGS[@]}"
    -smp "${CPUS}"
    -m "${MEMORY}"
    -bios "${FIRMWARE}"
    "${DRIVE_ARGS[@]}"
    "${NET_ARGS[@]}"
    "${DISPLAY_ARGS[@]}"
    -monitor "unix:${MON_SOCK},server=on,wait=off"
)

if [ "${DRY_RUN}" -eq 1 ]; then
    echo "=== Starship ARM64 Xen QEMU Launch Command (--dry-run) ==="
    if [ ! -f "${DOM0_IMAGE}" ]; then
        echo "[dry-run] Note: Dom0 image not yet provisioned at ${DOM0_IMAGE}"
    fi
    python3 -c 'import shlex, sys; print(shlex.join(sys.argv[1:]))' "${CMD[@]}"
    exit 0
fi

mkdir -p "${XEN_ROOT}"
check_stale_socket "${MON_SOCK}"
if [ -n "${SERIAL_LOG}" ]; then
    mkdir -p "$(dirname "${SERIAL_LOG}")"
fi

exec "${CMD[@]}"
