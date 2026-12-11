#!/bin/sh
set -eu

usage() {
    printf 'Usage: %s cluster|infotainment|both [--headless]\n' "$0"
    printf '       %s --headless (render both profiles offscreen)\n' "$0"
    printf '       %s cluster|both --protostar (start cluster [or both] and ProtoStar Bench)\n' "$0"
    printf '       %s infotainment|both --iphone-sim (also auto-launch iPhone Bench GUI)\n' "$0"
}

case "$#:${1:-}:${2:-}" in
    1:-h:|1:--help:)
        usage
        exit 0
        ;;
    1:--headless:)
        set -- both --headless
        ;;
    1:cluster:|1:infotainment:|1:both:|2:cluster:--headless|2:infotainment:--headless|2:both:--headless|2:cluster:--protostar|2:both:--protostar|2:infotainment:--iphone-sim|2:both:--iphone-sim)
        ;;
    *)
        usage >&2
        exit 2
        ;;
esac

cd "$(dirname "$0")/.."
profile=$1
mode_flag=${2:-}

build() {
    cargo build --locked -p starshipd -p starship-compositor \
        -p starship-placeholder -p starship-vehicled "$@"
}

run_phoned=0
run_iphone_sim=0
if [ "$mode_flag" = --iphone-sim ]; then
    run_iphone_sim=1
fi

if [ "$profile" = infotainment ]; then
    if [ "$run_iphone_sim" = 1 ]; then
        build -p starship-api-examples -p starship-phoned -p iphone-sim
    else
        build -p starship-api-examples -p starship-phoned
    fi
    vehicled_role=infotainment
    run_phoned=1
else
    if [ "$profile" = both ]; then
        run_phoned=1
        if [ "$mode_flag" = --protostar ]; then
            build -p starship-shell -p starship-api-examples -p starship-phoned -p protostar-bench
        elif [ "$run_iphone_sim" = 1 ]; then
            build -p starship-shell -p starship-api-examples -p starship-phoned -p iphone-sim
        else
            build -p starship-shell -p starship-api-examples -p starship-phoned
        fi
    elif [ "$mode_flag" = --protostar ]; then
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
if [ "$mode_flag" = --protostar ]; then
    if [ "$profile" = both ]; then
        exec "$bin_dir/protostar-bench" --both
    else
        exec "$bin_dir/protostar-bench" --cluster
    fi
fi

sim_dir="${STARSHIP_IPHONE_SIM_DIR:-$PWD/.iphone-sim}"
use_sim_netns=0
if [ "$run_phoned" = 1 ] \
    && [ "${STARSHIP_ISOLATE_USERS:-0}" != 1 ] \
    && [ "${STARSHIP_HOST_PHONE:-0}" != 1 ] \
    && [ "${STARSHIP_SIM_NETNS:-1}" != 0 ]; then
    if command -v pasta >/dev/null 2>&1 || command -v slirp4netns >/dev/null 2>&1; then
        if command -v unshare >/dev/null 2>&1; then
            use_sim_netns=1
        fi
    else
        printf '[starship] Tip: install `passt` (pasta) or `slirp4netns` to enable isolated local internet toggling via iPhone Bench.\n' >&2
    fi
fi

scratch=
vehicled_pid=
iphone_sim_pid=
phoned_pid=
starshipd_pid=
netns_pid=
cleanup() {
    status=$?
    trap - EXIT
    for pid in "$starshipd_pid" "$phoned_pid" "$netns_pid" "$iphone_sim_pid" "$vehicled_pid"; do
        if [ -n "$pid" ]; then
            kill -TERM "$pid" 2>/dev/null || :
            wait "$pid" || :
        fi
    done
    if [ "$use_sim_netns" = 1 ]; then
        rm -f "$sim_dir/netns.pid"
    fi
    if [ -n "$scratch" ]; then
        rm -rf "$scratch"
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if [ -z "${STARSHIP_VEHICLE_LOCAL_SOCKET:-}" ] || [ "$run_phoned" = 1 ]; then
    scratch=$(mktemp -d)
fi
if [ -z "${STARSHIP_VEHICLE_LOCAL_SOCKET:-}" ]; then
    export STARSHIP_VEHICLE_LOCAL_SOCKET="$scratch/vehicle.sock"
fi

# Launch iphone-sim in the HOST network namespace so pasta/slirp4netns can bridge host WAN.
if [ "$run_iphone_sim" = 1 ]; then
    mkdir -p "$sim_dir"
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && [ "${QT_QPA_PLATFORM:-}" != "offscreen" ]; then
        "$bin_dir/iphone-sim" --dir "$sim_dir" gui &
    else
        "$bin_dir/iphone-sim" --dir "$sim_dir" serve &
    fi
    iphone_sim_pid=$!
    # Give iphone-sim a moment to bind its PTY, usbmuxd socket, and private dbus-daemon.
    i=0
    while [ "$i" -lt 40 ]; do
        if [ -e "$sim_dir/gnss.tty" ] && [ -S "$sim_dir/usbmuxd.sock" ] && [ -S "$sim_dir/bluez.bus" ]; then
            break
        fi
        sleep 0.1
        i=$((i + 1))
    done
fi

if [ "$run_phoned" = 1 ]; then
    if [ -z "${STARSHIP_PHONE_LOCAL_SOCKET:-}" ]; then
        export STARSHIP_PHONE_LOCAL_SOCKET="$scratch/phone.sock"
    fi
    if [ -z "${STARSHIP_LOCATION_LOCAL_SOCKET:-}" ]; then
        export STARSHIP_LOCATION_LOCAL_SOCKET="$scratch/location.sock"
    fi
    # In local desktop dev, default starship-phoned to the local .iphone-sim endpoints
    # (auto-connects whenever `make iphone-sim` is running; set STARSHIP_HOST_PHONE=1
    # to talk directly to host BlueZ/usbmuxd/GNSS instead).
    if [ "${STARSHIP_ISOLATE_USERS:-0}" != 1 ] && [ "${STARSHIP_HOST_PHONE:-0}" != 1 ]; then
        export STARSHIP_GNSS_DEVICE="${STARSHIP_GNSS_DEVICE:-$sim_dir/gnss.tty}"
        export USBMUXD_SOCKET_ADDRESS="${USBMUXD_SOCKET_ADDRESS:-UNIX:$sim_dir/usbmuxd.sock}"
        export STARSHIP_BLUEZ_BUS="${STARSHIP_BLUEZ_BUS:-unix:path=$sim_dir/bluez.bus}"
    fi
fi

if [ "$use_sim_netns" = 1 ]; then
    mkdir -p "$sim_dir"
    export STARSHIP_TETHER_IFACE="${STARSHIP_TETHER_IFACE:-tap0}"
    # Run Starship daemons inside an unprivileged user+net namespace keeping our real UID.
    # `iphone-sim` watches `$sim_dir/netns.pid` and attaches/detaches `pasta` or `slirp4netns`
    # to toggle real `tap0` + 0.0.0.0/0 WAN connectivity without affecting the host.
    if [ "$mode_flag" = --iphone-sim ]; then
        set -- "$profile"
    fi
    unshare --user --map-current-user --keep-caps --net /bin/sh -c '
        set -eu
        bin_dir=$1; shift
        vehicled_role=$1; shift
        sim_dir=$1; shift
        ip link set lo up 2>/dev/null || :
        printf "%s\n" "$$" > "$sim_dir/netns.pid"
        v_pid=""
        p_pid=""
        s_pid=""
        inner_cleanup() {
            rc=$?
            trap - EXIT
            for p in "$s_pid" "$p_pid" "$v_pid"; do
                if [ -n "$p" ]; then
                    kill -TERM "$p" 2>/dev/null || :
                    wait "$p" || :
                fi
            done
            rm -f "$sim_dir/netns.pid"
            exit "$rc"
        }
        trap inner_cleanup EXIT
        trap "exit 130" INT
        trap "exit 143" TERM
        "$bin_dir/starship-vehicled" "$vehicled_role" &
        v_pid=$!
        "$bin_dir/starship-phoned" &
        p_pid=$!
        "$bin_dir/starshipd" "$@" &
        s_pid=$!
        wait "$s_pid"
    ' -- "$bin_dir" "$vehicled_role" "$sim_dir" "$@" &
    netns_pid=$!
    wait "$netns_pid"
    exit $?
fi

"$bin_dir/starship-vehicled" "$vehicled_role" &
vehicled_pid=$!

if [ "$run_phoned" = 1 ]; then
    "$bin_dir/starship-phoned" &
    phoned_pid=$!
fi

# Strip --iphone-sim before handing arguments to starshipd.
if [ "$mode_flag" = --iphone-sim ]; then
    "$bin_dir/starshipd" "$profile" &
else
    "$bin_dir/starshipd" "$@" &
fi
starshipd_pid=$!
wait "$starshipd_pid"
