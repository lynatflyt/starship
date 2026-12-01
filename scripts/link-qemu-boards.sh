#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

qemu_root="${STARSHIP_QEMU_ROOT:-.protostar/qemu}"
cluster_port="${STARSHIP_QEMU_CLUSTER_SSH_PORT:-${STARSHIP_QEMU_SSH_PORT:-2222}}"
radio_port="${STARSHIP_QEMU_INFOTAINMENT_SSH_PORT:-${STARSHIP_QEMU_SSH_PORT:-2223}}"
widget_socket=/run/starship/widget-board.sock
vehicle_socket=/run/starship-vehicle/board.sock
guest=root@127.0.0.1
ssh_options=(
    -i "${STARSHIP_SSH_KEY:-${qemu_root}/id_ed25519}" -o IdentitiesOnly=yes
    -o BatchMode=yes -o ConnectTimeout=3 -o ExitOnForwardFailure=yes
    -o StrictHostKeyChecking=no -o "UserKnownHostsFile=${STARSHIP_SSH_KNOWN_HOSTS:-/dev/null}"
    -o LogLevel=ERROR
)
if [ -n "${STARSHIP_SSH_CONFIG:-}" ]; then
    ssh_options+=(-F "${STARSHIP_SSH_CONFIG}")
fi

work_dir=$(mktemp -d)
cluster_pid=
radio_pid=
cleanup() {
    for pid in "${radio_pid}" "${cluster_pid}"; do
        if [ -n "${pid}" ]; then
            kill "${pid}" 2>/dev/null || :
            wait "${pid}" 2>/dev/null || :
        fi
    done
    rm -rf "${work_dir}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

wait_for_guest() {
    local port="$1" check="$2"
    for _ in $(seq 1 60); do
        if ssh "${ssh_options[@]}" -p "${port}" "${guest}" "${check}" 2>/dev/null; then
            return
        fi
        sleep 1
    done
    echo "Board link prerequisites are unavailable on SSH port ${port}" >&2
    return 1
}

wait_for_guest "${cluster_port}" "test -S ${widget_socket} && test -S ${vehicle_socket}"
wait_for_guest "${radio_port}" "test -d /run/starship && test -d /run/starship-vehicle"

ssh "${ssh_options[@]}" -p "${radio_port}" "${guest}" "sh -s" <<'EOF'
set -eu
for path in /run/starship/widget-board.sock /run/starship-vehicle/board.sock; do
    if [ -S "$path" ] && ! awk -v path="$path" '$8 == path { found = 1 } END { exit !found }' /proc/net/unix; then
        rm -- "$path"
    fi
done
EOF

ssh "${ssh_options[@]}" -o StreamLocalBindUnlink=yes -p "${cluster_port}" -N \
    -L "${work_dir}/widget.sock:${widget_socket}" \
    -L "${work_dir}/vehicle.sock:${vehicle_socket}" "${guest}" &
cluster_pid=$!

# Both remote listeners are root-owned. Only Vehicled needs group access.
ssh "${ssh_options[@]}" -p "${radio_port}" -N \
    -R "${widget_socket}:${work_dir}/widget.sock" \
    -R "${vehicle_socket}:${work_dir}/vehicle.sock" "${guest}" &
radio_pid=$!
wait_for_guest "${radio_port}" "test -S ${widget_socket} && test -S ${vehicle_socket} &&
    chgrp 10006 ${vehicle_socket} && chmod 0660 ${vehicle_socket}"
echo "Cluster widget and vehicle sockets linked to infotainment"
wait -n "${cluster_pid}" "${radio_pid}"
