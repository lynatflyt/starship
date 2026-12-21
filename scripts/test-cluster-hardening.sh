#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

PASS_COUNT=0
FAIL_COUNT=0

pass() {
    PASS_COUNT=$((PASS_COUNT + 1))
    printf '  [PASS] %s\n' "$1"
}

fail() {
    FAIL_COUNT=$((FAIL_COUNT + 1))
    printf '  [FAIL] %s\n' "$1" >&2
}

assert_grep() {
    local pattern="$1" file="$2" desc="$3"
    if grep -Eq -- "${pattern}" "${file}"; then
        pass "${desc}"
    else
        fail "${desc} (pattern '${pattern}' not found in ${file})"
    fi
}

assert_not_exists() {
    local target="$1" desc="$2"
    if [ ! -e "${target}" ] && [ ! -L "${target}" ]; then
        pass "${desc}"
    else
        fail "${desc} (${target} still exists)"
    fi
}

assert_exists() {
    local target="$1" desc="$2"
    if [ -e "${target}" ] || [ -L "${target}" ]; then
        pass "${desc}"
    else
        fail "${desc} (${target} missing)"
    fi
}

WORK_DIR="$(mktemp -d)"
MOCK_PIDS=()
cleanup() {
    local p
    for p in "${MOCK_PIDS[@]:-}"; do
        if [ -n "${p}" ]; then
            kill -CONT "${p}" 2>/dev/null || true
            kill -KILL "${p}" 2>/dev/null || true
        fi
    done
    rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

echo "=== Starship Phase 5: Automotive Cluster Hardening Verification ==="

# ---------------------------------------------------------------------------
# 1. Shell & OpenRC Script Syntax Checks
# ---------------------------------------------------------------------------
echo ""
echo "[Check 1] Shell & OpenRC syntax checks..."
for script in \
    "${REPO_ROOT}/scripts/build-cluster-ro.sh" \
    "${REPO_ROOT}/scripts/test-cluster-hardening.sh" \
    "${REPO_ROOT}/deploy/cluster-hardened/openrc/starship-watchdog"; do
    if bash -n "${script}"; then
        pass "bash -n ${script#"${REPO_ROOT}/"}"
    else
        fail "bash -n ${script#"${REPO_ROOT}/"}"
    fi
done

# ---------------------------------------------------------------------------
# 2. Hardened fstab.ro Invariants
# ---------------------------------------------------------------------------
echo ""
echo "[Check 2] Validating deploy/cluster-hardened/fstab.ro..."
FSTAB="${REPO_ROOT}/deploy/cluster-hardened/fstab.ro"
assert_grep '^/dev/root[[:space:]]+/[[:space:]]+auto[[:space:]]+ro,noatime' "${FSTAB}" "root mounted ro,noatime"
for mp in /tmp /run /var/log /var/tmp /dev/shm; do
    assert_grep "^tmpfs[[:space:]]+${mp}[[:space:]]+tmpfs[[:space:]]+.*nosuid.*nodev.*noexec" "${FSTAB}" "${mp} tmpfs mounted nosuid,nodev,noexec"
done
if grep -Ev '^[[:space:]]*(#|$)' "${FSTAB}" | grep -Eq '[[:space:]]swap[[:space:]]'; then
    fail "fstab.ro must not contain any swap partition"
else
    pass "fstab.ro contains zero swap entries"
fi

# ---------------------------------------------------------------------------
# 3. Kernel Hardening sysctl-cluster.conf Invariants
# ---------------------------------------------------------------------------
echo ""
echo "[Check 3] Validating deploy/cluster-hardened/sysctl-cluster.conf..."
SYSCTL="${REPO_ROOT}/deploy/cluster-hardened/sysctl-cluster.conf"
assert_grep '^net\.ipv4\.ip_forward[[:space:]]*=[[:space:]]*0$' "${SYSCTL}" "IPv4 forwarding disabled"
assert_grep '^net\.ipv6\.conf\.all\.disable_ipv6[[:space:]]*=[[:space:]]*1$' "${SYSCTL}" "IPv6 disabled on cluster"
assert_grep '^kernel\.panic[[:space:]]*=[[:space:]]*[1-9]' "${SYSCTL}" "automatic panic reboot configured"
assert_grep '^kernel\.panic_on_oops[[:space:]]*=[[:space:]]*1$' "${SYSCTL}" "panic_on_oops enabled"
assert_grep '^kernel\.dmesg_restrict[[:space:]]*=[[:space:]]*1$' "${SYSCTL}" "dmesg_restrict enabled"
assert_grep '^kernel\.kptr_restrict[[:space:]]*=[[:space:]]*2$' "${SYSCTL}" "kptr_restrict=2 enabled"
assert_grep '^kernel\.sysrq[[:space:]]*=[[:space:]]*0$' "${SYSCTL}" "SysRq disabled"
assert_grep '^kernel\.yama\.ptrace_scope[[:space:]]*=[[:space:]]*[23]$' "${SYSCTL}" "YAMA ptrace restricted"

# ---------------------------------------------------------------------------
# 4. Stripped ARM64 Kernel Config Fragment Invariants
# ---------------------------------------------------------------------------
echo ""
echo "[Check 4] Validating deploy/cluster-hardened/kernel/cluster-arm64.cfg..."
KCFG="${REPO_ROOT}/deploy/cluster-hardened/kernel/cluster-arm64.cfg"
for opt in \
    CONFIG_PREEMPT=y \
    CONFIG_EROFS_FS=y \
    CONFIG_SQUASHFS=y \
    CONFIG_OVERLAY_FS=y \
    CONFIG_DM_VERITY=y \
    CONFIG_DRM_PANFROST=y \
    CONFIG_USB_SERIAL_FTDI_SIO=y \
    CONFIG_WATCHDOG=y \
    CONFIG_WATCHDOG_NOWAYOUT=y \
    CONFIG_SECCOMP_FILTER=y; do
    assert_grep "^${opt}$" "${KCFG}" "kernel built-in ${opt}"
done
for disabled in \
    CONFIG_WLAN \
    CONFIG_BT \
    CONFIG_SOUND \
    CONFIG_NFS_FS \
    CONFIG_DEBUG_FS \
    CONFIG_SWAP \
    CONFIG_HIBERNATION; do
    assert_grep "^# ${disabled} is not set$" "${KCFG}" "kernel bloat disabled: ${disabled}"
done

# ---------------------------------------------------------------------------
# 5. OpenRC Hardware Watchdog Invariants
# ---------------------------------------------------------------------------
echo ""
echo "[Check 5] Validating deploy/cluster-hardened/openrc/starship-watchdog..."
WDOG="${REPO_ROOT}/deploy/cluster-hardened/openrc/starship-watchdog"
assert_grep '/dev/watchdog' "${WDOG}" "watchdog targets /dev/watchdog"
assert_grep 'starship-vehicled' "${WDOG}" "watchdog health-checks starship-vehicled"
assert_grep 'starshipd' "${WDOG}" "watchdog health-checks starshipd"
assert_grep 'vehicle\.sock' "${WDOG}" "watchdog verifies /run/starship-vehicle/vehicle.sock"
assert_grep 'get_state' "${WDOG}" "watchdog probes starship-vehicled with bounded get_state IPC"
assert_grep 'cluster-widget-state\.sock' "${WDOG}" "watchdog probes starshipd via cluster-widget-state.sock"
assert_grep 'STARSHIP_WATCHDOG_PROBE_TIMEOUT' "${WDOG}" "watchdog enforces bounded probe timeout"

# ---------------------------------------------------------------------------
# 6. Yocto meta-starship Layer & Recipe Syntax / Invariants
# ---------------------------------------------------------------------------
echo ""
echo "[Check 6] Validating deploy/yocto/meta-starship/ BitBake metadata & recipes..."
YOCTO_DIR="${REPO_ROOT}/deploy/yocto/meta-starship"
LAYER_CONF="${YOCTO_DIR}/conf/layer.conf"
CLUSTER_BB="${YOCTO_DIR}/recipes-starship/starship-cluster/starship-cluster_0.1.0.bb"
IMAGE_BB="${YOCTO_DIR}/recipes-core/images/starship-cluster-image.bb"
YOCTO_README="${YOCTO_DIR}/README.md"

assert_exists "${LAYER_CONF}" "meta-starship conf/layer.conf exists"
assert_exists "${CLUSTER_BB}" "starship-cluster_0.1.0.bb exists"
assert_exists "${IMAGE_BB}" "starship-cluster-image.bb exists"
assert_exists "${YOCTO_README}" "meta-starship README.md exists"

assert_grep 'BBFILE_COLLECTIONS \+= "meta-starship"' "${LAYER_CONF}" "layer.conf registers meta-starship collection"
assert_grep 'LAYERSERIES_COMPAT_meta-starship = ".*scarthgap.*"' "${LAYER_CONF}" "layer.conf supports scarthgap"
assert_grep 'LAYERSERIES_COMPAT_meta-starship = ".*walnascar.*"' "${LAYER_CONF}" "layer.conf supports walnascar"

assert_grep '^inherit cargo' "${CLUSTER_BB}" "starship-cluster recipe inherits cargo"
assert_grep 'useradd' "${CLUSTER_BB}" "starship-cluster recipe inherits useradd"
assert_grep '--release' "${CLUSTER_BB}" "starship-cluster recipe builds in --release"
for bin in starship-vehicled starshipd starship-compositor starship-shell; do
    assert_grep "${bin}" "${CLUSTER_BB}" "starship-cluster recipe includes ${bin}"
done
for id in 10001 10002 10003 10004 10005 10006; do
    assert_grep "${id}" "${CLUSTER_BB}" "starship-cluster recipe defines UID/GID ${id}"
done
assert_grep '99-starship-protostar\.rules' "${CLUSTER_BB}" "starship-cluster recipe installs ProtoStar udev rule"
assert_grep 'cluster-vehicle-policy\.json' "${CLUSTER_BB}" "starship-cluster recipe installs cluster vehicle policy"

assert_grep '^inherit core-image' "${IMAGE_BB}" "starship-cluster-image inherits core-image"
assert_grep '^IMAGE_FEATURES = "read-only-rootfs"' "${IMAGE_BB}" "image enforces read-only-rootfs without SSH/package-management"
assert_grep '^IMAGE_FSTYPES = "erofs squashfs-xz"' "${IMAGE_BB}" "image outputs erofs and squashfs-xz"
for pkg in starship-cluster weston mesa qtbase qtdeclarative watchdog; do
    assert_grep "${pkg}" "${IMAGE_BB}" "starship-cluster-image includes ${pkg}"
done
if grep -Eq 'IMAGE_FEATURES.*(ssh-server|package-management|debug-tweaks)' "${IMAGE_BB}"; then
    fail "starship-cluster-image must not enable SSH, package-management, or debug-tweaks"
else
    pass "starship-cluster-image excludes SSH, package-management, and debug-tweaks"
fi

# Validate BitBake quoting & LIC_FILES_CHKSUM accuracy via python3
python3 - "${REPO_ROOT}" "${LAYER_CONF}" "${CLUSTER_BB}" "${IMAGE_BB}" <<'PY'
import hashlib, re, sys

repo_root, layer_conf, cluster_bb, image_bb = sys.argv[1:5]

# Verify balanced quotes on assignment lines in .conf/.bb files
for path in (layer_conf, cluster_bb, image_bb):
    with open(path, "r", encoding="utf-8") as f:
        text = f.read()
    # Join backslash-continued lines
    joined = re.sub(r"\\\n", " ", text)
    for lineno, line in enumerate(joined.splitlines(), 1):
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        # Only check top-level BitBake variable assignments (skip shell function bodies)
        if re.match(r"^[A-Z0-9_:${}.-]+\s*(\?=|\?\?=|:=|\+=|=\+|\.=|=\.|=)\s*\"", s):
            if s.count('"') % 2 != 0:
                raise SystemExit(f"Unbalanced quotes in {path} (joined line {lineno}): {s}")

# Verify Cargo.toml LIC_FILES_CHKSUM matches actual lines 18..22 of Cargo.toml
with open(cluster_bb, "r", encoding="utf-8") as f:
    bb_text = f.read()
m = re.search(r"file://Cargo\.toml;beginline=(\d+);endline=(\d+);md5=([0-9a-f]{32})", bb_text)
if not m:
    raise SystemExit("LIC_FILES_CHKSUM pattern not found in starship-cluster_0.1.0.bb")
start, end, expected_md5 = int(m.group(1)), int(m.group(2)), m.group(3)
with open(f"{repo_root}/Cargo.toml", "rb") as f:
    lines = f.readlines()
actual_md5 = hashlib.md5(b"".join(lines[start - 1 : end])).hexdigest()
if actual_md5 != expected_md5:
    raise SystemExit(f"Cargo.toml LIC_FILES_CHKSUM mismatch: expected {expected_md5}, actual {actual_md5}")
PY
pass "BitBake syntax, quoting, and Cargo.toml LIC_FILES_CHKSUM verified"

# ---------------------------------------------------------------------------
# 7. Mock Rootfs End-to-End Hardening & Strip Test (Positive + Negative Cases)
# ---------------------------------------------------------------------------
echo ""
echo "[Check 7] Running mock staged rootfs hardening test via build-cluster-ro.sh..."

create_mock_rootfs() {
    local root="$1"
    rm -rf "${root}"
    mkdir -p \
        "${root}/usr/local/bin" \
        "${root}/usr/sbin" \
        "${root}/usr/bin" \
        "${root}/etc/init.d" \
        "${root}/etc/conf.d" \
        "${root}/etc/runlevels/default" \
        "${root}/etc/ssh" \
        "${root}/etc/starship" \
        "${root}/etc/udev/rules.d" \
        "${root}/etc/cloud" \
        "${root}/root/.ssh" \
        "${root}/var/lib/starship"

    # Populate mock production cluster binaries (clean, no dev-reload marker)
    for b in starship-vehicled starshipd starship-compositor starship-shell starship-placeholder; do
        printf '#!/bin/sh\n# mock release binary %s\n' "${b}" > "${root}/usr/local/bin/${b}"
        chmod 0755 "${root}/usr/local/bin/${b}"
    done

    # Inject forbidden dev / SSH / infotainment artifacts that MUST be stripped
    printf 'mock sshd\n' > "${root}/usr/sbin/sshd"
    printf 'mock ssh\n' > "${root}/usr/bin/ssh"
    printf 'mock rsync\n' > "${root}/usr/bin/rsync"
    printf 'PermitRootLogin yes\n' > "${root}/etc/ssh/sshd_config"
    printf 'ssh-ed25519 AAAA mock\n' > "${root}/root/.ssh/authorized_keys"
    printf 'mock dev marker\n' > "${root}/etc/starship/dev-reload"
    printf 'mock phoned\n' > "${root}/usr/local/bin/starship-phoned"
    printf 'mock cloud\n' > "${root}/etc/cloud/cloud.cfg"
    printf 'nameserver 8.8.8.8\n' > "${root}/etc/resolv.conf"
    chmod 0666 "${root}/etc/resolv.conf"
    # Inject a stray SUID bit and world-writable file under /etc
    printf 'mock suid\n' > "${root}/usr/bin/mock-tool"
    chmod 4755 "${root}/usr/bin/mock-tool"
    printf 'leak\n' > "${root}/etc/starship/writable.conf"
    chmod 0666 "${root}/etc/starship/writable.conf"

    # Copy real OpenRC services + forbidden dev overlay + mock sshd service
    cp "${REPO_ROOT}/deploy/openrc/starship-vehicled" "${root}/etc/init.d/starship-vehicled"
    cp "${REPO_ROOT}/deploy/openrc/starshipd" "${root}/etc/init.d/starshipd"
    cp "${REPO_ROOT}/deploy/openrc/starship-board-net" "${root}/etc/init.d/starship-board-net"
    cp "${REPO_ROOT}/deploy/openrc/starship-dev-overlay" "${root}/etc/init.d/starship-dev-overlay"
    printf '#!/sbin/openrc-run\n' > "${root}/etc/init.d/sshd"
    ln -sf /etc/init.d/sshd "${root}/etc/runlevels/default/sshd"
    ln -sf /etc/init.d/starship-dev-overlay "${root}/etc/runlevels/default/starship-dev-overlay"
    ln -sf /etc/init.d/starship-vehicled "${root}/etc/runlevels/default/starship-vehicled"
    ln -sf /etc/init.d/starshipd "${root}/etc/runlevels/default/starshipd"

    # Copy real cluster policy and ProtoStar udev rule
    cp "${REPO_ROOT}/config/cluster-vehicle-policy.json" "${root}/etc/starship/vehicle-policy.json"
    cp "${REPO_ROOT}/deploy/udev/99-starship-protostar.rules" "${root}/etc/udev/rules.d/99-starship-protostar.rules"

    # Mock /etc/inittab with serial & tty login shells that MUST be stripped
    cat > "${root}/etc/inittab" <<'EOF'
::sysinit:/sbin/openrc sysinit
::sysinit:/sbin/openrc boot
::wait:/sbin/openrc default
tty1::respawn:/sbin/getty 38400 tty1
ttyS0::respawn:/sbin/getty -L 115200 ttyS0 vt100
::ctrlaltdel:/sbin/reboot
EOF

    # Mock /etc/passwd, /etc/shadow, /etc/group matching exact Starship UIDs/GIDs
    cat > "${root}/etc/passwd" <<'EOF'
root:x:0:0:root:/root:/bin/sh
starship-userland:x:10001:10001:Starship Userland:/nonexistent:/sbin/nologin
starship-cluster-vehicled:x:10002:10002:Starship Cluster Vehicled:/nonexistent:/sbin/nologin
starship-cluster-ui:x:10003:10003:Starship Cluster UI:/nonexistent:/sbin/nologin
starship-display:x:10004:10004:Starship Display:/nonexistent:/sbin/nologin
starship-infotainment-vehicled:x:10005:10005:Starship Infotainment Vehicled:/nonexistent:/sbin/nologin
EOF
    cat > "${root}/etc/shadow" <<'EOF'
root:$6$mockhash:19000:0:99999:7:::
EOF
    cat > "${root}/etc/group" <<'EOF'
root:x:0:root
starship-userland:x:10001:
starship-cluster-vehicled:x:10002:
starship-cluster-ui:x:10003:
starship-display:x:10004:
starship-infotainment-vehicled:x:10005:
starship-vehicle-clients:x:10006:starship-cluster-vehicled,starship-cluster-ui,starship-infotainment-vehicled
EOF
}

MOCK_ROOTFS="${WORK_DIR}/mock-rootfs"
HARDENED_STAGE="${WORK_DIR}/hardened-stage"
OUT_IMG="${WORK_DIR}/starship-cluster.erofs"

create_mock_rootfs "${MOCK_ROOTFS}"

BUILD_ARGS=(
    --rootfs-dir "${MOCK_ROOTFS}"
    --output "${OUT_IMG}"
    --format erofs
    --stage-out "${HARDENED_STAGE}"
)
if ! command -v mkfs.erofs >/dev/null 2>&1 && ! command -v mksquashfs >/dev/null 2>&1; then
    BUILD_ARGS+=(--dry-run)
fi

"${REPO_ROOT}/scripts/build-cluster-ro.sh" "${BUILD_ARGS[@]}" >/dev/null
pass "build-cluster-ro.sh succeeded on mock cluster rootfs"

# Verify zero forbidden artifacts survived into hardened staging rootfs
assert_not_exists "${HARDENED_STAGE}/usr/sbin/sshd" "sshd binary stripped"
assert_not_exists "${HARDENED_STAGE}/usr/bin/ssh" "ssh client stripped"
assert_not_exists "${HARDENED_STAGE}/usr/bin/rsync" "rsync stripped"
assert_not_exists "${HARDENED_STAGE}/etc/ssh" "/etc/ssh stripped"
assert_not_exists "${HARDENED_STAGE}/root/.ssh" "/root/.ssh stripped"
assert_not_exists "${HARDENED_STAGE}/etc/init.d/sshd" "sshd init script stripped"
assert_not_exists "${HARDENED_STAGE}/etc/runlevels/default/sshd" "sshd runlevel symlink stripped"
assert_not_exists "${HARDENED_STAGE}/etc/init.d/starship-dev-overlay" "starship-dev-overlay stripped"
assert_not_exists "${HARDENED_STAGE}/etc/runlevels/default/starship-dev-overlay" "starship-dev-overlay runlevel symlink stripped"
assert_not_exists "${HARDENED_STAGE}/etc/starship/dev-reload" "dev-reload marker stripped"
assert_not_exists "${HARDENED_STAGE}/usr/local/bin/starship-phoned" "infotainment starship-phoned stripped from cluster"
assert_not_exists "${HARDENED_STAGE}/etc/cloud" "cloud-init directory stripped"

# Verify hardened files installed & permissions enforced
assert_exists "${HARDENED_STAGE}/etc/fstab" "hardened /etc/fstab installed"
assert_exists "${HARDENED_STAGE}/etc/sysctl.d/99-starship-cluster.conf" "hardened sysctl installed"
assert_exists "${HARDENED_STAGE}/etc/init.d/starship-watchdog" "starship-watchdog OpenRC service installed"
assert_exists "${HARDENED_STAGE}/etc/runlevels/default/starship-watchdog" "starship-watchdog enabled in default runlevel"
assert_exists "${OUT_IMG}.sha256.manifest" "SHA-256 rootfs manifest generated"

if grep -q 'getty' "${HARDENED_STAGE}/etc/inittab"; then
    fail "serial/tty getty entries survived in hardened /etc/inittab"
else
    pass "interactive serial/tty gettys stripped from /etc/inittab"
fi

assert_grep '^root:!:' "${HARDENED_STAGE}/etc/shadow" "root password locked in /etc/shadow"

if [ -L "${HARDENED_STAGE}/etc/resolv.conf" ]; then
    pass "/etc/resolv.conf converted to volatile symlink"
else
    fail "/etc/resolv.conf is not a symlink"
fi

POLICY_MODE="$(stat -c '%a' "${HARDENED_STAGE}/etc/starship/vehicle-policy.json")"
if [ "${POLICY_MODE}" = "640" ]; then
    pass "vehicle-policy.json mode enforced to 0640"
else
    fail "vehicle-policy.json mode expected 640, got ${POLICY_MODE}"
fi

SUID_COUNT="$(find "${HARDENED_STAGE}" -type f -perm /6000 | wc -l)"
if [ "${SUID_COUNT}" -eq 0 ]; then
    pass "zero SUID/SGID binaries survive in hardened rootfs"
else
    fail "found ${SUID_COUNT} SUID/SGID files in hardened rootfs"
fi

WW_COUNT="$(find "${HARDENED_STAGE}" -type f -perm -0002 | wc -l)"
if [ "${WW_COUNT}" -eq 0 ]; then
    pass "zero world-writable files survive in hardened rootfs"
else
    fail "found ${WW_COUNT} world-writable files in hardened rootfs"
fi

# Negative Test A: starshipd compiled with dev-reload marker MUST fail closed
MOCK_DEV_RELOAD="${WORK_DIR}/mock-dev-reload"
create_mock_rootfs "${MOCK_DEV_RELOAD}"
printf 'starshipd built with dev-reload support\n' > "${MOCK_DEV_RELOAD}/usr/local/bin/starshipd"
if "${REPO_ROOT}/scripts/build-cluster-ro.sh" --dry-run --rootfs-dir "${MOCK_DEV_RELOAD}" --output "${WORK_DIR}/bad1.erofs" >/dev/null 2>&1; then
    fail "build-cluster-ro.sh should reject starshipd containing dev-reload feature marker"
else
    pass "build-cluster-ro.sh rejects starshipd containing dev-reload marker"
fi

# Negative Test B: mismatched UID for starship-cluster-vehicled MUST fail closed
MOCK_BAD_UID="${WORK_DIR}/mock-bad-uid"
create_mock_rootfs "${MOCK_BAD_UID}"
sed -i 's/10002:10002/10999:10002/' "${MOCK_BAD_UID}/etc/passwd"
if "${REPO_ROOT}/scripts/build-cluster-ro.sh" --dry-run --rootfs-dir "${MOCK_BAD_UID}" --output "${WORK_DIR}/bad2.erofs" >/dev/null 2>&1; then
    fail "build-cluster-ro.sh should reject mismatched UID for starship-cluster-vehicled"
else
    pass "build-cluster-ro.sh rejects mismatched Starship UID/GID identity"
fi

# Optional dm-verity smoke check if veritysetup is installed on host
if command -v veritysetup >/dev/null 2>&1; then
    VERITY_DATA="${WORK_DIR}/verity-smoke.img"
    VERITY_HASH="${WORK_DIR}/verity-smoke.verity"
    dd if=/dev/zero of="${VERITY_DATA}" bs=4096 count=16 status=none
    ROOT_HASH="$(veritysetup format "${VERITY_DATA}" "${VERITY_HASH}" | awk '/^Root hash:/ {print $3}')"
    if [ -n "${ROOT_HASH}" ] && veritysetup verify "${VERITY_DATA}" "${VERITY_HASH}" "${ROOT_HASH}" >/dev/null 2>&1; then
        pass "veritysetup format & verify smoke check succeeded (root_hash=${ROOT_HASH:0:16}...)"
    else
        fail "veritysetup format/verify smoke check failed"
    fi
fi

# ---------------------------------------------------------------------------
# 8. Watchdog Health-Check Regression Tests (Live vs SIGSTOP vs Hung Socket)
# ---------------------------------------------------------------------------
echo ""
echo "[Check 8] Testing starship-watchdog check_cluster_health against live, SIGSTOPped, and hung mock sockets..."

WD_TEST_DIR="${WORK_DIR}/wd-test"
WD_RT_DIR="${WD_TEST_DIR}/run-starship"
WD_SESSION_DIR="${WD_RT_DIR}/starship-mock01"
WD_VEH_SOCK="${WD_TEST_DIR}/vehicle.sock"
WD_STATE_SOCK="${WD_SESSION_DIR}/cluster-widget-state.sock"
mkdir -p "${WD_SESSION_DIR}"

# Launch mock starship-vehicled speaking real length-prefixed JSON Request::GetState -> Response::State
python3 - "${WD_VEH_SOCK}" <<'PY' &
import json, os, socket, struct, sys

sock_path = sys.argv[1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(8)

def recv_exact(conn, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)

resp_payload = json.dumps({
    "version": 1,
    "message": {
        "kind": "state",
        "state": {
            "cluster_connected": True,
            "adapter_connected": True,
            "source_ready": True,
            "signals": {},
        },
    },
}).encode("utf-8")
resp_frame = struct.pack("!I", len(resp_payload)) + resp_payload

while True:
    conn, _ = srv.accept()
    try:
        conn.settimeout(2.0)
        hdr = recv_exact(conn, 4)
        if not hdr:
            continue
        (length,) = struct.unpack("!I", hdr)
        body = recv_exact(conn, length)
        if not body:
            continue
        req = json.loads(body.decode("utf-8"))
        if req.get("version") == 1 and (req.get("message") or {}).get("kind") == "get_state":
            conn.sendall(resp_frame)
    except Exception:
        pass
    finally:
        conn.close()
PY
MOCK_VEHICLED_PID=$!
MOCK_PIDS+=("${MOCK_VEHICLED_PID}")

# Launch mock starshipd speaking real cluster-widget-state.sock ('0' byte emitted on accept)
python3 - "${WD_STATE_SOCK}" <<'PY' &
import os, socket, sys

sock_path = sys.argv[1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(8)

while True:
    conn, _ = srv.accept()
    try:
        conn.sendall(b"0")
    except Exception:
        pass
    finally:
        conn.close()
PY
MOCK_STARSHIPD_PID=$!
MOCK_PIDS+=("${MOCK_STARSHIPD_PID}")

# Wait up to 2s for mock UNIX sockets to bind
for _ in $(seq 1 40); do
    if [ -S "${WD_VEH_SOCK}" ] && [ -S "${WD_STATE_SOCK}" ]; then
        break
    fi
    sleep 0.05
done

# Source starship-watchdog functions in a clean scope with short probe timeout
STARSHIP_WATCHDOG_PROBE_TIMEOUT=1
STARSHIP_VEHICLE_LOCAL_SOCKET="${WD_VEH_SOCK}"
STARSHIP_RUNTIME_DIR="${WD_RT_DIR}"
STARSHIP_CLUSTER_WIDGET_STATE_SOCKET=""
STARSHIP_VEHICLED_PID="${MOCK_VEHICLED_PID}"
STARSHIP_DAEMON_PID="${MOCK_STARSHIPD_PID}"
# shellcheck source=deploy/cluster-hardened/openrc/starship-watchdog
source "${WDOG}"

# 8a. Healthy live daemons MUST pass
if check_cluster_health; then
    pass "check_cluster_health succeeds with live responsive starship-vehicled and starshipd"
else
    fail "check_cluster_health failed on healthy mock daemons"
fi

# 8b. SIGSTOPped starship-vehicled (PID & vehicle.sock STILL exist!) MUST fail both health check & raw IPC probe
kill -STOP "${MOCK_VEHICLED_PID}"
sleep 0.05
if check_cluster_health; then
    fail "check_cluster_health must fail when starship-vehicled receives SIGSTOP"
else
    pass "check_cluster_health detects SIGSTOPped starship-vehicled despite existing PID/socket"
fi
if probe_vehicled_ipc; then
    fail "probe_vehicled_ipc must time out when starship-vehicled is SIGSTOPped"
else
    pass "probe_vehicled_ipc fails with bounded timeout on SIGSTOPped starship-vehicled"
fi
kill -CONT "${MOCK_VEHICLED_PID}"
sleep 0.05
if check_cluster_health; then
    pass "check_cluster_health recovers after starship-vehicled resumes (SIGCONT)"
else
    fail "check_cluster_health did not recover after starship-vehicled resumed"
fi

# 8c. SIGSTOPped starshipd (PID & cluster-widget-state.sock STILL exist!) MUST fail both health check & raw IPC probe
kill -STOP "${MOCK_STARSHIPD_PID}"
sleep 0.05
if check_cluster_health; then
    fail "check_cluster_health must fail when starshipd receives SIGSTOP"
else
    pass "check_cluster_health detects SIGSTOPped starshipd despite existing PID/socket"
fi
if probe_starshipd_ipc; then
    fail "probe_starshipd_ipc must time out when starshipd is SIGSTOPped"
else
    pass "probe_starshipd_ipc fails with bounded timeout on SIGSTOPped starshipd"
fi
kill -CONT "${MOCK_STARSHIPD_PID}"
sleep 0.05
if check_cluster_health; then
    pass "check_cluster_health recovers after starshipd resumes (SIGCONT)"
else
    fail "check_cluster_health did not recover after starshipd resumed"
fi

# 8d. Running (non-SIGSTOPped) but deadlocked/hung socket listeners MUST fail within bounded timeout
WD_HUNG_VEH_SOCK="${WD_TEST_DIR}/hung-vehicle.sock"
python3 - "${WD_HUNG_VEH_SOCK}" <<'PY' &
import os, socket, sys, time

sock_path = sys.argv[1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(8)
# Simulate a deadlocked daemon: running in 'S' state, bound socket exists, never calls accept()/reply.
time.sleep(60)
PY
HUNG_VEH_PID=$!
MOCK_PIDS+=("${HUNG_VEH_PID}")

WD_HUNG_STATE_DIR="${WD_TEST_DIR}/hung-starship/starship-hung01"
WD_HUNG_STATE_SOCK="${WD_HUNG_STATE_DIR}/cluster-widget-state.sock"
mkdir -p "${WD_HUNG_STATE_DIR}"
python3 - "${WD_HUNG_STATE_SOCK}" <<'PY' &
import os, socket, sys, time

sock_path = sys.argv[1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(8)
time.sleep(60)
PY
HUNG_STATE_PID=$!
MOCK_PIDS+=("${HUNG_STATE_PID}")

for _ in $(seq 1 40); do
    if [ -S "${WD_HUNG_VEH_SOCK}" ] && [ -S "${WD_HUNG_STATE_SOCK}" ]; then
        break
    fi
    sleep 0.05
done

# Test hung (running, not stopped) starship-vehicled
STARSHIP_VEHICLED_PID="${HUNG_VEH_PID}"
STARSHIP_VEHICLE_LOCAL_SOCKET="${WD_HUNG_VEH_SOCK}"
if check_cluster_health; then
    fail "check_cluster_health must fail when running starship-vehicled stops answering get_state"
else
    pass "check_cluster_health detects hung (running, non-responsive) starship-vehicled via IPC timeout"
fi

# Restore live vehicled and test hung (running, not stopped) starshipd
STARSHIP_VEHICLED_PID="${MOCK_VEHICLED_PID}"
STARSHIP_VEHICLE_LOCAL_SOCKET="${WD_VEH_SOCK}"
STARSHIP_DAEMON_PID="${HUNG_STATE_PID}"
STARSHIP_RUNTIME_DIR="${WD_TEST_DIR}/hung-starship"
if check_cluster_health; then
    fail "check_cluster_health must fail when running starshipd stops answering cluster-widget-state.sock"
else
    pass "check_cluster_health detects hung (running, non-responsive) starshipd via IPC timeout"
fi

echo ""
echo "=== Summary: ${PASS_COUNT} passed, ${FAIL_COUNT} failed ==="
if [ "${FAIL_COUNT}" -gt 0 ]; then
    exit 1
fi
