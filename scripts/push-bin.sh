#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

BIN="${1:?Usage: $0 <binary-name> [cluster|infotainment]}"
DEFAULT_VM_PROFILE=cluster
if [[ "${BIN}" == starship-api-examples || "${BIN}" == starship-example-widget ]]; then
    DEFAULT_VM_PROFILE=infotainment
fi
VM_PROFILE="${2:-${STARSHIP_QEMU_PROFILE:-${DEFAULT_VM_PROFILE}}}"
PROFILE="${CARGO_PROFILE:-debug}"
SSH_HOST="${STARSHIP_SSH_HOST:-root@127.0.0.1}"

case "${VM_PROFILE}" in
    cluster)
        DEFAULT_SSH_PORT="2222"
        ;;
    infotainment)
        DEFAULT_SSH_PORT="2223"
        ;;
    *)
        echo "Unsupported VM profile: ${VM_PROFILE} (expected cluster or infotainment)" >&2
        exit 2
        ;;
esac

SSH_PORT="${STARSHIP_SSH_PORT:-${DEFAULT_SSH_PORT}}"
SSH_KNOWN_HOSTS="${STARSHIP_SSH_KNOWN_HOSTS:-/dev/null}"
QEMU_ROOT="${STARSHIP_QEMU_ROOT:-.protostar/qemu}"
SSH_KEY="${STARSHIP_SSH_KEY:-${QEMU_ROOT}/id_ed25519}"
SSH_OPTS=(
    -p "${SSH_PORT}"
    -o StrictHostKeyChecking=no
    -o "UserKnownHostsFile=${SSH_KNOWN_HOSTS}"
)
if [ -n "${STARSHIP_SSH_CONFIG:-}" ]; then
    SSH_OPTS+=(-F "${STARSHIP_SSH_CONFIG}")
fi
if [ -f "${SSH_KEY}" ]; then
    SSH_OPTS+=(-i "${SSH_KEY}" -o IdentitiesOnly=yes)
fi

case "${BIN}" in
    starshipd|starship-compositor|starship-vehicled|starship-shell|starship-placeholder|starship-api-examples|starship-example-widget)
        ;;
    *)
        echo "Unsupported Starship binary: ${BIN}" >&2
        exit 2
        ;;
esac

INSTALL_BINS=("${BIN}")
if [ "${BIN}" = "starship-api-examples" ]; then
    INSTALL_BINS=(starship-example-widget "${BIN}")
fi
if [ "${BIN}" = "starship-example-widget" ]; then
    CARGO_ARGS=(-p starship-api-examples --bin starship-example-widget)
else
    CARGO_ARGS=(-p "${BIN}")
fi
case "${PROFILE}" in
    debug)
        ;;
    release)
        CARGO_ARGS+=(--release)
        ;;
    *)
        echo "Unsupported CARGO_PROFILE: ${PROFILE} (expected debug or release)" >&2
        exit 2
        ;;
esac

if [ "${BIN}" = "starshipd" ]; then
    CARGO_ARGS+=(--features dev-reload)
fi

QEMU_TARGET="${STARSHIP_QEMU_TARGET:-x86_64-unknown-linux-musl}"
if [ "${QEMU_TARGET}" = "host" ]; then
    cargo build --locked "${CARGO_ARGS[@]}"
    LOCAL_DIR="${CARGO_TARGET_DIR:-target}/${PROFILE}"
else
    ./scripts/build-alpine-musl.sh "${CARGO_ARGS[@]}"
    LOCAL_DIR="${CARGO_TARGET_DIR:-target}/${QEMU_TARGET}/${PROFILE}"
fi

# 1. Stage on the same overlay filesystem (/usr/local/bin)
STAGE=$(ssh "${SSH_OPTS[@]}" "${SSH_HOST}" \
    'mkdir -p /usr/local/bin/.staging && mktemp -d /usr/local/bin/.staging/push.XXXXXX')
cleanup() {
    ssh "${SSH_OPTS[@]}" "${SSH_HOST}" sh -s "${STAGE}" "${INSTALL_BINS[@]}" >/dev/null 2>&1 <<'EOF' || :
stage="$1"
shift
for binary do
    rm -f -- "${stage}/${binary}"
done
rmdir -- "${stage}"
EOF
}
trap cleanup EXIT
printf -v RSYNC_SSH ' %q' ssh "${SSH_OPTS[@]}"
SOURCES=("${INSTALL_BINS[@]/#/${LOCAL_DIR}/}")
rsync -az -e "${RSYNC_SSH# }" "${SOURCES[@]}" "${SSH_HOST}:${STAGE}/"

# 2. Set permissions, rename atomically, and restart only the affected component
ssh "${SSH_OPTS[@]}" "${SSH_HOST}" sh -s "${BIN}" "${STAGE}" "${INSTALL_BINS[@]}" <<'EOF'
set -eu
BIN="$1"
stage="$2"
shift 2
for binary do
    chown 0:0 "${stage}/${binary}"
    chmod 0755 "${stage}/${binary}"
    mv -f "${stage}/${binary}" "/usr/local/bin/${binary}"
done

restart_service() {
    svc="$1"
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        systemctl restart "${svc}"
    elif command -v rc-service >/dev/null 2>&1; then
        rc-service "${svc}" restart
    else
        echo "No supported service manager found to restart ${svc}" >&2
        exit 1
    fi
}

case "${BIN}" in
    starshipd|starship-compositor)
        restart_service starshipd
        ;;
    starship-vehicled)
        restart_service starship-vehicled
        ;;
    *)
        if [ "${BIN}" != "starship-example-widget" ]; then
            STARSHIP_RUNTIME_DIR=/run/starship /usr/local/bin/starshipd dev-reload "${BIN}"
        fi
        ;;
esac
EOF
