#!/bin/sh
set -eu

usage() {
    printf 'Usage: %s cluster|infotainment|both [--headless]\n' "$0"
    printf '       %s --headless (render both profiles offscreen)\n' "$0"
    printf '       %s cluster|both --protostar (start cluster [or both] and ProtoStar Bench)\n' "$0"
}

case "$#:${1:-}:${2:-}" in
    1:-h:|1:--help:)
        usage
        exit 0
        ;;
    1:--headless:)
        set -- both --headless
        ;;
    1:cluster:|1:infotainment:|1:both:|2:cluster:--headless|2:infotainment:--headless|2:both:--headless|2:cluster:--protostar|2:both:--protostar)
        ;;
    *)
        usage >&2
        exit 2
        ;;
esac

cd "$(dirname "$0")/.."
profile=$1

build() {
    cargo build --locked -p starshipd -p starship-compositor \
        -p starship-placeholder -p starship-vehicled "$@"
}

if [ "$profile" = infotainment ]; then
    build -p starship-api-examples
    vehicled_role=infotainment
else
    if [ "$profile" = both ]; then
        if [ "${2:-}" = --protostar ]; then
            build -p starship-shell -p starship-api-examples -p protostar-bench
        else
            build -p starship-shell -p starship-api-examples
        fi
    elif [ "${2:-}" = --protostar ]; then
        build -p starship-shell -p protostar-bench
    else
        build -p starship-shell
    fi
    vehicled_role=cluster
    if [ "${STARSHIP_ISOLATE_USERS:-0}" != 1 ] && [ -z "${STARSHIP_VEHICLE_POLICY+x}" ]; then
        export STARSHIP_VEHICLE_BENCH=${STARSHIP_VEHICLE_BENCH:-1}
    fi
fi

if [ "${STARSHIP_ISOLATE_USERS:-0}" != 1 ] && [ -z "${STARSHIP_API_EXAMPLES_QML+x}" ]; then
    if [ "$profile" = infotainment ] || [ "$profile" = both ]; then
        export STARSHIP_API_EXAMPLES_QML="$PWD/crates/starship-api-examples/qml/api_examples.qml"
    fi
fi

bin_dir=${CARGO_TARGET_DIR:-target}/debug
if [ "${2:-}" = --protostar ]; then
    if [ "$profile" = both ]; then
        exec "$bin_dir/protostar-bench" --both
    else
        exec "$bin_dir/protostar-bench" --cluster
    fi
fi

scratch=
vehicled_pid=
starshipd_pid=
cleanup() {
    status=$?
    trap - EXIT
    for pid in "$starshipd_pid" "$vehicled_pid"; do
        if [ -n "$pid" ]; then
            kill -TERM "$pid" 2>/dev/null || :
            wait "$pid" || :
        fi
    done
    if [ -n "$scratch" ]; then
        rm -rf "$scratch"
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if [ -z "${STARSHIP_VEHICLE_LOCAL_SOCKET:-}" ]; then
    scratch=$(mktemp -d)
    export STARSHIP_VEHICLE_LOCAL_SOCKET="$scratch/vehicle.sock"
fi

"$bin_dir/starship-vehicled" "$vehicled_role" &
vehicled_pid=$!

"$bin_dir/starshipd" "$@" &
starshipd_pid=$!
wait "$starshipd_pid"
