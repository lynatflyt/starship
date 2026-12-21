#!/usr/bin/env bash
# ==============================================================================
# Starship Main Compute Unit — ARM64 Xen Type-1 Dev Environment Provisioner
# ==============================================================================
# Builds a reproducible ARM64 Xen Type-1 Hypervisor development environment
# running on `qemu-system-aarch64 -machine virt,virtualization=on,gic-version=3`:
#   - Dom0 (`starship-xen-dom0.qcow2`): Minimal Alpine ARM64 control & VirtIO
#     backend domain with `xen`, `xen-hypervisor`, `xen-qemu`, GRUB2 EFI Xen
#     boot (`dom0_mem=512M,max:512M dom0_max_vcpus=1 dom0_vcpus_pin sched=null`),
#     and OpenRC service `starship-xen-domains`.
#   - DomU 1 (`starship-infotainment.img`): Alpine ARM64 Infotainment guest
#     (pinned cores 2-5, static 4096 MiB RAM, `board0` + `iphone_wan` + `adas0`).
#   - DomU 2 (`starship-adas-stub.img`): Minimal isolated Alpine ARM64 ADAS stub
#     (pinned cores 6-7, static 1024 MiB RAM, private `adas0` IPC ONLY, NO WAN)
#     running `adas-heartbeat.sh`.
# ==============================================================================
set -euo pipefail

cd "$(dirname "$0")/.."

MODE="provision"
PROFILE="full"

usage() {
    cat <<EOF
Usage: $0 [options]
  --check-deps           Verify required host tools and ARM64 UEFI firmware, then exit
  --dry-run              Validate configs, check host tools, print provisioning plan, and exit
  --profile <full|dev>   Memory preset:
                           full (default): 6144 MiB host (Dom0 512M, Info 4096M, ADAS 1024M)
                           dev:            3072 MiB host (Dom0 512M, Info 1536M, ADAS 512M)
  -h, --help             Show this help

Environment overrides:
  STARSHIP_XEN_ROOT              Output root (default: .protostar/xen)
  STARSHIP_XEN_FIRMWARE          Path to ARM64 UEFI firmware (AAVMF_CODE.fd / QEMU_EFI.fd)
  STARSHIP_ALPINE_ARM64_URL      Alpine aarch64 cloud/virt qcow2 URL
  STARSHIP_XEN_DOM0_DISK_SIZE    Dom0 disk size (default: 6G)
  STARSHIP_XEN_INFO_DISK_SIZE    Infotainment DomU disk size (default: 4G)
  STARSHIP_XEN_ADAS_DISK_SIZE    ADAS-stub DomU disk size (default: 1G)
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --check-deps)
            MODE="check-deps"
            shift
            ;;
        --dry-run)
            MODE="dry-run"
            shift
            ;;
        --profile)
            PROFILE="${2:?--profile requires full or dev}"
            case "${PROFILE}" in
                full|dev) ;;
                *)
                    echo "Unsupported profile: ${PROFILE} (expected full or dev)" >&2
                    exit 2
                    ;;
            esac
            shift 2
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

XEN_ROOT="${STARSHIP_XEN_ROOT:-.protostar/xen}"
CACHE_DIR="${XEN_ROOT}/cache"
IMAGES_DIR="${XEN_ROOT}/images"
SSH_KEY="${XEN_ROOT}/id_ed25519"
BASE_IMAGE="${CACHE_DIR}/alpine-3.24.4-aarch64-cloudinit-r0.qcow2"
BASE_IMAGE_URL="${STARSHIP_ALPINE_ARM64_URL:-https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/cloud/alpine-3.24.4-aarch64-cloudinit-r0.qcow2}"

DOM0_DISK="${IMAGES_DIR}/starship-xen-dom0.qcow2"
INFO_DISK="${IMAGES_DIR}/starship-infotainment.img"
ADAS_DISK="${IMAGES_DIR}/starship-adas-stub.img"
DOM0_DISK_SIZE="${STARSHIP_XEN_DOM0_DISK_SIZE:-6G}"
INFO_DISK_SIZE="${STARSHIP_XEN_INFO_DISK_SIZE:-4G}"
ADAS_DISK_SIZE="${STARSHIP_XEN_ADAS_DISK_SIZE:-1G}"

PROV_CPUS="${STARSHIP_XEN_PROV_CPUS:-4}"
PROV_MEMORY="${STARSHIP_XEN_PROV_MEMORY:-2048}"

if [ "${PROFILE}" = "full" ]; then
    HOST_MEMORY="${STARSHIP_XEN_HOST_MEMORY:-6144}"
    HOST_CPUS="${STARSHIP_XEN_HOST_CPUS:-8}"
else
    HOST_MEMORY="${STARSHIP_XEN_HOST_MEMORY:-3072}"
    HOST_CPUS="${STARSHIP_XEN_HOST_CPUS:-8}"
fi

find_arm64_firmware() {
    if [ -n "${STARSHIP_XEN_FIRMWARE:-}" ] && [ -r "${STARSHIP_XEN_FIRMWARE}" ]; then
        printf '%s\n' "${STARSHIP_XEN_FIRMWARE}"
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

check_deps() {
    local missing=0
    local cmd=""
    echo "Checking ARM64 Xen dev provisioning dependencies..."
    for cmd in qemu-system-aarch64 qemu-img curl ssh-keygen python3 tar; do
        if command -v "${cmd}" >/dev/null 2>&1; then
            printf '  [OK]   %-22s %s\n' "${cmd}" "$(command -v "${cmd}")"
        else
            printf '  [MISS] %-22s (required)\n' "${cmd}" >&2
            missing=1
        fi
    done

    local fw=""
    if fw="$(find_arm64_firmware)"; then
        printf '  [OK]   %-22s %s\n' "ARM64 UEFI firmware" "${fw}"
    else
        printf '  [MISS] %-22s (install qemu-efi-aarch64 / edk2-aarch64 or set STARSHIP_XEN_FIRMWARE)\n' "ARM64 UEFI firmware" >&2
        missing=1
    fi

    if qemu-system-aarch64 -machine help 2>/dev/null | grep -q '^virt '; then
        printf '  [OK]   %-22s %s\n' "QEMU machine" "virt (virtualization=on,gic-version=3)"
    else
        printf '  [MISS] %-22s QEMU virt machine unavailable\n' "QEMU machine" >&2
        missing=1
    fi

    return "${missing}"
}

if [ "${MODE}" = "check-deps" ]; then
    check_deps
    exit $?
fi

if [ "${MODE}" = "dry-run" ]; then
    echo "=== Starship ARM64 Xen Dev Provisioning Plan (--dry-run) ==="
    if ! check_deps; then
        echo "Warning: some host dependencies are missing for live provisioning (continuing dry-run plan)." >&2
    fi
    FW_PATH="$(find_arm64_firmware || echo "<AAVMF_CODE.fd>")"
    cat <<EOF

Profile:            ${PROFILE}
Output directory:   ${XEN_ROOT}
Base Alpine ARM64:  ${BASE_IMAGE_URL}
Target images:
  - Dom0 (Alpine + xen, xen-hypervisor, xen-qemu): ${DOM0_DISK} (${DOM0_DISK_SIZE})
  - DomU 1 (infotainment, cores 2-5, 4096 MiB):    ${INFO_DISK} (${INFO_DISK_SIZE})
  - DomU 2 (adas-stub,    cores 6-7, 1024 MiB):    ${ADAS_DISK} (${ADAS_DISK_SIZE})

Xen Hypervisor Boot Policy (from deploy/xen/xen-boot.cfg):
  dom0_mem=512M,max:512M dom0_max_vcpus=1 dom0_vcpus_pin sched=null
  xl.conf: autoballoon="off"

Staged Starship Xen Artifacts:
  - deploy/xen/dom0/xl.conf                   -> /etc/xen/xl.conf
  - deploy/xen/dom0/starship-xen-domains      -> /etc/init.d/starship-xen-domains
  - deploy/xen/dom0/starship-xen-domains.conf -> /etc/conf.d/starship-xen-domains
  - deploy/xen/domains/infotainment.cfg       -> /etc/xen/starship/infotainment.cfg
  - deploy/xen/domains/adas-stub.cfg          -> /etc/xen/starship/adas-stub.cfg
  - deploy/xen/adas-stub/adas-heartbeat.sh    -> DomU 2 /usr/local/bin/adas-heartbeat.sh
  - deploy/xen/adas-stub/starship-adas-stub   -> DomU 2 /etc/init.d/starship-adas-stub

Target Runtime QEMU Invocation:
  qemu-system-aarch64 \\
    -machine virt,virtualization=on,gic-version=3 \\
    -cpu cortex-a76 -smp ${HOST_CPUS} -m ${HOST_MEMORY} \\
    -bios ${FW_PATH} \\
    -drive file=${DOM0_DISK},format=qcow2,if=virtio \\
    -drive file=${INFO_DISK},format=raw,if=virtio,serial=starship-infotainment \\
    -drive file=${ADAS_DISK},format=raw,if=virtio,serial=starship-adas-stub

Dry-run complete (no files downloaded or modified).
EOF
    exit 0
fi

# Live provisioning mode
check_deps
FIRMWARE="$(find_arm64_firmware)"

mkdir -p "${CACHE_DIR}" "${IMAGES_DIR}"

if [ ! -f "${SSH_KEY}" ]; then
    echo "Generating Xen dev SSH keypair at ${SSH_KEY}..."
    ssh-keygen -t ed25519 -N "" -C "starship-xen-dev" -f "${SSH_KEY}" >/dev/null
    chmod 0600 "${SSH_KEY}"
fi

if [ ! -f "${BASE_IMAGE}" ]; then
    echo "Downloading Alpine ARM64 cloud image to ${BASE_IMAGE}..."
    curl -fL --progress-bar "${BASE_IMAGE_URL}" -o "${BASE_IMAGE}.part"
    mv -f "${BASE_IMAGE}.part" "${BASE_IMAGE}"
fi

WORK_DIR="$(mktemp -d)"
QEMU_PID=""
HTTP_PID=""
cleanup() {
    local status=$?
    trap - EXIT
    if [ -n "${QEMU_PID}" ] && kill -0 "${QEMU_PID}" 2>/dev/null; then
        kill -TERM "${QEMU_PID}" 2>/dev/null || true
        wait "${QEMU_PID}" 2>/dev/null || true
    fi
    if [ -n "${HTTP_PID}" ] && kill -0 "${HTTP_PID}" 2>/dev/null; then
        kill -TERM "${HTTP_PID}" 2>/dev/null || true
        wait "${HTTP_PID}" 2>/dev/null || true
    fi
    rm -rf "${WORK_DIR}" "${DOM0_DISK}.tmp" "${INFO_DISK}.tmp" "${ADAS_DISK}.tmp"
    exit "${status}"
}
trap cleanup EXIT INT TERM

SSH_PUBKEY="$(cat "${SSH_KEY}.pub")"

# Helper to boot an ARM64 Alpine cloud image with nocloud HTTP provisioner
run_arm64_provisioner() {
    local label="$1"
    local disk_tmp="$2"
    local disk_fmt="$3"
    local payload_tar="$4"
    local prov_script="$5"

    local pdir="${WORK_DIR}/${label}"
    mkdir -p "${pdir}"
    cp "${payload_tar}" "${pdir}/payload.tar.gz"
    cp "${prov_script}" "${pdir}/provision.sh"

    cat > "${pdir}/meta-data" <<EOF
instance-id: starship-xen-${label}-setup
local-hostname: starship-${label}
EOF

    python3 - "${pdir}" "${label}" "${SSH_PUBKEY}" <<'PY'
import base64, os, sys
pdir, label, pubkey = sys.argv[1], sys.argv[2], sys.argv[3]
with open(os.path.join(pdir, "provision.sh"), "rb") as f:
    script_b64 = base64.b64encode(f.read()).decode("ascii")
user_data = f"""#cloud-config
hostname: starship-{label}
ssh_authorized_keys:
  - {pubkey}
write_files:
  - path: /tmp/starship-provision.sh
    permissions: '0755'
    encoding: b64
    content: {script_b64}
runcmd:
  - [ /bin/sh, /tmp/starship-provision.sh, "http://10.0.2.2:__PORT__", "{label}" ]
"""
with open(os.path.join(pdir, "user-data.tmpl"), "w") as f:
    f.write(user_data)
PY

    local status_file="${pdir}/provision.status"
    local port_file="${pdir}/http.port"

    python3 - "${pdir}" "${port_file}" "${status_file}" <<'PY' &
import functools, http.server, os, sys
pdir, port_file, status_file = sys.argv[1], sys.argv[2], sys.argv[3]

class Handler(http.server.SimpleHTTPRequestHandler):
    def do_POST(self):
        if self.path == "/status":
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length).decode("utf-8", "replace").strip()
            with open(status_file, "w") as f:
                f.write(body)
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"ack\n")
        else:
            self.send_response(404)
            self.end_headers()
    def log_message(self, fmt, *args):
        pass

handler = functools.partial(Handler, directory=pdir)
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
port = httpd.server_address[1]
with open(os.path.join(pdir, "user-data.tmpl")) as f:
    ud = f.read().replace("__PORT__", str(port))
with open(os.path.join(pdir, "user-data"), "w") as f:
    f.write(ud)
with open(port_file, "w") as f:
    f.write(str(port))
httpd.serve_forever()
PY
    HTTP_PID=$!

    for _ in $(seq 1 50); do
        [ -s "${port_file}" ] && break
        sleep 0.1
    done
    local http_port
    http_port="$(cat "${port_file}")"

    echo "Provisioning ARM64 Alpine image '${label}' via QEMU (HTTP port ${http_port})..."
    qemu-system-aarch64 \
        -machine virt,virtualization=on,gic-version=3 \
        -cpu cortex-a76 \
        -smp "${PROV_CPUS}" \
        -m "${PROV_MEMORY}" \
        -bios "${FIRMWARE}" \
        -drive "file=${disk_tmp},format=${disk_fmt},if=virtio" \
        -netdev user,id=net0 \
        -device virtio-net-pci,netdev=net0 \
        -smbios "type=1,serial=ds=nocloud;s=http://10.0.2.2:${http_port}/" \
        -display none \
        -serial mon:stdio \
        -no-reboot &
    QEMU_PID=$!

    wait "${QEMU_PID}"
    QEMU_PID=""

    kill "${HTTP_PID}" 2>/dev/null || true
    wait "${HTTP_PID}" 2>/dev/null || true
    HTTP_PID=""

    if [ ! -f "${status_file}" ] || [ "$(cat "${status_file}")" != "ok" ]; then
        echo "ARM64 Alpine provisioning failed for '${label}'!" >&2
        exit 1
    fi
}

# ------------------------------------------------------------------------------
# 1. Stage & provision Dom0 (Alpine ARM64 + Xen Type-1 Hypervisor + toolstack)
# ------------------------------------------------------------------------------
DOM0_STAGE="${WORK_DIR}/stage-dom0"
mkdir -p \
    "${DOM0_STAGE}/etc/xen/starship" \
    "${DOM0_STAGE}/etc/init.d" \
    "${DOM0_STAGE}/etc/conf.d" \
    "${DOM0_STAGE}/etc/udev/rules.d" \
    "${DOM0_STAGE}/var/lib/xen/images" \
    "${DOM0_STAGE}/root/.ssh"

cp "deploy/xen/dom0/xl.conf" "${DOM0_STAGE}/etc/xen/xl.conf"
cp "deploy/xen/dom0/starship-xen-domains" "${DOM0_STAGE}/etc/init.d/starship-xen-domains"
cp "deploy/xen/dom0/starship-xen-domains.conf" "${DOM0_STAGE}/etc/conf.d/starship-xen-domains"
cp "deploy/xen/domains/infotainment.cfg" "${DOM0_STAGE}/etc/xen/starship/infotainment.cfg"
cp "deploy/xen/domains/adas-stub.cfg" "${DOM0_STAGE}/etc/xen/starship/adas-stub.cfg"
chmod 0755 "${DOM0_STAGE}/etc/init.d/starship-xen-domains"

# Map QEMU VirtIO backing disks to the static paths expected by xl domain configs
cat > "${DOM0_STAGE}/etc/udev/rules.d/90-starship-xen-disks.rules" <<'UDEV'
SUBSYSTEM=="block", ENV{ID_SERIAL}=="starship-infotainment", SYMLINK+="xen-infotainment", RUN+="/bin/ln -sf /dev/%k /var/lib/xen/images/starship-infotainment.img"
SUBSYSTEM=="block", ENV{ID_SERIAL}=="starship-adas-stub", SYMLINK+="xen-adas-stub", RUN+="/bin/ln -sf /dev/%k /var/lib/xen/images/starship-adas-stub.img"
UDEV

cp "${SSH_KEY}.pub" "${DOM0_STAGE}/root/.ssh/authorized_keys"
chmod 0700 "${DOM0_STAGE}/root/.ssh"
chmod 0600 "${DOM0_STAGE}/root/.ssh/authorized_keys"
tar -C "${DOM0_STAGE}" --owner=0 --group=0 -czf "${WORK_DIR}/dom0-payload.tar.gz" .

cat > "${WORK_DIR}/provision-dom0.sh" <<'EOF'
#!/bin/sh
set -eu
exec </dev/null >/dev/ttyAMA0 2>&1
set -x

HOST_URL="$1"
report_fail() {
    wget -qO- --post-data="fail" "${HOST_URL}/status" >/dev/null 2>&1 || true
    poweroff || true
}
trap report_fail EXIT

ALPINE_VER="$(cut -d. -f1,2 /etc/alpine-release)"
cat > /etc/apk/repositories <<REPO
https://dl-cdn.alpinelinux.org/alpine/v${ALPINE_VER}/main
https://dl-cdn.alpinelinux.org/alpine/v${ALPINE_VER}/community
REPO

apk update
apk add --no-cache \
    parted \
    e2fsprogs-extra \
    iproute2 \
    bridge-utils \
    eudev \
    udev-init-scripts \
    udev-init-scripts-openrc \
    openssh-server \
    openssh-server-common-openrc \
    linux-lts \
    grub-efi \
    xen \
    xen-hypervisor \
    xen-qemu

if [ -b /dev/vda3 ]; then
    printf 'Fix\n' | parted ---pretend-input-tty /dev/vda print >/dev/null 2>&1 || true
    parted -s /dev/vda resizepart 3 100% || true
    resize2fs /dev/vda3 || true
fi

wget -qO /tmp/payload.tar.gz "${HOST_URL}/payload.tar.gz"
tar -xzf /tmp/payload.tar.gz -C /
rm -f /tmp/payload.tar.gz

chmod 0700 /root/.ssh
chmod 0600 /root/.ssh/authorized_keys
sed -i 's/^root:[^:]*:/root:*:/' /etc/shadow

mkdir -p /etc/ssh/sshd_config.d
cat > /etc/ssh/sshd_config.d/99-starship-xen.conf <<'SSH'
PermitRootLogin prohibit-password
PubkeyAuthentication yes
SSH

cat > /etc/modules <<'MODS'
xen_blkback
xen_netback
xen_evtchn
xen_gntdev
xen_privcmd
bridge
virtio_blk
virtio_net
MODS

# Configure GRUB2 EFI entry booting Xen Type-1 with static partitioning
mkdir -p /boot/grub
XEN_BIN="/boot/xen.gz"
[ -f /boot/xen ] && XEN_BIN="/boot/xen"
cat > /boot/grub/grub.cfg <<GRUB
set timeout=0
set default=0

menuentry "Starship Main Unit — Xen Type-1 (Static Partitioning)" {
    xen_hypervisor ${XEN_BIN} dom0_mem=512M,max:512M dom0_max_vcpus=1 dom0_vcpus_pin sched=null console=dtuart sync_console
    xen_module     /boot/vmlinuz-lts console=hvc0 earlycon=xen root=LABEL=/ rootfstype=ext4 modules=ext4,virtio_blk,virtio_net,xen_blkback,xen_netback rootwait quiet
    xen_module     /boot/initramfs-lts
}
GRUB

rc-update add udev sysinit 2>/dev/null || true
rc-update add udev-trigger sysinit 2>/dev/null || true
rc-update add sshd default 2>/dev/null || true
rc-update add xenstored default 2>/dev/null || true
rc-update add xenconsoled default 2>/dev/null || true
rc-update add starship-xen-domains default 2>/dev/null || true

mkdir -p /etc/cloud
touch /etc/cloud/cloud-init.disabled

sync
trap - EXIT
wget -qO- --post-data="ok" "${HOST_URL}/status" >/dev/null 2>&1 || true
poweroff
EOF

cp "${BASE_IMAGE}" "${DOM0_DISK}.tmp"
qemu-img resize "${DOM0_DISK}.tmp" "${DOM0_DISK_SIZE}" >/dev/null
run_arm64_provisioner "dom0" "${DOM0_DISK}.tmp" "qcow2" "${WORK_DIR}/dom0-payload.tar.gz" "${WORK_DIR}/provision-dom0.sh"
mv -f "${DOM0_DISK}.tmp" "${DOM0_DISK}"

# ------------------------------------------------------------------------------
# 2. Stage & provision DomU 1 (`infotainment`) backing image
# ------------------------------------------------------------------------------
INFO_STAGE="${WORK_DIR}/stage-infotainment"
mkdir -p "${INFO_STAGE}/etc/init.d" "${INFO_STAGE}/etc/conf.d" "${INFO_STAGE}/root/.ssh"
cp "deploy/openrc/starship-board-net" "${INFO_STAGE}/etc/init.d/starship-board-net"
cp "deploy/openrc/starship-wan-net" "${INFO_STAGE}/etc/init.d/starship-wan-net"
chmod 0755 "${INFO_STAGE}/etc/init.d/"*
cat > "${INFO_STAGE}/etc/conf.d/starship-board-net" <<'EOF'
STARSHIP_BOARD_MAC="52:54:00:42:00:02"
STARSHIP_BOARD_CIDR="10.42.0.2/24"
EOF
cat > "${INFO_STAGE}/etc/conf.d/starship-wan-net" <<'EOF'
STARSHIP_MGMT_MAC="52:54:00:42:00:12"
STARSHIP_WAN_MAC="52:54:00:42:00:22"
EOF
cp "${SSH_KEY}.pub" "${INFO_STAGE}/root/.ssh/authorized_keys"
chmod 0700 "${INFO_STAGE}/root/.ssh"
chmod 0600 "${INFO_STAGE}/root/.ssh/authorized_keys"
tar -C "${INFO_STAGE}" --owner=0 --group=0 -czf "${WORK_DIR}/info-payload.tar.gz" .

cat > "${WORK_DIR}/provision-infotainment.sh" <<'EOF'
#!/bin/sh
set -eu
exec </dev/null >/dev/ttyAMA0 2>&1
HOST_URL="$1"
report_fail() {
    wget -qO- --post-data="fail" "${HOST_URL}/status" >/dev/null 2>&1 || true
    poweroff || true
}
trap report_fail EXIT

apk update
apk add --no-cache iproute2 openssh-server openssh-server-common-openrc
wget -qO /tmp/payload.tar.gz "${HOST_URL}/payload.tar.gz"
tar -xzf /tmp/payload.tar.gz -C /
rm -f /tmp/payload.tar.gz
rc-update add starship-board-net default 2>/dev/null || true
rc-update add sshd default 2>/dev/null || true
mkdir -p /etc/cloud
touch /etc/cloud/cloud-init.disabled
sync
trap - EXIT
wget -qO- --post-data="ok" "${HOST_URL}/status" >/dev/null 2>&1 || true
poweroff
EOF

qemu-img convert -f qcow2 -O raw "${BASE_IMAGE}" "${INFO_DISK}.tmp"
qemu-img resize -f raw "${INFO_DISK}.tmp" "${INFO_DISK_SIZE}" >/dev/null
run_arm64_provisioner "infotainment" "${INFO_DISK}.tmp" "raw" "${WORK_DIR}/info-payload.tar.gz" "${WORK_DIR}/provision-infotainment.sh"
mv -f "${INFO_DISK}.tmp" "${INFO_DISK}"

# ------------------------------------------------------------------------------
# 3. Stage & provision DomU 2 (`adas-stub`) isolated backing image (NO WAN)
# ------------------------------------------------------------------------------
ADAS_STAGE="${WORK_DIR}/stage-adas"
mkdir -p "${ADAS_STAGE}/usr/local/bin" "${ADAS_STAGE}/etc/init.d" "${ADAS_STAGE}/etc/conf.d" "${ADAS_STAGE}/root/.ssh"
cp "deploy/xen/adas-stub/adas-heartbeat.sh" "${ADAS_STAGE}/usr/local/bin/adas-heartbeat.sh"
cp "deploy/xen/adas-stub/starship-adas-stub" "${ADAS_STAGE}/etc/init.d/starship-adas-stub"
chmod 0755 "${ADAS_STAGE}/usr/local/bin/adas-heartbeat.sh" "${ADAS_STAGE}/etc/init.d/starship-adas-stub"
cat > "${ADAS_STAGE}/etc/conf.d/starship-adas-stub" <<'EOF'
ADAS_HEARTBEAT_INTERVAL_SEC="1"
ADAS_HEARTBEAT_IPC_HOST="10.43.0.254"
ADAS_HEARTBEAT_IPC_PORT="9450"
EOF
cp "${SSH_KEY}.pub" "${ADAS_STAGE}/root/.ssh/authorized_keys"
chmod 0700 "${ADAS_STAGE}/root/.ssh"
chmod 0600 "${ADAS_STAGE}/root/.ssh/authorized_keys"
tar -C "${ADAS_STAGE}" --owner=0 --group=0 -czf "${WORK_DIR}/adas-payload.tar.gz" .

cat > "${WORK_DIR}/provision-adas.sh" <<'EOF'
#!/bin/sh
set -eu
exec </dev/null >/dev/ttyAMA0 2>&1
HOST_URL="$1"
report_fail() {
    wget -qO- --post-data="fail" "${HOST_URL}/status" >/dev/null 2>&1 || true
    poweroff || true
}
trap report_fail EXIT

apk update
apk add --no-cache bash iproute2
wget -qO /tmp/payload.tar.gz "${HOST_URL}/payload.tar.gz"
tar -xzf /tmp/payload.tar.gz -C /
rm -f /tmp/payload.tar.gz

# Private IPC interface ONLY (no default route, no WAN)
cat > /etc/network/interfaces <<'IFACES'
auto lo
iface lo inet loopback

auto eth0
iface eth0 inet static
    address 10.43.0.1
    netmask 255.255.255.0
IFACES

# Preserve immutable read-only rootfs while backing volatile runtime paths
# (/var/log, /tmp, /run) with tmpfs so supervise-daemon & adas-heartbeat.sh
# can write telemetry continuously when adas-stub.cfg attaches the disk ro.
if [ -f /etc/fstab ]; then
    awk '!/^[[:space:]]*#/ && $2 == "/" && $4 !~ /(^|,)ro(,|$)/ { if ($4 ~ /(^|,)rw(,|$)/) sub(/(^|,)rw(,|$)/, ",ro,", $4); else $4 = $4 ",ro"; gsub(/^,|,$/, "", $4); gsub(/,,+/, ",", $4) } /^[[:space:]]*#/ || ($2 != "/var/log" && $2 != "/tmp" && $2 != "/run") { print }' /etc/fstab > /etc/fstab.tmp
    mv /etc/fstab.tmp /etc/fstab
fi
cat >> /etc/fstab <<'FSTAB'
tmpfs /var/log tmpfs rw,nosuid,nodev,noexec,mode=0755,size=32m 0 0
tmpfs /tmp tmpfs rw,nosuid,nodev,mode=1777,size=32m 0 0
tmpfs /run tmpfs rw,nosuid,nodev,mode=0755,size=16m 0 0
FSTAB

rc-update add localmount boot 2>/dev/null || true
rc-update add starship-adas-stub default 2>/dev/null || true
mkdir -p /etc/cloud
touch /etc/cloud/cloud-init.disabled
sync
trap - EXIT
wget -qO- --post-data="ok" "${HOST_URL}/status" >/dev/null 2>&1 || true
poweroff
EOF

qemu-img convert -f qcow2 -O raw "${BASE_IMAGE}" "${ADAS_DISK}.tmp"
qemu-img resize -f raw "${ADAS_DISK}.tmp" "${ADAS_DISK_SIZE}" >/dev/null
run_arm64_provisioner "adas-stub" "${ADAS_DISK}.tmp" "raw" "${WORK_DIR}/adas-payload.tar.gz" "${WORK_DIR}/provision-adas.sh"
mv -f "${ADAS_DISK}.tmp" "${ADAS_DISK}"

echo ""
echo "Provisioned Starship ARM64 Xen Main Unit images in ${IMAGES_DIR}:"
ls -lh "${DOM0_DISK}" "${INFO_DISK}" "${ADAS_DISK}"
echo "Launch with: ./scripts/run-xen.sh --connect-cluster"
