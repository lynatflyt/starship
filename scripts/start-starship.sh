#!/bin/sh
set -eu

usage() {
    printf 'Usage: %s cluster|infotainment|both [--headless]\n' "$0"
    printf '       %s --headless (render both profiles offscreen)\n' "$0"
    printf '       %s cluster --protostar (start the cluster and ProtoStar Bench)\n' "$0"
}

case "$#:${1:-}:${2:-}" in
    1:-h:|1:--help:)
        usage
        exit 0
        ;;
    1:--headless:)
        set -- both --headless
        ;;
    1:cluster:|1:infotainment:|1:both:|2:cluster:--headless|2:infotainment:--headless|2:both:--headless|2:cluster:--protostar)
        ;;
    *)
        usage >&2
        exit 2
        ;;
esac

cd "$(dirname "$0")/.."
profile=$1

build() {
    cargo build --locked -p starship-supervisor -p starship-compositor \
        -p starship-placeholder -p starship-vehicled "$@"
}

if [ "$profile" = infotainment ]; then
    build
else
    build -p starship-shell
    if [ "${STARSHIP_ISOLATE_USERS:-0}" != 1 ] && [ -z "${STARSHIP_VEHICLE_POLICY+x}" ]; then
        export STARSHIP_VEHICLE_BENCH=${STARSHIP_VEHICLE_BENCH:-1}
    fi
fi

if [ "${2:-}" = --protostar ]; then
    exec python3 scripts/protostar-sim.py serve --visualizer --cluster
fi

exec "${CARGO_TARGET_DIR:-target}/debug/starship-supervisor" "$@"
