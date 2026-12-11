#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

PROFILE="${1:?Usage: $0 <cluster|infotainment>}"
case "${PROFILE}" in
    cluster|infotainment)
        ;;
    *)
        echo "Unsupported QEMU dev profile: ${PROFILE} (expected cluster or infotainment)" >&2
        exit 2
        ;;
esac

CARGO_PROFILE_MODE="${CARGO_PROFILE:-debug}"
CARGO_PROFILE_ARGS=()
case "${CARGO_PROFILE_MODE}" in
    debug)
        ;;
    release)
        CARGO_PROFILE_ARGS=(--release)
        ;;
    *)
        echo "Unsupported CARGO_PROFILE: ${CARGO_PROFILE_MODE} (expected debug or release)" >&2
        exit 2
        ;;
esac

for cmd in qemu-system-x86_64 qemu-img curl ssh-keygen clang lld python3; do
    if ! command -v "${cmd}" >/dev/null 2>&1; then
        echo "Missing required host tool: ${cmd}" >&2
        exit 1
    fi
done

QEMU_ROOT="${STARSHIP_QEMU_ROOT:-.protostar/qemu}"
CACHE_DIR="${QEMU_ROOT}/cache"
PROFILE_DIR="${QEMU_ROOT}/${PROFILE}"
BASE_IMAGE="${CACHE_DIR}/alpine-3.24.4-x86_64-cloudinit-r0.qcow2"
BASE_IMAGE_URL="${STARSHIP_ALPINE_CLOUD_URL:-https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/cloud/alpine-3.24.4-x86_64-cloudinit-r0.qcow2}"
BASE_IMAGE_SHA512="deaf133ef03ea58fc38abcfe11ec8847d97a7e4b30b9ec5d9df62b945eead7a59638464bd4a421caca6498fe8e4ee5d0c8e21d828c34ec529aecc88ab6f01364"
DISK_IMAGE="${PROFILE_DIR}/starship-${PROFILE}-dev.qcow2"
DISK_TMP="${DISK_IMAGE}.tmp"
DISK_SIZE="${STARSHIP_QEMU_DISK_SIZE:-4G}"
SSH_KEY="${QEMU_ROOT}/id_ed25519"
MEMORY="${STARSHIP_QEMU_MEMORY:-2048}"
CPUS="${STARSHIP_QEMU_CPUS:-2}"

mkdir -p "${CACHE_DIR}" "${PROFILE_DIR}"

if [ ! -f "${SSH_KEY}" ]; then
    echo "Generating QEMU dev SSH keypair at ${SSH_KEY}..."
    ssh-keygen -t ed25519 -N "" -C "starship-qemu-dev" -f "${SSH_KEY}" >/dev/null
    chmod 0600 "${SSH_KEY}"
fi

echo "Building Alpine musl binaries (${CARGO_PROFILE_MODE}) for ${PROFILE}..."
BIN_PKGS=(-p starship-compositor -p starship-placeholder -p starship-vehicled)
if [ "${PROFILE}" = "cluster" ]; then
    BIN_PKGS+=(-p starship-shell)
else
    BIN_PKGS+=(-p starship-api-examples -p starship-phoned)
fi
./scripts/build-alpine-musl.sh "${CARGO_PROFILE_ARGS[@]}" "${BIN_PKGS[@]}"
./scripts/build-alpine-musl.sh "${CARGO_PROFILE_ARGS[@]}" -p starshipd --features dev-reload

MUSL_BIN_DIR="${CARGO_TARGET_DIR:-target}/x86_64-unknown-linux-musl/${CARGO_PROFILE_MODE}"

if [ ! -f "${BASE_IMAGE}" ]; then
    echo "Downloading Alpine cloud image to ${BASE_IMAGE}..."
    curl -fL --progress-bar "${BASE_IMAGE_URL}" -o "${BASE_IMAGE}.part"
    if [ "${BASE_IMAGE_URL}" = "https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/cloud/alpine-3.24.4-x86_64-cloudinit-r0.qcow2" ]; then
        echo "${BASE_IMAGE_SHA512}  ${BASE_IMAGE}.part" | sha512sum -c -
    fi
    mv -f "${BASE_IMAGE}.part" "${BASE_IMAGE}"
fi

WORK_DIR="$(mktemp -d)"
QEMU_PID=""
cleanup() {
    local status=$?
    trap - EXIT
    if [ -n "${QEMU_PID}" ] && kill -0 "${QEMU_PID}" 2>/dev/null; then
        kill -TERM "${QEMU_PID}" 2>/dev/null || true
        wait "${QEMU_PID}" 2>/dev/null || true
    fi
    rm -rf "${WORK_DIR}" "${DISK_TMP}"
    exit "${status}"
}
trap cleanup EXIT INT TERM

STAGE="${WORK_DIR}/rootfs"
mkdir -p \
    "${STAGE}/usr/local/bin" \
    "${STAGE}/etc/init.d" \
    "${STAGE}/etc/conf.d" \
    "${STAGE}/etc/starship" \
    "${STAGE}/etc/udev/rules.d" \
    "${STAGE}/root/.ssh"

cp "${MUSL_BIN_DIR}/starshipd" "${STAGE}/usr/local/bin/starshipd"
cp "${MUSL_BIN_DIR}/starship-compositor" "${STAGE}/usr/local/bin/starship-compositor"
cp "${MUSL_BIN_DIR}/starship-placeholder" "${STAGE}/usr/local/bin/starship-placeholder"
cp "${MUSL_BIN_DIR}/starship-vehicled" "${STAGE}/usr/local/bin/starship-vehicled"
if [ "${PROFILE}" = "cluster" ]; then
    cp "${MUSL_BIN_DIR}/starship-shell" "${STAGE}/usr/local/bin/starship-shell"
    cp "config/qemu-cluster-vehicle-policy.json" "${STAGE}/etc/starship/vehicle-policy.json"
    cp "deploy/udev/99-starship-protostar.rules" "${STAGE}/etc/udev/rules.d/99-starship-protostar.rules"
else
    cp "${MUSL_BIN_DIR}/starship-api-examples" "${STAGE}/usr/local/bin/starship-api-examples"
    cp "${MUSL_BIN_DIR}/starship-example-widget" "${STAGE}/usr/local/bin/starship-example-widget"
    cp "${MUSL_BIN_DIR}/starship-phoned" "${STAGE}/usr/local/bin/starship-phoned"
    cp "deploy/openrc/starship-phoned" "${STAGE}/etc/init.d/starship-phoned"
    cp "deploy/openrc/starship-wan-net" "${STAGE}/etc/init.d/starship-wan-net"
    cp "deploy/openrc/starship-wan-watch" "${STAGE}/usr/local/bin/starship-wan-watch"
    cp "config/qemu-infotainment-vehicle-policy.json" "${STAGE}/etc/starship/vehicle-policy.json"
    mkdir -p "${STAGE}/etc/starship/apps/org.starship.examples"
    cp "crates/starship-api-examples/manifest.json" "${STAGE}/etc/starship/apps/org.starship.examples/manifest.json"
    chmod 0644 "${STAGE}/etc/starship/apps/org.starship.examples/manifest.json"
fi
chmod 0755 "${STAGE}/usr/local/bin/"*

cp "deploy/openrc/starship-board-net" "${STAGE}/etc/init.d/starship-board-net"
cp "deploy/openrc/starship-dev-overlay" "${STAGE}/etc/init.d/starship-dev-overlay"
cp "deploy/openrc/starship-vehicled" "${STAGE}/etc/init.d/starship-vehicled"
cp "deploy/openrc/starshipd" "${STAGE}/etc/init.d/starshipd"
chmod 0755 "${STAGE}/etc/init.d/"*

cat > "${STAGE}/etc/conf.d/seatd" <<'EOF'
command_args="-u starship-display -g starship-display"
EOF

if [ "${PROFILE}" = "cluster" ]; then
    cat > "${STAGE}/etc/conf.d/starship-board-net" <<'EOF'
STARSHIP_BOARD_MAC="52:54:00:42:00:01"
STARSHIP_BOARD_CIDR="10.42.0.1/24"
EOF
    cat > "${STAGE}/etc/conf.d/starship-vehicled" <<'EOF'
STARSHIP_PROFILE="cluster"
STARSHIP_VEHICLED_USER="starship-cluster-vehicled"
STARSHIP_VEHICLE_LOCAL_SOCKET="/run/starship-vehicle/vehicle.sock"
STARSHIP_VEHICLE_POLICY="/etc/starship/vehicle-policy.json"
STARSHIP_VEHICLE_BOARD_SOCKET="tcp://10.42.0.1:9402"
STARSHIP_PROTOSTAR_DEVICE="/dev/ttyUSB0"
EOF
    cat > "${STAGE}/etc/conf.d/starshipd" <<'EOF'
STARSHIP_PROFILE="cluster"
STARSHIP_DISPLAY_FLAG="--drm"
STARSHIP_VEHICLE_LOCAL_SOCKET="/run/starship-vehicle/vehicle.sock"
STARSHIP_VEHICLE_OPENRC_SERVICE="starship-vehicled"
STARSHIP_WIDGET_BOARD_SOCKET="tcp://10.42.0.1:9401"
export MESA_LOADER_DRIVER_OVERRIDE="zink"
export GALLIUM_DRIVER="zink"
EOF
else
    cat > "${STAGE}/etc/conf.d/starship-board-net" <<'EOF'
STARSHIP_BOARD_MAC="52:54:00:42:00:02"
STARSHIP_BOARD_CIDR="10.42.0.2/24"
EOF
    cat > "${STAGE}/etc/conf.d/starship-vehicled" <<'EOF'
STARSHIP_PROFILE="infotainment"
STARSHIP_VEHICLED_USER="starship-infotainment-vehicled"
STARSHIP_VEHICLE_LOCAL_SOCKET="/run/starship-vehicle/vehicle.sock"
STARSHIP_VEHICLE_POLICY="/etc/starship/vehicle-policy.json"
STARSHIP_VEHICLE_BOARD_SOCKET="tcp://10.42.0.1:9402"
EOF
    cat > "${STAGE}/etc/conf.d/starship-wan-net" <<'EOF'
STARSHIP_MGMT_MAC="52:54:00:42:00:12"
STARSHIP_WAN_MAC="52:54:00:42:00:22"
EOF
    cat > "${STAGE}/etc/conf.d/starship-phoned" <<'EOF'
STARSHIP_PHONED_USER="starship-phoned"
STARSHIP_PHONE_LOCAL_SOCKET="/run/starship-phone/phone.sock"
STARSHIP_LOCATION_LOCAL_SOCKET="/run/starship-phone/location.sock"
STARSHIP_MAPS_APP_ID="org.starship.maps"
STARSHIP_GNSS_DEVICE="/dev/ttyACM0"
USBMUXD_SOCKET_ADDRESS="/var/run/usbmuxd"
STARSHIP_TETHER_MAC="52:54:00:42:00:22"
EOF
    cat > "${STAGE}/etc/conf.d/starshipd" <<'EOF'
STARSHIP_PROFILE="infotainment"
STARSHIP_DISPLAY_FLAG="--drm"
STARSHIP_VEHICLE_LOCAL_SOCKET="/run/starship-vehicle/vehicle.sock"
STARSHIP_PHONE_LOCAL_SOCKET="/run/starship-phone/phone.sock"
STARSHIP_LOCATION_LOCAL_SOCKET="/run/starship-phone/location.sock"
STARSHIP_WIDGET_BOARD_SOCKET="tcp://10.42.0.1:9401"
export MESA_LOADER_DRIVER_OVERRIDE="zink"
export GALLIUM_DRIVER="zink"
EOF
fi

cp "${SSH_KEY}.pub" "${STAGE}/root/.ssh/authorized_keys"
chmod 0700 "${STAGE}/root/.ssh"
chmod 0600 "${STAGE}/root/.ssh/authorized_keys"

tar -C "${STAGE}" --owner=0 --group=0 -czf "${WORK_DIR}/payload.tar.gz" .

cp "${BASE_IMAGE}" "${DISK_TMP}"
qemu-img resize "${DISK_TMP}" "${DISK_SIZE}" >/dev/null

SSH_PUBKEY="$(cat "${SSH_KEY}.pub")"

cat > "${WORK_DIR}/meta-data" <<EOF
instance-id: starship-${PROFILE}-setup
local-hostname: starship-${PROFILE}
EOF

cat > "${WORK_DIR}/provision.sh" <<'EOF'
#!/bin/sh
set -eu

exec </dev/null >/dev/ttyS0 2>&1
set -x

HOST_URL="$1"
PROFILE="$2"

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
apk add --no-cache parted e2fsprogs-extra

if [ -b /dev/vda3 ]; then
    printf 'Fix\n' | parted ---pretend-input-tty /dev/vda print >/dev/null 2>&1 || true
    parted -s /dev/vda resizepart 3 100% || true
    resize2fs /dev/vda3 || true
fi
df -h

apk add --no-cache \
    eudev \
    udev-init-scripts \
    udev-init-scripts-openrc \
    seatd \
    seatd-openrc \
    weston \
    weston-backend-drm \
    weston-backend-headless \
    mesa-dri-gallium \
    mesa-egl \
    mesa-vulkan-virtio \
    vulkan-loader \
    wayland-libs-egl \
    wayland-libs-client \
    libxkbcommon \
    libstdc++ \
    qt6-qtbase \
    qt6-qtbase-wayland \
    qt6-qtdeclarative \
    qt6-qtwayland \
    font-dejavu \
    fontconfig \
    openssh-server \
    openssh-server-common-openrc \
    rsync

if ! modinfo virtio_gpu >/dev/null 2>&1 || ! modinfo ftdi_sio >/dev/null 2>&1; then
    apk add --no-cache linux-firmware-none linux-lts
    for cfg in /boot/limine.conf /boot/limine/limine.conf /boot/EFI/limine/limine.conf; do
        if [ -f "${cfg}" ]; then
            sed -i 's/vmlinuz-virt/vmlinuz-lts/g; s/initramfs-virt/initramfs-lts/g' "${cfg}"
        fi
    done
    apk del linux-virt || true
fi

# Trim initramfs to QEMU storage + ext4 only (drops cloud NIC, RAID, Hyper-V, generic KMS).
if [ -f /etc/mkinitfs/mkinitfs.conf ]; then
    cat > /etc/mkinitfs/mkinitfs.conf <<'MKINITFS'
features="base ext4 virtio"
MKINITFS
    KVER="$(ls -1 /lib/modules | head -n 1 || true)"
    if [ -n "${KVER}" ]; then
        for img in /boot/initramfs-*; do
            if [ -f "${img}" ]; then
                mkinitfs -c /etc/mkinitfs/mkinitfs.conf -o "${img}" "${KVER}"
            fi
        done
    fi
fi

# Remove bootloader wait and cloud-init kernel command-line bloat.
for cfg in /boot/limine.conf /boot/limine/limine.conf /boot/EFI/limine/limine.conf; do
    if [ -f "${cfg}" ]; then
        sed -i 's/^timeout:.*/timeout: 0/' "${cfg}"
        sed -i 's|^\([[:space:]]*cmdline:\).*|\1 root=LABEL=/ rootfstype=ext4 modules=ext4,virtio_blk quiet console=ttyS0,115200n8 console=tty0|' "${cfg}"
    fi
done
ls -lh /boot

ensure_group() {
    local gid="$1" name="$2"
    if ! grep -q ":${gid}:" /etc/group; then
        addgroup -g "${gid}" "${name}"
    fi
}

ensure_user() {
    local uid="$1" gid="$2" name="$3" group="$4"
    ensure_group "${gid}" "${group}"
    if ! grep -q ":${uid}:" /etc/passwd; then
        adduser -D -H -s /sbin/nologin -u "${uid}" -G "${group}" "${name}"
    fi
}

ensure_group 10006 starship-vehicle-clients
ensure_user 10001 10001 starship-userland starship-userland
ensure_user 10002 10002 starship-cluster-vehicled starship-cluster-vehicled
ensure_user 10003 10003 starship-cluster-ui starship-cluster-ui
ensure_user 10004 10004 starship-display starship-display
ensure_user 10005 10005 starship-infotainment-vehicled starship-infotainment-vehicled
ensure_user 10007 10007 starship-infotainment-ui starship-infotainment-ui
ensure_group 10009 starship-phone-clients
ensure_user 10008 10008 starship-phoned starship-phoned
addgroup starship-phoned starship-phone-clients 2>/dev/null || true
addgroup starship-cluster-vehicled starship-vehicle-clients 2>/dev/null || true
addgroup starship-cluster-ui starship-vehicle-clients 2>/dev/null || true
addgroup starship-infotainment-vehicled starship-vehicle-clients 2>/dev/null || true
addgroup starship-infotainment-ui starship-vehicle-clients 2>/dev/null || true

wget -qO /tmp/payload.tar.gz "${HOST_URL}/payload.tar.gz"
tar -xzf /tmp/payload.tar.gz -C /
rm -f /tmp/payload.tar.gz
chmod 0700 /root/.ssh
chmod 0600 /root/.ssh/authorized_keys
sed -i 's/^root:[^:]*:/root:*:/' /etc/shadow

mkdir -p /etc/ssh/sshd_config.d
cat > /etc/ssh/sshd_config.d/99-starship-dev.conf <<'SSH'
PermitRootLogin prohibit-password
PubkeyAuthentication yes
SSH
rm -f /etc/ssh/sshd_config.d/90-starship-board-link.conf
if [ -f /etc/ssh/sshd_config ] && ! grep -q '^Include /etc/ssh/sshd_config.d' /etc/ssh/sshd_config; then
    sed -i '1i Include /etc/ssh/sshd_config.d/*.conf' /etc/ssh/sshd_config
fi

# Load only the modules Starship needs during early boot (before default runlevel).
cat > /etc/modules <<'MODS'
virtio_gpu
virtio_net
ftdi_sio
overlay
MODS

# Parallelize OpenRC startup and strip cloud/unused services from sysinit/boot/default.
if [ -f /etc/rc.conf ]; then
    if grep -q '^#*rc_parallel=' /etc/rc.conf; then
        sed -i 's/^#*rc_parallel=.*/rc_parallel="YES"/' /etc/rc.conf
    else
        printf '\nrc_parallel="YES"\n' >> /etc/rc.conf
    fi
fi

sed -i 's/-g seat //' /etc/init.d/seatd || true
rc-update add udev sysinit
rc-update add udev-trigger sysinit
rc-update del udev-settle sysinit 2>/dev/null || true
rc-update del mdev sysinit 2>/dev/null || true
rc-update del hwdrivers sysinit 2>/dev/null || true

rc-update del cloud-init-local boot 2>/dev/null || true
rc-update del cloud-getty boot 2>/dev/null || true
rc-update del acpid boot 2>/dev/null || true
rc-update del swap boot 2>/dev/null || true

# Never block boot->default UI bring-up waiting for DHCP: keep loopback in boot,
# move networking to parallel default, and let starship-wan-net manage infotainment NICs asynchronously.
rc-update add loopback boot 2>/dev/null || true
rc-update del networking boot 2>/dev/null || true
rc-update add networking default 2>/dev/null || true
if [ "${PROFILE}" = "infotainment" ]; then
    cat > /etc/network/interfaces <<'IFACES'
auto lo
iface lo inet loopback
IFACES
elif [ -f /etc/network/interfaces ] && grep -q "iface eth0 inet dhcp" /etc/network/interfaces && ! grep -q "udhcpc_opts" /etc/network/interfaces; then
    sed -i "/iface eth0 inet dhcp/a\    udhcpc_opts -b -t 2 -T 1" /etc/network/interfaces
fi

rc-update add seatd default
rc-update add sshd default
rc-update add starship-board-net default
rc-update add starship-dev-overlay default
rc-update add starship-vehicled default
if [ "${PROFILE}" = "infotainment" ]; then
    rc-update add starship-wan-net default
    rc-update add starship-phoned default
fi
rc-update add starshipd default

for svc in cloud-init-hotplugd cloud-init cloud-config cloud-final chronyd local; do
    rc-update del "${svc}" default 2>/dev/null || true
done
mkdir -p /etc/cloud
touch /etc/cloud/cloud-init.disabled
rm -f /etc/local.d/10-starship-modules.start

# Pre-build system fontconfig cache to avoid scanning fonts on every cold boot.
fc-cache -f || true

df -h
sync
trap - EXIT
wget -qO- --post-data="ok" "${HOST_URL}/status" >/dev/null 2>&1 || true
poweroff
EOF

python3 - "${WORK_DIR}" "${PROFILE}" "${SSH_PUBKEY}" <<'PY'
import base64, os, sys
work_dir, profile, pubkey = sys.argv[1], sys.argv[2], sys.argv[3]
with open(os.path.join(work_dir, "provision.sh"), "rb") as f:
    script_b64 = base64.b64encode(f.read()).decode("ascii")
user_data = f"""#cloud-config
hostname: starship-{profile}
ssh_authorized_keys:
  - {pubkey}
write_files:
  - path: /tmp/starship-provision.sh
    permissions: '0755'
    encoding: b64
    content: {script_b64}
runcmd:
  - [ /bin/sh, /tmp/starship-provision.sh, "http://10.0.2.2:__PORT__", "{profile}" ]
"""
with open(os.path.join(work_dir, "user-data.tmpl"), "w") as f:
    f.write(user_data)
PY

STATUS_FILE="${WORK_DIR}/provision.status"
PORT_FILE="${WORK_DIR}/http.port"

python3 - "${WORK_DIR}" "${PORT_FILE}" "${STATUS_FILE}" <<'PY' &
import functools, http.server, os, sys

work_dir, port_file, status_file = sys.argv[1], sys.argv[2], sys.argv[3]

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

handler = functools.partial(Handler, directory=work_dir)
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
port = httpd.server_address[1]
with open(os.path.join(work_dir, "user-data.tmpl")) as f:
    ud = f.read().replace("__PORT__", str(port))
with open(os.path.join(work_dir, "user-data"), "w") as f:
    f.write(ud)
with open(port_file, "w") as f:
    f.write(str(port))
httpd.serve_forever()
PY
HTTP_PID=$!
trap 'kill "${HTTP_PID}" 2>/dev/null || true; cleanup' EXIT INT TERM

for _ in $(seq 1 50); do
    if [ -s "${PORT_FILE}" ]; then
        break
    fi
    sleep 0.1
done
HTTP_PORT="$(cat "${PORT_FILE}")"

ACCEL_ARGS=()
if [ "${STARSHIP_QEMU_ACCEL:-auto}" != "tcg" ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
    ACCEL_ARGS=(-enable-kvm -cpu host)
else
    ACCEL_ARGS=(-cpu max)
fi

echo "Provisioning Alpine ${PROFILE} VM via QEMU (port ${HTTP_PORT})..."
qemu-system-x86_64 \
    "${ACCEL_ARGS[@]}" \
    -m "${MEMORY}" \
    -smp "${CPUS}" \
    -drive "file=${DISK_TMP},format=qcow2,if=virtio" \
    -netdev user,id=net0 \
    -device virtio-net-pci,netdev=net0 \
    -smbios "type=1,serial=ds=nocloud;s=http://10.0.2.2:${HTTP_PORT}/" \
    -display none \
    -serial mon:stdio \
    -no-reboot &
QEMU_PID=$!

wait "${QEMU_PID}"
QEMU_PID=""

kill "${HTTP_PID}" 2>/dev/null || true
wait "${HTTP_PID}" 2>/dev/null || true

if [ ! -f "${STATUS_FILE}" ] || [ "$(cat "${STATUS_FILE}")" != "ok" ]; then
    echo "Alpine ${PROFILE} provisioning failed!" >&2
    exit 1
fi

mv -f "${DISK_TMP}" "${DISK_IMAGE}"
echo "Provisioned ${DISK_IMAGE}"
