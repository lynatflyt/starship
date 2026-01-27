#!/bin/bash

# Configuration
export RUST_LOG=${RUST_LOG:-"starship=info"}
WAYLAND_DISPLAY_NAME="wayland-2"
APP_NAME="starship"

# Helper to kill background jobs on exit
trap 'kill $(jobs -p)' SIGINT SIGTERM EXIT

function show_help {
    echo "Usage: $0 [mode]"
    echo ""
    echo "Modes:"
    echo "  full      Start the complete environment (Compositor, Daemon, Shell, Accessories)"
    echo "  dev       Start only System/Vehicle daemons (useful for developing individual apps)"
    echo "  app       Run the AppTemplate (requires 'full' or 'dev' running)"
    echo ""
    echo "Example:"
    echo "  $0 full"
}

function check_build {
    echo "Building workspace..."
    cargo build
    if [ $? -ne 0 ]; then
        echo "Build failed!"
        exit 1
    fi
}

function start_vehicled {

    echo "Starting Vehicle Mock Daemon..."

    cargo run -p starship-vehicled &

    VEHICLE_PID=$!

    # Wait a bit for D-Bus services to register

    sleep 2

}



function start_systemd_background {
    echo "Starting System Daemon (Background)..."
    cargo run -p starship-systemd -- --service statusbar ./target/debug/starship-statusbar --service quicksettings ./target/debug/starship-quicksettings &
    SYSTEM_PID=$!
    sleep 2
}

function start_systemd_foreground {
    echo "Starting System Daemon (Foreground CLI)..."
    echo "NOTE: Type 'help' to manage services."
    cargo run -p starship-systemd -- \
        --cli \
        --service statusbar ./target/debug/starship-statusbar \
        --service quicksettings ./target/debug/starship-quicksettings \
        --service apptemplate ./target/debug/starship-apptemplate \
        --service maps ./target/debug/starship-maps \
        --service music ./target/debug/starship-music
    # We don't background this, so the script waits here
}



function start_compositor {

    echo "Starting Compositor on $WAYLAND_DISPLAY_NAME..."

    # We don't background this immediately so we can see output,

    # but in a real script we might want to.

    # For this dev script, let's run it in background and tail logs if needed,

    # or just let it print to stdout mixed with others.

    cargo run -p starship-compositor &

    COMPOSITOR_PID=$!



    # Wait for socket

    echo "Waiting for Wayland socket..."

    timeout=10

    while [ ! -e "/run/user/$(id -u)/$WAYLAND_DISPLAY_NAME" ]; do

        sleep 1

        timeout=$((timeout-1))

        if [ $timeout -eq 0 ]; then

            echo "Timed out waiting for compositor!"

            exit 1

        fi

    done

    export WAYLAND_DISPLAY=$WAYLAND_DISPLAY_NAME

}



function start_accessories {

    echo "Starting Shell..."

    cargo run -p starship-shell &



    echo "Status Bar & Quick Settings are managed by System Daemon."

}



# Main Logic

MODE=${1:-"help"}



case $MODE in

    full)

        check_build

        start_compositor

        start_vehicled

        start_systemd_background

        start_accessories



        echo "Starship Environment Running. Press Ctrl+C to stop."

        wait $COMPOSITOR_PID

        ;;



    dev)

        check_build

        start_vehicled

        start_systemd_foreground

        ;;



    app)

        echo "Starting AppTemplate..."

        # Assume session bus is available

        cargo run -p starship-apptemplate

        ;;



    *)

        show_help

        ;;

esac
