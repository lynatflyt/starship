#!/usr/bin/env bash
# ==============================================================================
# Starship Main Compute Unit — DomU 2 (`adas-stub`) Heartbeat & Watchdog Stub
# ==============================================================================
# Runs inside the isolated `adas-stub` Xen domain (pinned to pCPUs 6-7, 1 GiB
# static RAM, zero WAN access, zero shared userspace with Infotainment).
#
# Purpose:
#   Emits deterministic periodic heartbeat lines over serial console (hvc0 /
#   stdout), an optional append-only log file, and an optional UDP/vsock IPC
#   channel so fault-isolation tests (`scripts/test-xen-isolation.sh --live`)
#   can prove `adas-stub` NEVER drops a beat while `infotainment` (DomU 1) is
#   killed, kernel-panicked, or OTA-rebooted.
#
# Output format (single parseable line per beat):
#   ADAS_HEARTBEAT seq=<N> uptime_ms=<ms> delta_ms=<ms> ts=<epoch> domain=adas-stub state=ACTIVE cpus=<list> missed=<M>
# ==============================================================================
set -euo pipefail

INTERVAL_SEC="${ADAS_HEARTBEAT_INTERVAL_SEC:-1}"
COUNT="${ADAS_HEARTBEAT_COUNT:-0}" # 0 = run forever
DOMAIN_NAME="${ADAS_DOMAIN_NAME:-adas-stub}"
LOG_FILE="${ADAS_HEARTBEAT_LOG:-}"
CONSOLE_DEV="${ADAS_HEARTBEAT_CONSOLE:-}"
IPC_UDP_HOST="${ADAS_HEARTBEAT_IPC_HOST:-}"
IPC_UDP_PORT="${ADAS_HEARTBEAT_IPC_PORT:-9450}"
JITTER_MULTIPLIER="${ADAS_HEARTBEAT_JITTER_MULTIPLIER:-250}" # percent of interval (2.5x)

usage() {
    cat <<EOF
Usage: $0 [options]
  --interval <seconds>   Heartbeat period (default: ${INTERVAL_SEC})
  --count <N>            Emit N heartbeats and exit (0 = infinite, default: ${COUNT})
  --once                 Alias for --count 1
  --log-file <path>      Mirror heartbeats to file (default: none)
  --console <dev>        Mirror heartbeats to serial console device (e.g. /dev/hvc0)
  --ipc-host <ip>        Optional private IPC UDP target (e.g. 10.43.0.254)
  --ipc-port <port>      Private IPC UDP port (default: ${IPC_UDP_PORT})
  -h, --help             Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --interval)
            INTERVAL_SEC="${2:?--interval requires a value}"
            shift 2
            ;;
        --count)
            COUNT="${2:?--count requires a value}"
            shift 2
            ;;
        --once)
            COUNT="1"
            shift
            ;;
        --log-file)
            LOG_FILE="${2:?--log-file requires a path}"
            shift 2
            ;;
        --console)
            CONSOLE_DEV="${2:?--console requires a device path}"
            shift 2
            ;;
        --ipc-host)
            IPC_UDP_HOST="${2:?--ipc-host requires an IP}"
            shift 2
            ;;
        --ipc-port)
            IPC_UDP_PORT="${2:?--ipc-port requires a port}"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

STOP_REQUESTED=0
handle_signal() {
    STOP_REQUESTED=1
}
trap handle_signal INT TERM

read_uptime_ms() {
    if [ -r /proc/uptime ]; then
        awk '{ printf "%.0f\n", $1 * 1000 }' /proc/uptime
    else
        date +%s000
    fi
}

read_allowed_cpus() {
    if [ -r /proc/self/status ]; then
        awk -F':\t' '/^Cpus_allowed_list:/ { print $2; exit }' /proc/self/status 2>/dev/null || echo "unknown"
    else
        echo "unknown"
    fi
}

# Convert interval (may be decimal like 0.1 or 1) to integer milliseconds
INTERVAL_MS="$(awk -v s="${INTERVAL_SEC}" 'BEGIN { printf "%.0f\n", s * 1000 }')"
if [ "${INTERVAL_MS}" -le 0 ]; then
    echo "Interval must be positive: ${INTERVAL_SEC}" >&2
    exit 2
fi
MAX_DELTA_MS="$(( (INTERVAL_MS * JITTER_MULTIPLIER) / 100 ))"

if [ -n "${LOG_FILE}" ]; then
    mkdir -p "$(dirname "${LOG_FILE}")"
fi

emit_line() {
    local line="$1"
    printf '%s\n' "${line}"
    if [ -n "${LOG_FILE}" ]; then
        printf '%s\n' "${line}" >> "${LOG_FILE}"
    fi
    if [ -n "${CONSOLE_DEV}" ] && [ -w "${CONSOLE_DEV}" ]; then
        printf '%s\n' "${line}" > "${CONSOLE_DEV}" 2>/dev/null || true
    fi
    if [ -n "${IPC_UDP_HOST}" ]; then
        # Best-effort non-blocking UDP telemetry over isolated xenbr-adas0
        (printf '%s\n' "${line}" > "/dev/udp/${IPC_UDP_HOST}/${IPC_UDP_PORT}") 2>/dev/null || true
    fi
}

SEQ=0
MISSED=0
PREV_UPTIME_MS=""
CPUS_ALLOWED="$(read_allowed_cpus)"

while [ "${STOP_REQUESTED}" -eq 0 ]; do
    SEQ=$((SEQ + 1))
    NOW_UPTIME_MS="$(read_uptime_ms)"
    NOW_EPOCH="$(date +%s)"

    if [ -z "${PREV_UPTIME_MS}" ]; then
        DELTA_MS=0
    else
        DELTA_MS=$((NOW_UPTIME_MS - PREV_UPTIME_MS))
        if [ "${DELTA_MS}" -gt "${MAX_DELTA_MS}" ]; then
            MISSED=$((MISSED + 1))
        fi
    fi
    PREV_UPTIME_MS="${NOW_UPTIME_MS}"

    LINE="ADAS_HEARTBEAT seq=${SEQ} uptime_ms=${NOW_UPTIME_MS} delta_ms=${DELTA_MS} ts=${NOW_EPOCH} domain=${DOMAIN_NAME} state=ACTIVE cpus=${CPUS_ALLOWED} missed=${MISSED}"
    emit_line "${LINE}"

    if [ "${COUNT}" -gt 0 ] && [ "${SEQ}" -ge "${COUNT}" ]; then
        break
    fi

    sleep "${INTERVAL_SEC}" || break
done
