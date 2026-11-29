#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
bin_dir=${1:-target/debug}
scratch=$(mktemp -d)
vehicled_pid=
cluster_pid=
simulator_pid=
cleanup() {
    status=$?
    trap - EXIT
    for pid in "$simulator_pid" "$cluster_pid" "$vehicled_pid"; do
        if [ -n "$pid" ]; then
            kill -TERM "$pid" 2>/dev/null || :
            wait "$pid" || :
        fi
    done
    if [ "$status" -ne 0 ]; then
        tail -40 "$scratch/vehicled.log" "$scratch/cluster.log" "$scratch/simulator.log" >&2 || :
    fi
    rm -rf "$scratch"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

wait_for_ui() {
    for _ in $(seq 1 200); do
        if grep -F "Cluster vehicle UI:" "$scratch/cluster.log" | tail -1 | grep -Fq -- "$1"; then
            return
        fi
        sleep 0.1
    done
    echo "Timed out waiting for cluster UI: $1" >&2
    return 1
}

wait_for_socket() {
    for _ in $(seq 1 100); do
        if [ -S "$1" ]; then
            return
        fi
        sleep 0.05
    done
    echo "Timed out waiting for socket: $1" >&2
    return 1
}

simulator() {
    python3 scripts/protostar-sim.py --directory "$scratch/host" "$@"
}

mkdir -m 700 "$scratch/runtime"
STARSHIP_VEHICLE_LOCAL_SOCKET="$scratch/vehicle.sock" \
    STARSHIP_PROTOSTAR_DEVICE="$scratch/host/device/adapter.tty" \
    STARSHIP_VEHICLE_BENCH=1 \
    "$bin_dir/starship-vehicled" cluster >"$scratch/vehicled.log" 2>&1 &
vehicled_pid=$!
wait_for_socket "$scratch/vehicle.sock"

STARSHIP_RUNTIME_DIR="$scratch/runtime" \
    STARSHIP_VEHICLE_LOCAL_SOCKET="$scratch/vehicle.sock" \
    STARSHIP_TRACE_VEHICLE_UI=1 \
    "$bin_dir/starshipd" cluster --headless >"$scratch/cluster.log" 2>&1 &
cluster_pid=$!
wait_for_ui "Adapter disconnected |  | — | Door status unavailable | Vehicle source unavailable"
test -S "$scratch/vehicle.sock"
test ! -e "$scratch/host/device/adapter.tty"

python3 scripts/protostar-sim.py --directory "$scratch/host" serve --door open --speed 0 --fragment-packets >"$scratch/simulator.log" 2>&1 &
simulator_pid=$!
wait_for_ui "Listen-only | 0.00 km/h | Driver door open | Vehicle source ready | 0 rpm | Driver door unlocked"
simulator set --door closed --speed 27.35 --rpm 2750 --lock locked
wait_for_ui "Listen-only | 27.35 km/h | Driver door closed | Vehicle source ready | 2750 rpm | Driver door locked"
simulator set --pause-speed
simulator set --rpm 3050
wait_for_ui "Listen-only | Speed stale | Driver door closed | Vehicle source ready | 3050 rpm | Driver door locked"
simulator set --speed 41
wait_for_ui "Listen-only | 41.00 km/h | Driver door closed | Vehicle source ready | 3050 rpm | Driver door locked"
simulator set --speed 27.35
simulator set --resume-speed
wait_for_ui "Listen-only | 27.35 km/h | Driver door closed"
simulator set --source-down
wait_for_ui "Listen-only | — | Door status unavailable | Vehicle source unavailable | Engine speed unavailable | Driver lock unavailable"
simulator set --source-up
wait_for_ui "Listen-only | 27.35 km/h | Driver door closed | Vehicle source ready | 3050 rpm | Driver door locked"

for fault in crc gap payload oversize; do
    sessions=$(grep -c 'ProtoStar HELLO received' "$scratch/simulator.log")
    simulator set --fault "$fault"
    for _ in $(seq 1 50); do
        if [ "$(grep -c 'ProtoStar HELLO received' "$scratch/simulator.log")" -gt "$sessions" ]; then
            break
        fi
        sleep 0.1
    done
    test "$(grep -c 'ProtoStar HELLO received' "$scratch/simulator.log")" -gt "$sessions"
    wait_for_ui "Listen-only | 27.35 km/h | Driver door closed"
done
grep -Fq 'ProtoStar resync: invalid packet framing or CRC' "$scratch/vehicled.log"
grep -Fq 'ProtoStar resync: ProtoStar sequence gap' "$scratch/vehicled.log"
grep -Fq 'ProtoStar resync: invalid value for doors.driver.ajar' "$scratch/vehicled.log"
grep -Fq 'ProtoStar resync: oversize packet' "$scratch/vehicled.log"
simulator set --link-down
wait_for_ui "Adapter disconnected"
simulator set --link-up
wait_for_ui "Listen-only | 27.35 km/h | Driver door closed"

kill -TERM "$simulator_pid"
wait "$simulator_pid"
simulator_pid=
wait_for_ui "Adapter disconnected"
test ! -e "$scratch/host/device/adapter.tty"

python3 scripts/protostar-sim.py --directory "$scratch/host" serve --door open --speed 3 >>"$scratch/simulator.log" 2>&1 &
simulator_pid=$!
wait_for_ui "Listen-only | 3.00 km/h | Driver door open"
test "$(grep -c 'Started starship-shell in main zone' "$scratch/cluster.log")" -eq 1

echo "ProtoStar UI passed startup without adapter, attach, fragmented packets, updates, staleness, source loss, resync, and reattach."
