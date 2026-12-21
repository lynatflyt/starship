#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

HARDENED_DIR="${REPO_ROOT}/deploy/cluster-hardened"
STRIP_LIST="${HARDENED_DIR}/prod-strip.list"

ROOTFS_DIR=""
OUTPUT_PATH=""
FORMAT="erofs"
DRY_RUN=0
ENABLE_VERITY=1
STAGE_OUT=""

usage() {
    cat <<'EOF'
Usage: build-cluster-ro.sh --rootfs-dir <DIR> --output <FILE> [options]

Builds a hardened, immutable read-only Starship Cluster rootfs image (EROFS
primary, SquashFS fallback), strips forbidden dev/SSH artifacts per
deploy/cluster-hardened/prod-strip.list, enforces Starship's UID/GID & socket
permissions (10001..10006), generates a deterministic SHA-256 manifest, and
optionally builds a dm-verity hash tree when veritysetup is installed.

Options:
  --rootfs-dir <DIR>     Staged cluster rootfs directory (required)
  --output <FILE>        Destination image path (required)
  --format <fmt>         Image format: erofs (default) or squashfs
  --strip-list <FILE>    Override strip policy file (default: deploy/cluster-hardened/prod-strip.list)
  --stage-out <DIR>      Export the hardened staged rootfs tree to DIR for inspection
  --no-verity            Skip dm-verity hash tree generation even if veritysetup is installed
  --dry-run              Run all stripping, validation, identity checks, and manifest generation
                         without requiring mkfs.erofs / mksquashfs
  -h, --help             Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --rootfs-dir)
            ROOTFS_DIR="${2:?Missing value for --rootfs-dir}"
            shift 2
            ;;
        --output)
            OUTPUT_PATH="${2:?Missing value for --output}"
            shift 2
            ;;
        --format)
            FORMAT="${2:?Missing value for --format}"
            shift 2
            ;;
        --strip-list)
            STRIP_LIST="${2:?Missing value for --strip-list}"
            shift 2
            ;;
        --stage-out)
            STAGE_OUT="${2:?Missing value for --stage-out}"
            shift 2
            ;;
        --no-verity)
            ENABLE_VERITY=0
            shift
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
            echo "Unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ -z "${ROOTFS_DIR}" ] || [ -z "${OUTPUT_PATH}" ]; then
    echo "Error: --rootfs-dir and --output are required." >&2
    usage >&2
    exit 2
fi

if [ ! -d "${ROOTFS_DIR}" ]; then
    echo "Error: --rootfs-dir does not exist or is not a directory: ${ROOTFS_DIR}" >&2
    exit 1
fi

if [ ! -f "${STRIP_LIST}" ]; then
    echo "Error: strip list not found: ${STRIP_LIST}" >&2
    exit 1
fi

case "${FORMAT}" in
    erofs|squashfs)
        ;;
    *)
        echo "Error: unsupported --format '${FORMAT}' (expected erofs or squashfs)" >&2
        exit 2
        ;;
esac

WORK_DIR="$(mktemp -d)"
cleanup() {
    rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

STAGE="${WORK_DIR}/rootfs"
mkdir -p "${STAGE}"
cp -a "${ROOTFS_DIR}/." "${STAGE}/"

echo "[1/7] Stripping forbidden dev/SSH/cloud artifacts per ${STRIP_LIST}..."

strip_relpath() {
    local pattern="$1"
    # Reject absolute paths or parent traversal
    case "${pattern}" in
        /*|*..*)
            echo "Error: unsafe deny-path pattern in strip list: ${pattern}" >&2
            exit 1
            ;;
    esac
    local matches=()
    shopt -s nullglob
    # shellcheck disable=SC2206
    matches=( ${STAGE}/${pattern} )
    shopt -u nullglob
    for item in "${matches[@]}"; do
        if [ -e "${item}" ] || [ -L "${item}" ]; then
            rm -rf "${item}"
            echo "  stripped: /${item#"${STAGE}/"}"
        fi
    done
}

DENY_PATHS=()
DENY_SERVICES=()
DENY_FEATURES=()
DENY_INITTAB=()

while IFS= read -r raw_line || [ -n "${raw_line}" ]; do
    line="${raw_line%%#*}"
    line="$(printf '%s' "${line}" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')"
    [ -z "${line}" ] && continue
    directive="${line%%:*}"
    value="${line#*:}"
    case "${directive}" in
        deny-path)
            DENY_PATHS+=("${value}")
            strip_relpath "${value}"
            ;;
        deny-service)
            DENY_SERVICES+=("${value}")
            strip_relpath "etc/init.d/${value}"
            strip_relpath "etc/runlevels/*/${value}"
            strip_relpath "etc/conf.d/${value}"
            ;;
        deny-feature)
            DENY_FEATURES+=("${value}")
            ;;
        deny-inittab)
            DENY_INITTAB+=("${value}")
            ;;
        allow-package|allow-service|deny-package)
            ;;
        *)
            echo "Warning: unrecognized directive '${directive}' in ${STRIP_LIST}" >&2
            ;;
    esac
done < "${STRIP_LIST}"

# Strip interactive login shells on serial/tty from /etc/inittab
if [ -f "${STAGE}/etc/inittab" ]; then
    for pat in "${DENY_INITTAB[@]}"; do
        sed -i "\|${pat}|d" "${STAGE}/etc/inittab"
    done
fi

# Lock root password in /etc/shadow so no password login is possible
if [ -f "${STAGE}/etc/shadow" ]; then
    sed -i 's/^root:[^:]*:/root:!:/' "${STAGE}/etc/shadow"
fi

# Eliminate writable /etc leaks (resolv.conf, mtab, stray .apk-new / *.dev files)
if [ -f "${STAGE}/etc/resolv.conf" ] && [ ! -L "${STAGE}/etc/resolv.conf" ]; then
    rm -f "${STAGE}/etc/resolv.conf"
    ln -s /run/resolv.conf "${STAGE}/etc/resolv.conf"
fi
if [ -f "${STAGE}/etc/mtab" ] && [ ! -L "${STAGE}/etc/mtab" ]; then
    rm -f "${STAGE}/etc/mtab"
    ln -s /proc/self/mounts "${STAGE}/etc/mtab"
fi
find "${STAGE}/etc" -type f \( -name '*.apk-new' -o -name '*.dev' -o -name '*~' \) -delete 2>/dev/null || true

echo "[2/7] Checking binaries for forbidden Cargo features (${DENY_FEATURES[*]:-none})..."
for bin_dir in "${STAGE}/usr/local/bin" "${STAGE}/usr/bin"; do
    [ -d "${bin_dir}" ] || continue
    for bin_file in "${bin_dir}/starshipd" "${bin_dir}/starship-vehicled" "${bin_dir}/starship-compositor" "${bin_dir}/starship-shell"; do
        [ -f "${bin_file}" ] || continue
        for feat in "${DENY_FEATURES[@]}"; do
            if grep -aFq "${feat}" "${bin_file}"; then
                echo "Error: forbidden Cargo feature marker '${feat}' detected in /${bin_file#"${STAGE}/"}!" >&2
                echo "       Rebuild starshipd in release mode WITHOUT --features ${feat}." >&2
                exit 1
            fi
        done
    done
done

echo "[3/7] Installing hardened cluster configs (fstab.ro, sysctl, starship-watchdog)..."
mkdir -p \
    "${STAGE}/etc/sysctl.d" \
    "${STAGE}/etc/init.d" \
    "${STAGE}/etc/runlevels/default" \
    "${STAGE}/etc/starship"

install -m 0644 "${HARDENED_DIR}/fstab.ro" "${STAGE}/etc/fstab"
install -m 0644 "${HARDENED_DIR}/sysctl-cluster.conf" "${STAGE}/etc/sysctl.d/99-starship-cluster.conf"
install -m 0755 "${HARDENED_DIR}/openrc/starship-watchdog" "${STAGE}/etc/init.d/starship-watchdog"
ln -snf /etc/init.d/starship-watchdog "${STAGE}/etc/runlevels/default/starship-watchdog"

if [ -f "${STAGE}/etc/init.d/starship-vehicled" ]; then
    ln -snf /etc/init.d/starship-vehicled "${STAGE}/etc/runlevels/default/starship-vehicled"
fi
if [ -f "${STAGE}/etc/init.d/starshipd" ]; then
    ln -snf /etc/init.d/starshipd "${STAGE}/etc/runlevels/default/starshipd"
fi

echo "[4/7] Enforcing Starship UID/GID identity table (10001..10006) & strict permissions..."
verify_group_entry() {
    local name="$1" expected_gid="$2"
    local group_file="${STAGE}/etc/group"
    [ -f "${group_file}" ] || return 0
    local actual_gid
    actual_gid="$(awk -F: -v n="${name}" '$1 == n { print $3 }' "${group_file}")"
    if [ "${actual_gid}" != "${expected_gid}" ]; then
        echo "Error: /etc/group mismatch for '${name}': expected GID ${expected_gid}, got '${actual_gid:-missing}'" >&2
        exit 1
    fi
}

verify_user_entry() {
    local name="$1" expected_uid="$2" expected_gid="$3"
    local passwd_file="${STAGE}/etc/passwd"
    [ -f "${passwd_file}" ] || return 0
    local line
    line="$(awk -F: -v n="${name}" '$1 == n { print $0 }' "${passwd_file}")"
    if [ -z "${line}" ]; then
        echo "Error: /etc/passwd missing required Starship account '${name}' (UID ${expected_uid})" >&2
        exit 1
    fi
    local uid gid shell
    uid="$(printf '%s' "${line}" | cut -d: -f3)"
    gid="$(printf '%s' "${line}" | cut -d: -f4)"
    shell="$(printf '%s' "${line}" | cut -d: -f7)"
    if [ "${uid}" != "${expected_uid}" ] || [ "${gid}" != "${expected_gid}" ]; then
        echo "Error: /etc/passwd mismatch for '${name}': expected ${expected_uid}:${expected_gid}, got ${uid}:${gid}" >&2
        exit 1
    fi
    if [ "${shell}" != "/sbin/nologin" ] && [ "${shell}" != "/bin/false" ]; then
        echo "Error: Starship service user '${name}' must use non-interactive shell (/sbin/nologin), got '${shell}'" >&2
        exit 1
    fi
}

verify_group_member() {
    local group_name="$1" member="$2"
    local group_file="${STAGE}/etc/group"
    [ -f "${group_file}" ] || return 0
    local members
    members="$(awk -F: -v g="${group_name}" '$1 == g { print $4 }' "${group_file}")"
    case ",${members}," in
        *",${member},"*)
            ;;
        *)
            echo "Error: user '${member}' must be a member of group '${group_name}' in /etc/group" >&2
            exit 1
            ;;
    esac
}

if [ -f "${STAGE}/etc/group" ]; then
    verify_group_entry "starship-userland" 10001
    verify_group_entry "starship-cluster-vehicled" 10002
    verify_group_entry "starship-cluster-ui" 10003
    verify_group_entry "starship-display" 10004
    verify_group_entry "starship-vehicle-clients" 10006
    verify_group_member "starship-vehicle-clients" "starship-cluster-vehicled"
    verify_group_member "starship-vehicle-clients" "starship-cluster-ui"
fi

if [ -f "${STAGE}/etc/passwd" ]; then
    verify_user_entry "starship-userland" 10001 10001
    verify_user_entry "starship-cluster-vehicled" 10002 10002
    verify_user_entry "starship-cluster-ui" 10003 10003
    verify_user_entry "starship-display" 10004 10004
fi

# Enforce strict permissions on policy, udev rules, services, and binaries
if [ -f "${STAGE}/etc/starship/vehicle-policy.json" ]; then
    chmod 0640 "${STAGE}/etc/starship/vehicle-policy.json"
    if [ "$(id -u)" -eq 0 ]; then
        chown 0:10006 "${STAGE}/etc/starship/vehicle-policy.json"
    fi
fi

for udev_path in "${STAGE}/etc/udev/rules.d/99-starship-protostar.rules" "${STAGE}/usr/lib/udev/rules.d/99-starship-protostar.rules" "${STAGE}/lib/udev/rules.d/99-starship-protostar.rules"; do
    if [ -f "${udev_path}" ]; then
        chmod 0644 "${udev_path}"
        if ! grep -q 'OWNER="10002"' "${udev_path}" || ! grep -q 'GROUP="10006"' "${udev_path}" || ! grep -q 'MODE="0600"' "${udev_path}"; then
            echo "Error: udev rule ${udev_path} does not enforce OWNER=10002, GROUP=10006, MODE=0600" >&2
            exit 1
        fi
    fi
done

if [ -f "${STAGE}/etc/init.d/starship-vehicled" ]; then
    chmod 0755 "${STAGE}/etc/init.d/starship-vehicled"
    if ! grep -q '0710' "${STAGE}/etc/init.d/starship-vehicled" || ! grep -q 'starship-vehicle-clients' "${STAGE}/etc/init.d/starship-vehicled"; then
        echo "Error: starship-vehicled init script must enforce 0710 / starship-vehicle-clients on /run/starship-vehicle" >&2
        exit 1
    fi
fi

if [ -f "${STAGE}/etc/init.d/starshipd" ]; then
    chmod 0755 "${STAGE}/etc/init.d/starshipd"
    if ! grep -q '0711' "${STAGE}/etc/init.d/starshipd"; then
        echo "Error: starshipd init script must enforce 0711 on /run/starship" >&2
        exit 1
    fi
fi

# Strip SUID/SGID bits and eliminate any world-writable files inside immutable rootfs
find "${STAGE}" -type f -perm /6000 -exec chmod u-s,g-s {} + 2>/dev/null || true
find "${STAGE}" -type f -perm -0002 -exec chmod o-w {} + 2>/dev/null || true
find "${STAGE}/etc" -type d -perm -0002 -exec chmod o-w {} + 2>/dev/null || true

echo "[5/7] Running post-strip fail-closed verification gate..."
for pattern in "${DENY_PATHS[@]}"; do
    shopt -s nullglob
    # shellcheck disable=SC2206
    leftovers=( ${STAGE}/${pattern} )
    shopt -u nullglob
    for item in "${leftovers[@]}"; do
        if [ -e "${item}" ] || [ -L "${item}" ]; then
            echo "Error: forbidden artifact survived stripping: /${item#"${STAGE}/"}" >&2
            exit 1
        fi
    done
done

if [ -f "${STAGE}/etc/inittab" ]; then
    for pat in "${DENY_INITTAB[@]}"; do
        if grep -q "${pat}" "${STAGE}/etc/inittab"; then
            echo "Error: forbidden interactive login entry '${pat}' survived in /etc/inittab" >&2
            exit 1
        fi
    done
fi

if [ -n "${STAGE_OUT}" ]; then
    rm -rf "${STAGE_OUT}"
    mkdir -p "${STAGE_OUT}"
    cp -a "${STAGE}/." "${STAGE_OUT}/"
    echo "  exported hardened staging tree to ${STAGE_OUT}"
fi

echo "[6/7] Generating deterministic SHA-256 rootfs manifest..."
mkdir -p "$(dirname "${OUTPUT_PATH}")"
MANIFEST_PATH="${OUTPUT_PATH}.sha256.manifest"
(
    cd "${STAGE}"
    find . -type f | LC_ALL=C sort | while IFS= read -r rel; do
        sha256sum "${rel#./}"
    done
) > "${MANIFEST_PATH}"
MANIFEST_DIGEST="$(sha256sum "${MANIFEST_PATH}" | awk '{print $1}')"
echo "  manifest: ${MANIFEST_PATH} (sha256=${MANIFEST_DIGEST})"

echo "[7/7] Packaging read-only cluster rootfs image (${FORMAT})..."
RESOLVED_FORMAT="${FORMAT}"
BUILD_CMD=()
if [ "${FORMAT}" = "erofs" ]; then
    if command -v mkfs.erofs >/dev/null 2>&1; then
        BUILD_CMD=(mkfs.erofs -zlz4hc,9 -T "${SOURCE_DATE_EPOCH:-0}" "${OUTPUT_PATH}" "${STAGE}")
    elif command -v mksquashfs >/dev/null 2>&1; then
        echo "Warning: mkfs.erofs not found; falling back to squashfs via mksquashfs." >&2
        RESOLVED_FORMAT="squashfs"
        BUILD_CMD=(mksquashfs "${STAGE}" "${OUTPUT_PATH}" -comp xz -noappend -no-exports -all-time "${SOURCE_DATE_EPOCH:-0}")
    elif [ "${DRY_RUN}" -eq 1 ]; then
        BUILD_CMD=(mkfs.erofs -zlz4hc,9 -T "${SOURCE_DATE_EPOCH:-0}" "${OUTPUT_PATH}" "${STAGE}")
    else
        echo "Error: neither mkfs.erofs (erofs-utils) nor mksquashfs (squashfs-tools) is installed." >&2
        exit 1
    fi
else
    if command -v mksquashfs >/dev/null 2>&1 || [ "${DRY_RUN}" -eq 1 ]; then
        BUILD_CMD=(mksquashfs "${STAGE}" "${OUTPUT_PATH}" -comp xz -noappend -no-exports -all-time "${SOURCE_DATE_EPOCH:-0}")
    else
        echo "Error: mksquashfs (squashfs-tools) is not installed." >&2
        exit 1
    fi
fi

if [ "${DRY_RUN}" -eq 1 ]; then
    echo "DRY-RUN: would execute (${RESOLVED_FORMAT}):"
    printf '  %q' "${BUILD_CMD[@]}"
    printf '\n'
    if [ "${ENABLE_VERITY}" -eq 1 ]; then
        if command -v veritysetup >/dev/null 2>&1; then
            echo "DRY-RUN: would generate dm-verity hash tree:"
            printf '  veritysetup format %q %q\n' "${OUTPUT_PATH}" "${OUTPUT_PATH}.verity"
        else
            echo "DRY-RUN: veritysetup not installed (dm-verity step would be skipped)."
        fi
    fi
    echo "Cluster read-only rootfs dry-run complete."
    exit 0
fi

rm -f "${OUTPUT_PATH}"
"${BUILD_CMD[@]}"
sha256sum "${OUTPUT_PATH}" > "${OUTPUT_PATH}.sha256"
echo "  built ${RESOLVED_FORMAT} image: ${OUTPUT_PATH} ($(wc -c < "${OUTPUT_PATH}") bytes)"

if [ "${ENABLE_VERITY}" -eq 1 ]; then
    if command -v veritysetup >/dev/null 2>&1; then
        VERITY_HASH_IMG="${OUTPUT_PATH}.verity"
        VERITY_META="${OUTPUT_PATH}.roothash"
        rm -f "${VERITY_HASH_IMG}" "${VERITY_META}"
        veritysetup format "${OUTPUT_PATH}" "${VERITY_HASH_IMG}" | tee "${VERITY_META}"
        ROOT_HASH="$(awk '/^Root hash:/ {print $3}' "${VERITY_META}")"
        echo "  generated dm-verity hash tree: ${VERITY_HASH_IMG} (root_hash=${ROOT_HASH})"
    else
        echo "  note: veritysetup not installed; skipping dm-verity hash tree generation."
    fi
fi

echo "Cluster read-only rootfs build complete: ${OUTPUT_PATH}"
