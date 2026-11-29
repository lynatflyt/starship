#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

BIN="${1:?Usage: $0 <binary-name> [cluster|infotainment]}"
VM_PROFILE="${2:-${STARSHIP_QEMU_PROFILE:-cluster}}"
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
if [ -f "${SSH_KEY}" ]; then
    SSH_OPTS+=(-i "${SSH_KEY}" -o IdentitiesOnly=yes)
fi

case "${BIN}" in
    starshipd|starship-compositor|starship-vehicled|starship-shell|starship-placeholder)
        ;;
    *)
        echo "Unsupported Starship binary: ${BIN}" >&2
        exit 2
        ;;
esac

CARGO_ARGS=(-p "${BIN}")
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
    LOCAL_BIN="${CARGO_TARGET_DIR:-target}/${PROFILE}/${BIN}"
else
    ./scripts/build-alpine-musl.sh "${CARGO_ARGS[@]}"
    LOCAL_BIN="${CARGO_TARGET_DIR:-target}/${QEMU_TARGET}/${PROFILE}/${BIN}"
fi

# 1. Stage on the same overlay filesystem (/usr/local/bin)
ssh "${SSH_OPTS[@]}" "${SSH_HOST}" "mkdir -p /usr/local/bin/.staging"
rsync -az -e "ssh ${SSH_OPTS[*]}" "${LOCAL_BIN}" "${SSH_HOST}:/usr/local/bin/.staging/${BIN}.new"

# 2. Set permissions, rename atomically, and restart only the affected component
ssh "${SSH_OPTS[@]}" "${SSH_HOST}" sh -s "${BIN}" <<'EOF'
set -eu
BIN="$1"
chmod 0755 "/usr/local/bin/.staging/${BIN}.new"
mv -f "/usr/local/bin/.staging/${BIN}.new" "/usr/local/bin/${BIN}"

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
        STARSHIP_RUNTIME_DIR=/run/starship /usr/local/bin/starshipd dev-reload "${BIN}"
        ;;
esac
EOF
