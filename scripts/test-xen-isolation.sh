#!/usr/bin/env bash
# ==============================================================================
# Starship Main Compute Unit — Xen Static Partitioning & Fault-Isolation Tests
# ==============================================================================
# Modes:
#   Default (static):
#     - Validates all Xen boot configs, xl.conf, and deploy/xen/domains/*.cfg
#       (static memory == maxmem, 1:1 CPU pinning with zero overlap across Dom0,
#       infotainment, and adas-stub, adas-stub zero-WAN isolation, on_crash=restart).
#     - Validates shell syntax (`bash -n` / `sh -n`) on all Xen scripts and
#       OpenRC services.
#     - Smoke-tests `deploy/xen/adas-stub/adas-heartbeat.sh` output & monotonicity.
#     - Smoke-tests `scripts/setup-xen-dev.sh --dry-run` and
#       `scripts/run-xen.sh --dry-run --headless --connect-cluster`.
#
#   --live:
#     - Connects to a live ARM64 QEMU Xen Dom0 over SSH (or boots one with
#       --boot), streams continuous `adas-stub` heartbeats, triggers both a
#       graceful `xl reboot infotainment` and a hard `xl destroy infotainment`
#       + recovery, and asserts `adas-stub` NEVER drops a single heartbeat!
# ==============================================================================
set -euo pipefail

cd "$(dirname "$0")/.."

LIVE_MODE=0
AUTO_BOOT=0
SSH_HOST="${STARSHIP_XEN_SSH_HOST:-127.0.0.1}"
SSH_PORT="${STARSHIP_XEN_SSH_PORT:-2224}"
SSH_KEY="${STARSHIP_XEN_SSH_KEY:-.protostar/xen/id_ed25519}"
MAX_GAP_MS="${STARSHIP_XEN_MAX_BEAT_GAP_MS:-3000}"

usage() {
    cat <<EOF
Usage: $0 [options]
  --live                 Run live fault-isolation tests against a provisioned ARM64 Xen Dom0
  --boot                 In --live mode, automatically launch ./scripts/run-xen.sh --headless
  --ssh-host <host>      Dom0 SSH host (default: ${SSH_HOST})
  --ssh-port <port>      Dom0 SSH port (default: ${SSH_PORT})
  --ssh-key <path>       Dom0 SSH private key (default: ${SSH_KEY})
  --max-gap-ms <ms>      Max allowed inter-heartbeat delta during fault injection (default: ${MAX_GAP_MS})
  -h, --help             Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --live)
            LIVE_MODE=1
            shift
            ;;
        --boot)
            AUTO_BOOT=1
            shift
            ;;
        --ssh-host)
            SSH_HOST="${2:?--ssh-host requires a host}"
            shift 2
            ;;
        --ssh-port)
            SSH_PORT="${2:?--ssh-port requires a port}"
            shift 2
            ;;
        --ssh-key)
            SSH_KEY="${2:?--ssh-key requires a path}"
            shift 2
            ;;
        --max-gap-ms)
            MAX_GAP_MS="${2:?--max-gap-ms requires milliseconds}"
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

PASS_COUNT=0
pass() {
    PASS_COUNT=$((PASS_COUNT + 1))
    printf '[PASS] %s\n' "$1"
}

fail() {
    printf '[FAIL] %s\n' "$1" >&2
    exit 1
}

echo "=== Phase 4: Starship Xen Static Partitioning & Isolation Verification ==="

# ------------------------------------------------------------------------------
# 1. Presence check for all Phase 4 Xen artifacts
# ------------------------------------------------------------------------------
REQUIRED_FILES=(
    "deploy/xen/xen-boot.cfg"
    "deploy/xen/dom0/xl.conf"
    "deploy/xen/dom0/starship-xen-domains"
    "deploy/xen/dom0/starship-xen-domains.conf"
    "deploy/xen/domains/infotainment.cfg"
    "deploy/xen/domains/adas-stub.cfg"
    "deploy/xen/adas-stub/adas-heartbeat.sh"
    "deploy/xen/adas-stub/starship-adas-stub"
    "scripts/setup-xen-dev.sh"
    "scripts/run-xen.sh"
    "scripts/test-xen-isolation.sh"
    "docs/XEN_HYPERVISOR.md"
)

for f in "${REQUIRED_FILES[@]}"; do
    [ -f "${f}" ] || fail "Missing required Phase 4 artifact: ${f}"
done
pass "All ${#REQUIRED_FILES[@]} required Phase 4 Xen files are present"

# ------------------------------------------------------------------------------
# 2. Shell syntax verification (`bash -n` on scripts, `sh -n` on OpenRC services)
# ------------------------------------------------------------------------------
BASH_SCRIPTS=(
    "scripts/setup-xen-dev.sh"
    "scripts/run-xen.sh"
    "scripts/test-xen-isolation.sh"
    "deploy/xen/adas-stub/adas-heartbeat.sh"
)
for s in "${BASH_SCRIPTS[@]}"; do
    bash -n "${s}" || fail "bash -n syntax error in ${s}"
done
pass "bash -n syntax checks passed for all ${#BASH_SCRIPTS[@]} Xen bash scripts"

OPENRC_SERVICES=(
    "deploy/xen/dom0/starship-xen-domains"
    "deploy/xen/adas-stub/starship-adas-stub"
)
for svc in "${OPENRC_SERVICES[@]}"; do
    sh -n "${svc}" || fail "sh -n syntax error in OpenRC service ${svc}"
    bash -n "${svc}" || fail "bash -n syntax error in OpenRC service ${svc}"
    head -n 1 "${svc}" | grep -qx '#!/sbin/openrc-run' || fail "Missing #!/sbin/openrc-run shebang in ${svc}"
done
pass "OpenRC service syntax and shebang checks passed (${#OPENRC_SERVICES[@]} services)"

# ------------------------------------------------------------------------------
# 3. Static config verifier (xen-boot.cfg, xl.conf, and deploy/xen/domains/*.cfg)
# ------------------------------------------------------------------------------
python3 - <<'PY'
import ast
import glob
import os
import re
import sys

def fail(msg: str) -> None:
    print(f"[FAIL] {msg}", file=sys.stderr)
    sys.exit(1)

def parse_xl_cfg(path: str) -> dict:
    """Parse Xen xl.cfg(5) key = value assignments cleanly (supporting multiline lists)."""
    with open(path, "r", encoding="utf-8") as f:
        lines = []
        for raw in f:
            stripped = raw.strip()
            if not stripped or stripped.startswith("#"):
                continue
            lines.append(raw)
    src = "".join(lines)
    try:
        tree = ast.parse(src, filename=path, mode="exec")
    except SyntaxError as exc:
        fail(f"Failed to parse Xen xl config {path}: {exc}")

    cfg = {}
    for node in tree.body:
        if not isinstance(node, ast.Assign) or len(node.targets) != 1:
            fail(f"Unsupported statement in {path}: line {node.lineno}")
        target = node.targets[0]
        if not isinstance(target, ast.Name):
            fail(f"Unsupported assignment target in {path}: line {node.lineno}")
        try:
            value = ast.literal_eval(node.value)
        except Exception as exc:
            fail(f"Non-literal value for '{target.id}' in {path}: {exc}")
        cfg[target.id] = value
    return cfg

# A. Validate deploy/xen/xen-boot.cfg
with open("deploy/xen/xen-boot.cfg", "r", encoding="utf-8") as f:
    boot_txt = f.read()

for token in (
    "dom0_mem=512M,max:512M",
    "dom0_max_vcpus=1",
    "dom0_vcpus_pin",
    "sched=null",
):
    if token not in boot_txt:
        fail(f"deploy/xen/xen-boot.cfg missing required static boot parameter: {token}")

m_dom0_vcpus = re.search(r"dom0_max_vcpus=(\d+)", boot_txt)
if not m_dom0_vcpus:
    fail("Could not extract dom0_max_vcpus from deploy/xen/xen-boot.cfg")
dom0_max_vcpus = int(m_dom0_vcpus.group(1))
# Reserve pCPU 0..max(dom0_max_vcpus-1, 1) for Dom0 (cores 0-1 in 8-core layout)
dom0_cpus = set(range(0, max(dom0_max_vcpus, 2)))

# B. Validate deploy/xen/dom0/xl.conf
with open("deploy/xen/dom0/xl.conf", "r", encoding="utf-8") as f:
    xl_conf_txt = f.read()
if not re.search(r'^\s*autoballoon\s*=\s*"?off"?\s*$', xl_conf_txt, re.MULTILINE):
    fail('deploy/xen/dom0/xl.conf must explicitly set autoballoon="off"')

# C. Validate all deploy/xen/domains/*.cfg
domain_files = sorted(glob.glob("deploy/xen/domains/*.cfg"))
if not domain_files:
    fail("No domain configs found under deploy/xen/domains/*.cfg")

allocated_cpus: dict[int, str] = {c: "dom0" for c in dom0_cpus}
domains = {}

for path in domain_files:
    cfg = parse_xl_cfg(path)
    name = cfg.get("name")
    if not isinstance(name, str) or not name:
        fail(f"{path}: missing string 'name'")
    domains[name] = (path, cfg)

    # 1. Static memory invariant (zero ballooning)
    memory = cfg.get("memory")
    maxmem = cfg.get("maxmem")
    if not isinstance(memory, int) or memory <= 0:
        fail(f"{path} ({name}): 'memory' must be a positive integer")
    if maxmem != memory:
        fail(f"{path} ({name}): static RAM violated (memory={memory}, maxmem={maxmem})")

    # 2. Static 1:1 CPU pinning invariant (zero oversubscription)
    vcpus = cfg.get("vcpus")
    maxvcpus = cfg.get("maxvcpus", vcpus)
    cpus = cfg.get("cpus")
    if not isinstance(vcpus, int) or vcpus <= 0:
        fail(f"{path} ({name}): 'vcpus' must be a positive integer")
    if maxvcpus != vcpus:
        fail(f"{path} ({name}): maxvcpus ({maxvcpus}) must equal vcpus ({vcpus})")
    if not isinstance(cpus, list) or len(cpus) != vcpus:
        fail(f"{path} ({name}): 'cpus' must explicitly list {vcpus} pinned physical CPUs (got {cpus!r})")

    seen_in_domain = set()
    for entry in cpus:
        try:
            cpu_idx = int(str(entry))
        except ValueError:
            fail(f"{path} ({name}): non-integer pCPU pin entry {entry!r}")
        if cpu_idx in seen_in_domain:
            fail(f"{path} ({name}): duplicate pCPU {cpu_idx} in cpus list")
        seen_in_domain.add(cpu_idx)
        if cpu_idx in allocated_cpus:
            fail(
                f"{path} ({name}): pCPU {cpu_idx} overlaps with domain '{allocated_cpus[cpu_idx]}'"
            )
        allocated_cpus[cpu_idx] = name

    # 3. Independent crash & reboot recovery
    if cfg.get("on_crash") != "restart":
        fail(f"{path} ({name}): on_crash must be 'restart' (got {cfg.get('on_crash')!r})")
    if cfg.get("on_reboot") != "restart":
        fail(f"{path} ({name}): on_reboot must be 'restart' (got {cfg.get('on_reboot')!r})")

    # 4. Block storage isolation
    disks = cfg.get("disk", [])
    if not isinstance(disks, list) or not disks:
        fail(f"{path} ({name}): must define an isolated disk backing store")

# D. Domain-specific Starship architecture assertions
if "infotainment" not in domains:
    fail("Missing required domain config for 'infotainment'")
if "adas-stub" not in domains:
    fail("Missing required domain config for 'adas-stub'")

info_path, info_cfg = domains["infotainment"]
assert info_cfg["vcpus"] == 4, f"{info_path}: infotainment must have vcpus=4"
assert [str(c) for c in info_cfg["cpus"]] == ["2", "3", "4", "5"], f"{info_path}: expected cpus 2..5"
assert info_cfg["memory"] == 4096 and info_cfg["maxmem"] == 4096, f"{info_path}: expected 4096 MiB static RAM"
info_vifs = " | ".join(info_cfg.get("vif", []))
if "bridge=xenbr-board0" not in info_vifs or "mac=52:54:00:42:00:02" not in info_vifs:
    fail(f"{info_path}: infotainment must attach board0 (xenbr-board0, MAC 52:54:00:42:00:02)")
if "bridge=xenbr-wan0" not in info_vifs or "mac=52:54:00:42:00:22" not in info_vifs:
    fail(f"{info_path}: infotainment must attach iphone_wan (xenbr-wan0, MAC 52:54:00:42:00:22)")

adas_path, adas_cfg = domains["adas-stub"]
assert adas_cfg["vcpus"] == 2, f"{adas_path}: adas-stub must have vcpus=2"
assert [str(c) for c in adas_cfg["cpus"]] == ["6", "7"], f"{adas_path}: expected cpus 6..7"
assert adas_cfg["memory"] == 1024 and adas_cfg["maxmem"] == 1024, f"{adas_path}: expected 1024 MiB static RAM"
adas_vifs = adas_cfg.get("vif", [])
if not isinstance(adas_vifs, list) or len(adas_vifs) != 1:
    fail(f"{adas_path}: adas-stub must have exactly 1 isolated IPC VIF (got {adas_vifs!r})")
adas_vif_str = adas_vifs[0].lower()
for forbidden in ("wan", "iphone", "xenbr-board0", "xenbr-mgmt0", "52:54:00:42:00:22"):
    if forbidden in adas_vif_str:
        fail(f"{adas_path}: adas-stub MUST NOT have WAN/board/mgmt interface (found '{forbidden}' in {adas_vifs[0]!r})")
if "bridge=xenbr-adas0" not in adas_vif_str:
    fail(f"{adas_path}: adas-stub VIF must connect only to isolated bridge=xenbr-adas0")

# Ensure infotainment and adas-stub do not share disk targets
info_disks = set(info_cfg.get("disk", []))
adas_disks = set(adas_cfg.get("disk", []))
if info_disks & adas_disks:
    fail(f"Disk target overlap between infotainment and adas-stub: {info_disks & adas_disks}")

print(
    "[PASS] Static Xen partitioning verified: "
    f"Dom0={sorted(dom0_cpus)} (512M static), "
    f"infotainment={info_cfg['cpus']} ({info_cfg['memory']}M static), "
    f"adas-stub={adas_cfg['cpus']} ({adas_cfg['memory']}M static, zero-WAN)"
)
PY
PASS_COUNT=$((PASS_COUNT + 1))

# ------------------------------------------------------------------------------
# 4. Functional smoke test of `deploy/xen/adas-stub/adas-heartbeat.sh`
# ------------------------------------------------------------------------------
HB_TMP="$(mktemp)"
trap 'rm -f "${HB_TMP}"' EXIT
./deploy/xen/adas-stub/adas-heartbeat.sh --count 3 --interval 0.1 --log-file "${HB_TMP}" >/dev/null
python3 - "${HB_TMP}" <<'PY'
import re, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    lines = [l.strip() for l in f if l.strip()]
if len(lines) != 3:
    sys.exit(f"Expected 3 heartbeat lines, got {len(lines)}: {lines!r}")
for idx, line in enumerate(lines, start=1):
    m = re.match(
        r"^ADAS_HEARTBEAT seq=(\d+) uptime_ms=(\d+) delta_ms=(\d+) ts=(\d+) domain=adas-stub state=ACTIVE cpus=\S+ missed=(\d+)$",
        line,
    )
    if not m:
        sys.exit(f"Malformed heartbeat line {idx}: {line!r}")
    seq, missed = int(m.group(1)), int(m.group(5))
    if seq != idx:
        sys.exit(f"Expected seq={idx}, got seq={seq}")
    if missed != 0:
        sys.exit(f"Expected missed=0, got missed={missed}")
PY
rm -f "${HB_TMP}"
trap - EXIT
pass "adas-heartbeat.sh smoke test emitted 3 strictly monotonic beats (missed=0)"

# ------------------------------------------------------------------------------
# 5. Dry-run verification of setup-xen-dev.sh and run-xen.sh
# ------------------------------------------------------------------------------
SETUP_DRY_OUT="$(./scripts/setup-xen-dev.sh --dry-run 2>&1)"
echo "${SETUP_DRY_OUT}" | grep -q 'virt,virtualization=on,gic-version=3' \
    || fail "setup-xen-dev.sh --dry-run missing ARM64 virt,virtualization=on,gic-version=3"
echo "${SETUP_DRY_OUT}" | grep -q 'dom0_mem=512M,max:512M' \
    || fail "setup-xen-dev.sh --dry-run missing static dom0_mem policy"
pass "setup-xen-dev.sh --dry-run succeeded with expected ARM64 Xen layout"

RUN_DRY_OUT="$(./scripts/run-xen.sh --dry-run --headless --connect-cluster 2>&1)"
echo "${RUN_DRY_OUT}" | grep -q 'qemu-system-aarch64' \
    || fail "run-xen.sh --dry-run missing qemu-system-aarch64"
echo "${RUN_DRY_OUT}" | grep -q 'virt,virtualization=on,gic-version=3' \
    || fail "run-xen.sh --dry-run missing -machine virt,virtualization=on,gic-version=3"
echo "${RUN_DRY_OUT}" | grep -q 'dgram,id=board0' \
    || fail "run-xen.sh --dry-run --connect-cluster missing board0 UDP dgram bridge"
echo "${RUN_DRY_OUT}" | grep -q -- '-display none' \
    || fail "run-xen.sh --dry-run --headless missing -display none"
pass "run-xen.sh --dry-run --headless --connect-cluster generated valid QEMU ARM64 command"

# ------------------------------------------------------------------------------
# 5b. Verify read-only ADAS guest mounts writable tmpfs for /var/log, /tmp, /run
# ------------------------------------------------------------------------------
python3 - <<'PY'
import re, sys

with open("deploy/xen/domains/adas-stub.cfg", "r", encoding="utf-8") as f:
    adas_cfg_txt = f.read()
if "access=ro" not in adas_cfg_txt:
    sys.exit("deploy/xen/domains/adas-stub.cfg must keep immutable read-only disk (access=ro)")

with open("scripts/setup-xen-dev.sh", "r", encoding="utf-8") as f:
    setup_txt = f.read()

m_adas_prov = re.search(r"cat > \"\$\{WORK_DIR\}/provision-adas\.sh\" <<'EOF'(.*?)^EOF$", setup_txt, re.S | re.M)
if not m_adas_prov:
    sys.exit("Could not locate provision-adas.sh block in scripts/setup-xen-dev.sh")
prov_body = m_adas_prov.group(1)

for mount_pt in ("/var/log", "/tmp", "/run"):
    if not re.search(rf"^tmpfs\s+{re.escape(mount_pt)}\s+tmpfs\b", prov_body, re.M):
        sys.exit(f"provision-adas.sh missing volatile tmpfs /etc/fstab mount for {mount_pt}")
if "rc-update add localmount boot" not in prov_body:
    sys.exit("provision-adas.sh must enable localmount in OpenRC boot runlevel for tmpfs mounts")

with open("deploy/xen/adas-stub/starship-adas-stub", "r", encoding="utf-8") as f:
    svc_txt = f.read()
if "need localmount" not in svc_txt:
    sys.exit("deploy/xen/adas-stub/starship-adas-stub must depend on localmount")
PY
pass "Read-only ADAS guest provisioning configures writable tmpfs for /var/log, /tmp, and /run"

# ------------------------------------------------------------------------------
# 5c. Unit-test check_stale_socket() from scripts/run-xen.sh
# ------------------------------------------------------------------------------
SOCK_TEST_DIR="$(mktemp -d)"
trap 'rm -rf "${SOCK_TEST_DIR}"' EXIT
CHECK_STALE_FN="$(awk '/^check_stale_socket\(\)/,/^}/' scripts/run-xen.sh)"
[ -n "${CHECK_STALE_FN}" ] || fail "Failed to extract check_stale_socket() from scripts/run-xen.sh"

# Case 1: Stale Unix socket (bound then closed) should be probed and unlinked cleanly
STALE_SOCK="${SOCK_TEST_DIR}/stale.sock"
python3 - "${STALE_SOCK}" <<'PY'
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sys.argv[1])
s.close()
PY
[ -S "${STALE_SOCK}" ] || fail "Failed to create test stale Unix socket"
bash -euo pipefail -c "${CHECK_STALE_FN}"$'\n'"check_stale_socket \"\$1\"" _ "${STALE_SOCK}" \
    || fail "check_stale_socket failed on stale Unix socket"
[ ! -e "${STALE_SOCK}" ] || fail "check_stale_socket did not unlink stale Unix socket"

# Case 2: Non-socket regular file should be rejected without deletion
REG_FILE="${SOCK_TEST_DIR}/not-a-sock"
printf 'keep\n' > "${REG_FILE}"
if bash -euo pipefail -c "${CHECK_STALE_FN}"$'\n'"check_stale_socket \"\$1\"" _ "${REG_FILE}" 2>/dev/null; then
    fail "check_stale_socket unexpectedly accepted a regular file"
fi
[ -f "${REG_FILE}" ] || fail "check_stale_socket deleted a non-socket regular file"

# Case 3: Active listening Unix socket should be rejected (QEMU already running)
ACTIVE_SOCK="${SOCK_TEST_DIR}/active.sock"
python3 - "${ACTIVE_SOCK}" <<'PY' &
import socket, sys, time
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sys.argv[1])
s.listen(1)
time.sleep(5)
s.close()
PY
LISTENER_PID=$!
for _ in $(seq 1 50); do
    [ -S "${ACTIVE_SOCK}" ] && break
    sleep 0.05
done
if bash -euo pipefail -c "${CHECK_STALE_FN}"$'\n'"check_stale_socket \"\$1\"" _ "${ACTIVE_SOCK}" 2>/dev/null; then
    kill "${LISTENER_PID}" 2>/dev/null || true
    wait "${LISTENER_PID}" 2>/dev/null || true
    fail "check_stale_socket unexpectedly unlinked an active listening socket"
fi
kill "${LISTENER_PID}" 2>/dev/null || true
wait "${LISTENER_PID}" 2>/dev/null || true
rm -rf "${SOCK_TEST_DIR}"
trap - EXIT
pass "run-xen.sh check_stale_socket() handles stale, active, and non-socket paths cleanly"

if [ "${LIVE_MODE}" -eq 0 ]; then
    echo ""
    echo "All ${PASS_COUNT} static & dry-run Xen isolation checks PASSED."
    echo "Run '$0 --live' after provisioning images with './scripts/setup-xen-dev.sh' to execute live DomU crash/reboot fault-isolation tests."
    exit 0
fi

# ------------------------------------------------------------------------------
# 6. LIVE MODE: Fault-isolation proof against running ARM64 Xen Dom0
# ------------------------------------------------------------------------------
echo ""
echo "=== Starting LIVE Xen Fault-Isolation Test ==="

LIVE_DIR="$(mktemp -d)"
QEMU_BG_PID=""
COLLECTOR_PID=""
cleanup_live() {
    local status=$?
    trap - EXIT
    if [ -n "${COLLECTOR_PID}" ] && kill -0 "${COLLECTOR_PID}" 2>/dev/null; then
        kill -TERM "${COLLECTOR_PID}" 2>/dev/null || true
        wait "${COLLECTOR_PID}" 2>/dev/null || true
    fi
    if [ -n "${QEMU_BG_PID}" ] && kill -0 "${QEMU_BG_PID}" 2>/dev/null; then
        kill -TERM "${QEMU_BG_PID}" 2>/dev/null || true
        wait "${QEMU_BG_PID}" 2>/dev/null || true
    fi
    rm -rf "${LIVE_DIR}"
    exit "${status}"
}
trap cleanup_live EXIT INT TERM

if [ ! -f "${SSH_KEY}" ]; then
    fail "Dom0 SSH key not found at ${SSH_KEY} (run './scripts/setup-xen-dev.sh' first)"
fi

if [ "${AUTO_BOOT}" -eq 1 ]; then
    echo "Booting ARM64 QEMU Xen Main Unit in headless mode..."
    ./scripts/run-xen.sh --headless --ssh-port "${SSH_PORT}" --serial-log "${LIVE_DIR}/xen-serial.log" &
    QEMU_BG_PID=$!
fi

SSH_OPTS=(
    -i "${SSH_KEY}"
    -p "${SSH_PORT}"
    -o StrictHostKeyChecking=no
    -o UserKnownHostsFile=/dev/null
    -o ConnectTimeout=5
    -o BatchMode=yes
)
dom0_ssh() {
    ssh "${SSH_OPTS[@]}" "root@${SSH_HOST}" "$@"
}

echo "Waiting for Xen Dom0 SSH at root@${SSH_HOST}:${SSH_PORT}..."
READY=0
for _ in $(seq 1 90); do
    if dom0_ssh "xl list >/dev/null 2>&1"; then
        READY=1
        break
    fi
    sleep 2
done
[ "${READY}" -eq 1 ] || fail "Timed out waiting for Xen Dom0 SSH / xl toolstack"
pass "Connected to live ARM64 Xen Dom0"

# Verify hypervisor info & active domains
XL_LIST="$(dom0_ssh "xl list")"
echo "${XL_LIST}" | grep -q 'infotainment' || fail "infotainment DomU is not running in xl list"
echo "${XL_LIST}" | grep -q 'adas-stub' || fail "adas-stub DomU is not running in xl list"
pass "Verified Dom0, infotainment, and adas-stub are active under Xen"

# Start streaming adas-stub heartbeats from Dom0 via UDP listener on 10.43.0.254:9450 or xl console
HB_CAPTURE="${LIVE_DIR}/adas-live-heartbeats.log"
dom0_ssh "timeout 90 xl console adas-stub" > "${HB_CAPTURE}" 2>&1 &
COLLECTOR_PID=$!

echo "Collecting baseline adas-stub heartbeats (5s)..."
sleep 5

echo "Fault Injection #1: Graceful OTA/reboot of infotainment (xl reboot infotainment)..."
dom0_ssh "xl reboot infotainment"
sleep 8

echo "Fault Injection #2: Hard crash/kill of infotainment (xl destroy infotainment)..."
dom0_ssh "xl destroy infotainment || true"
sleep 4

echo "Recovering infotainment via starship-xen-domains / xl create..."
dom0_ssh "xl create /etc/xen/starship/infotainment.cfg"
sleep 5

kill -TERM "${COLLECTOR_PID}" 2>/dev/null || true
wait "${COLLECTOR_PID}" 2>/dev/null || true
COLLECTOR_PID=""

python3 - "${HB_CAPTURE}" "${MAX_GAP_MS}" <<'PY'
import re, sys

log_path = sys.argv[1]
max_gap_ms = int(sys.argv[2])

beats = []
pattern = re.compile(
    r"ADAS_HEARTBEAT seq=(\d+) uptime_ms=(\d+) delta_ms=(\d+) ts=(\d+) domain=adas-stub state=ACTIVE cpus=\S+ missed=(\d+)"
)
with open(log_path, "r", encoding="utf-8", errors="replace") as f:
    for line in f:
        m = pattern.search(line)
        if m:
            beats.append({
                "seq": int(m.group(1)),
                "uptime_ms": int(m.group(2)),
                "delta_ms": int(m.group(3)),
                "ts": int(m.group(4)),
                "missed": int(m.group(5)),
            })

if len(beats) < 10:
    sys.exit(f"Insufficient adas-stub heartbeats captured during fault injection ({len(beats)} < 10)")

max_observed_delta = 0
for prev, curr in zip(beats, beats[1:]):
    if curr["seq"] != prev["seq"] + 1:
        sys.exit(f"Non-monotonic adas-stub heartbeat sequence: {prev['seq']} -> {curr['seq']}")
    gap = curr["uptime_ms"] - prev["uptime_ms"]
    max_observed_delta = max(max_observed_delta, gap)
    if gap > max_gap_ms:
        sys.exit(f"adas-stub heartbeat gap {gap}ms exceeded limit {max_gap_ms}ms during infotainment fault!")
    if curr["missed"] != prev["missed"]:
        sys.exit(f"adas-stub reported missed heartbeat counter increment: {prev['missed']} -> {curr['missed']}")

print(
    f"[PASS] Live fault-isolation verified: {len(beats)} uninterrupted adas-stub heartbeats "
    f"across infotainment reboot + hard destroy (max gap: {max_observed_delta}ms <= {max_gap_ms}ms)"
)
PY
PASS_COUNT=$((PASS_COUNT + 1))

echo ""
echo "All ${PASS_COUNT} static + LIVE Xen fault-isolation checks PASSED."
