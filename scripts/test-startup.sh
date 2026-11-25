#!/bin/sh
set -eu

bin_dir=${1:-target/debug}
scratch=$(mktemp -d)
cluster_pid=
infotainment_pid=
both_pid=
cleanup() {
    status=$?
    trap - EXIT
    for pid in "$cluster_pid" "$infotainment_pid" "$both_pid"; do
        if [ -n "$pid" ]; then
            kill "$pid" 2>/dev/null || :
            wait "$pid" || :
        fi
    done
    if [ "$status" -ne 0 ]; then
        for log in "$scratch"/*.log; do
            printf '\n%s\n' "$log" >&2
            tail -60 "$log" >&2
        done
    fi
    rm -rf "$scratch"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

wait_for_file() {
    path=$1
    for _ in $(seq 1 300); do
        if [ -s "$path" ]; then
            return 0
        fi
        sleep 0.1
    done
    echo "Timed out waiting for $path" >&2
    return 1
}

wait_for_applet() {
    marker=$1
    previous=$2
    for _ in $(seq 1 160); do
        if [ -s "$marker" ]; then
            current=$(cat "$marker" 2>/dev/null || :)
            if [ -n "$current" ] && [ "$current" != "$previous" ]; then
                echo "$current"
                return 0
            fi
        fi
        sleep 0.1
    done
    echo "No replacement frame at $marker" >&2
    return 1
}

runtime_mode=700
cluster_policy=${STARSHIP_VEHICLE_POLICY:-}
if [ "${STARSHIP_ISOLATE_USERS:-0}" = 1 ]; then
    runtime_mode=711
    chmod 711 "$scratch"
    # The service UID must be able to read the fixture even in a private checkout.
    cluster_policy=$scratch/vehicle-policy.json
    cp "$(dirname "$0")/../config/cluster-vehicle-policy.json" "$cluster_policy"
    chmod 644 "$cluster_policy"
fi
mkdir -m "$runtime_mode" "$scratch/cluster" "$scratch/infotainment"
(
    if [ -n "$cluster_policy" ]; then export STARSHIP_VEHICLE_POLICY="$cluster_policy"; fi
    exec env STARSHIP_RUNTIME_DIR="$scratch/cluster" "$bin_dir/starship-supervisor" cluster --headless
) >"$scratch/cluster.log" 2>&1 &
cluster_pid=$!
(
    if [ "$runtime_mode" = 711 ]; then unset STARSHIP_VEHICLE_POLICY; fi
    exec env STARSHIP_RUNTIME_DIR="$scratch/infotainment" "$bin_dir/starship-supervisor" infotainment --headless
) >"$scratch/infotainment.log" 2>&1 &
infotainment_pid=$!

wait_for_file "$scratch/cluster/ready"
wait_for_file "$scratch/infotainment/ready"
cluster_run=$(find "$scratch/cluster" -type d -name 'starship-*')
infotainment_run=$(find "$scratch/infotainment" -type d -name 'starship-*')
if [ "${STARSHIP_ISOLATE_USERS:-0}" = 1 ]; then
    python3 - "$cluster_run" "$infotainment_run" <<'PY'
from pathlib import Path
import stat
import subprocess
import sys

cluster, infotainment = map(Path, sys.argv[1:])
for runtime, daemon_uid in ((cluster, 10002), (infotainment, 10005)):
    endpoint = (runtime / "vehicle/vehicle.sock").stat()
    assert (endpoint.st_uid, endpoint.st_gid, stat.S_IMODE(endpoint.st_mode)) == (daemon_uid, 10006, 0o660)

for runtime, role, uid in ((cluster, "main", 10003), (cluster, "status", 10001),
                           (infotainment, "main", 10001), (infotainment, "settings", 10001)):
    pid = (runtime / "display" / f"presented-{role}").read_text().strip()
    process = Path(f"/proc/{pid}")
    assert process.stat().st_uid == uid
    capabilities = next(line for line in (process / "status").read_text().splitlines() if line.startswith("CapEff:"))
    assert int(capabilities.split()[1], 16) == 0

probe = """
import json, socket, struct, sys
path, expected = sys.argv[1:]
with socket.socket(socket.AF_UNIX) as stream:
    stream.settimeout(2)
    try:
        stream.connect(path)
    except PermissionError:
        assert expected == 'filesystem'
    else:
        assert expected != 'filesystem'
        payload = json.dumps({'version': 1, 'message': {'kind': 'get_state'}}).encode()
        try:
            stream.sendall(struct.pack('>I', len(payload)) + payload)
            with stream.makefile('rb') as data:
                header = data.read(4)
                if header:
                    response = json.loads(data.read(struct.unpack('>I', header)[0]))
                    assert response['message']['kind'] == 'state'
                    assert response['message']['state']['cluster_connected']
                    assert expected == 'state'
                else:
                    assert expected == 'policy'
        except (ConnectionResetError, BrokenPipeError):
            assert expected == 'policy'
"""

def check(uid, gid, path, outcome):
    subprocess.run([sys.executable, "-c", probe, path, outcome], check=True,
                   user=uid, group=gid, extra_groups=[])

check(10003, 10006, cluster / "vehicle/vehicle.sock", "state")
check(10001, 10001, cluster / "vehicle/vehicle.sock", "filesystem")
check(10001, 10006, cluster / "vehicle/vehicle.sock", "policy")
check(10003, 10006, infotainment / "vehicle/vehicle.sock", "policy")
check(10001, 10001, cluster / "display/main", "filesystem")
print("Isolated applet UIDs, socket ownership, filesystem denial and Vehicled policy verified.")
PY
    cluster_run=$cluster_run/display
    infotainment_root=$infotainment_run
    infotainment_run=$infotainment_run/display
else
    infotainment_root=$infotainment_run
fi
test -s "$cluster_run/presented-main"
test ! -e "$cluster_run/presented-settings"
test -s "$infotainment_run/presented-settings"
main_pid=$(cat "$infotainment_run/presented-main")
status_pid=$(cat "$infotainment_run/presented-status")

kill -KILL "$status_pid"
status_pid=$(wait_for_applet "$infotainment_run/presented-status" "$status_pid")
wait_for_file "$scratch/infotainment/ready"
kill -KILL "$status_pid"
status_pid=$(wait_for_applet "$infotainment_run/presented-status" "$status_pid")
wait_for_file "$scratch/infotainment/ready"
kill -KILL "$status_pid"

wait_for_file "$infotainment_run/failed-status"
for _ in $(seq 1 30); do
    if grep -q 'Applet retries exhausted' "$scratch/infotainment.log"; then
        break
    fi
    sleep 0.1
done
grep -q 'Applet retries exhausted' "$scratch/infotainment.log"
test ! -e "$scratch/infotainment/ready"
test -s "$scratch/cluster/ready"
test "$(cat "$infotainment_run/presented-main")" = "$main_pid"
kill -0 "$main_pid"

kill -TERM "$infotainment_pid"
wait "$infotainment_pid"
infotainment_pid=
test ! -e "$infotainment_root"
if kill -0 "$main_pid" 2>/dev/null; then
    echo "Infotainment left its main applet running" >&2
    exit 1
fi

echo "Both profiles presented. Status bar restarted in place and exhausted retries without disrupting cluster or main content."

kill -TERM "$cluster_pid"
wait "$cluster_pid"
cluster_pid=

mkdir -m "$runtime_mode" "$scratch/both"
(
    if [ -n "$cluster_policy" ]; then export STARSHIP_VEHICLE_POLICY="$cluster_policy"; fi
    exec env STARSHIP_RUNTIME_DIR="$scratch/both" "$bin_dir/starship-supervisor" --headless
) >"$scratch/both.log" 2>&1 &
both_pid=$!

for _ in $(seq 1 300); do
    both_run=$(find "$scratch/both" -mindepth 1 -maxdepth 1 -type d -name 'starship-*' -print -quit)
    if [ -n "$both_run" ]; then break; fi
    sleep 0.1
done
test -n "$both_run"
wait_for_file "$both_run/cluster/ready"
wait_for_file "$both_run/infotainment/ready"

kill -TERM "$both_pid"
wait "$both_pid"
both_pid=
test ! -e "$both_run"
echo "One headless session started both profiles and removed their runtime directories on shutdown."
