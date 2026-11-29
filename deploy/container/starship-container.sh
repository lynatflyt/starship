#!/bin/sh
set -eu

profile=${1:?Usage: starship-container <cluster|infotainment> [args...]}
shift

case "$profile" in
    cluster)
        vehicled_uid=10002
        ;;
    infotainment)
        vehicled_uid=10005
        ;;
    *)
        echo "Unsupported container profile: $profile" >&2
        exit 2
        ;;
esac

vehicle_dir=/run/starship/vehicle
install -d -m 0700 -o "$vehicled_uid" -g 10006 "$vehicle_dir"
export STARSHIP_VEHICLE_LOCAL_SOCKET="$vehicle_dir/vehicle.sock"
export STARSHIP_VEHICLE_LOCAL_GROUP_ONLY=1

vehicled_pid=
starshipd_pid=
cleanup() {
    for pid in "$starshipd_pid" "$vehicled_pid"; do
        if [ -n "$pid" ]; then
            kill -TERM "$pid" 2>/dev/null || :
        fi
    done
    for pid in "$starshipd_pid" "$vehicled_pid"; do
        if [ -n "$pid" ]; then
            wait "$pid" 2>/dev/null || :
        fi
    done
}
trap cleanup EXIT INT TERM

setpriv --reuid="$vehicled_uid" --regid=10006 --clear-groups --no-new-privs \
    env XDG_RUNTIME_DIR="$vehicle_dir" \
    /usr/local/bin/starship-vehicled "$profile" &
vehicled_pid=$!

if [ "$profile" = infotainment ]; then
    unset STARSHIP_VEHICLE_POLICY STARSHIP_VEHICLE_BENCH STARSHIP_PROTOSTAR_DEVICE STARSHIP_VEHICLE_BOARD_SOCKET
fi

/usr/local/bin/starshipd "$profile" "$@" &
starshipd_pid=$!

wait "$starshipd_pid"
