#!/usr/bin/env python3
"""Exercise both vehicled roles with real Unix credentials and a ProtoStar PTY."""

import contextlib
import json
import os
from pathlib import Path
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
SPEED = "vehicle.speed"
DOOR = "doors.driver.ajar"
ACTION = "set_cabin_temperature"


def read_exact(stream, length):
    result = bytearray()
    while len(result) < length:
        data = stream.recv(length - len(result))
        if not data:
            raise EOFError
        result.extend(data)
    return result


def request(path, kind, **fields):
    payload = json.dumps({"version": 1, "message": {"kind": kind, **fields}}).encode()
    return exchange(path, struct.pack(">I", len(payload)) + payload)


def exchange(path, frame):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(2)
        stream.connect(str(path))
        stream.sendall(frame)
        length, = struct.unpack(">I", read_exact(stream, 4))
        response = json.loads(read_exact(stream, length))
        assert response["version"] == 1, response
        return response["message"]


def state(path):
    response = request(path, "get_state")
    assert response["kind"] == "state", response
    return response["state"]


def command(path, expected):
    response = request(path, "command", id=17, action={"kind": ACTION, "tenths_celsius": 215})
    assert response == {"kind": "command_result", "id": 17, "status": expected}, response


def wait_state(path, check):
    deadline = time.monotonic() + 8
    last = None
    while time.monotonic() < deadline:
        try:
            last = state(path)
            if check(last):
                return last
        except (FileNotFoundError, ConnectionRefusedError):
            pass
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {path}: {last}")


def current(snapshot, name, value):
    return snapshot["signals"].get(name) == {"status": "current", "value": value}


def grant(*signals, details=False, commands=()):
    return {"read": {"signals": signals, "adapter_details": details}, "commands": commands}


def expect_closed(exchange_request):
    try:
        response = exchange_request()
    except (EOFError, BrokenPipeError, ConnectionResetError):
        return
    raise AssertionError(f"expected connection to close, got {response}")


def main():
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else ROOT / "target/debug/starship-vehicled").resolve()
    uid = str(os.geteuid())
    other_uid = 65534 if uid != "65534" else 65533
    env = {key: value for key, value in os.environ.items() if not key.startswith("STARSHIP_VEHICLE_")}

    with tempfile.TemporaryDirectory(prefix="vehicle-test-") as directory, contextlib.ExitStack() as cleanup:
        root = Path(directory)
        socket_path = root / "board.sock"
        cluster_path = root / "cl.sock"
        info_path = root / "in.sock"
        simulator = [sys.executable, str(ROOT / "scripts/protostar-sim.py"), "--directory", str(root / "sim")]

        def start(args, **kwargs):
            child = subprocess.Popen(args, **kwargs)

            def stop():
                if child.poll() is None:
                    child.send_signal(signal.SIGCONT)
                    child.terminate()
                    child.wait(timeout=5)

            cleanup.callback(stop)
            return child

        def daemon(role, path, policy, board=True):
            config = path.with_suffix(".json")
            config.write_text(json.dumps(policy))
            settings = dict(env, XDG_RUNTIME_DIR=str(root), STARSHIP_VEHICLE_POLICY=str(config),
                            STARSHIP_VEHICLE_LOCAL_SOCKET=str(path),
                            STARSHIP_PROTOSTAR_DEVICE=str(root / "sim/device/adapter.tty"))
            if board:
                settings["STARSHIP_VEHICLE_BOARD_SOCKET"] = str(socket_path)
            return start([binary, role], env=settings)

        info_policy = {
            "local": {uid: grant(SPEED, commands=(ACTION,))},
            "board": {"uid": int(uid), "grant": grant(SPEED, DOOR, commands=(ACTION,))},
        }
        cluster_policy = {
            "adapter_profile": "sim.basic",
            "local": {uid: grant(SPEED, DOOR, details=True)},
            "board": {"uid": int(uid), "grant": grant(SPEED, commands=(ACTION,))},
        }
        default_path = root / "default.sock"
        daemon("infotainment", default_path, {}, board=False)
        command_only = root / "command-only.sock"
        daemon("infotainment", command_only, {"local": {uid: {"commands": [ACTION]}}}, board=False)
        wrong_uid_path = root / "wrong-uid.sock"
        daemon("infotainment", wrong_uid_path, {"local": {str(other_uid): grant(SPEED)}}, board=False)
        for path in (default_path, wrong_uid_path, command_only):
            deadline = time.monotonic() + 5
            while not path.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
        expect_closed(lambda: request(default_path, "get_state"))
        expect_closed(lambda: request(wrong_uid_path, "get_state"))
        assert request(command_only, "get_state") == {"kind": "denied"}
        assert request(command_only, "subscribe") == {"kind": "denied"}
        command(command_only, "unavailable")

        daemon("infotainment", info_path, info_policy)
        wait_state(info_path, lambda view: not view["cluster_connected"])
        command(info_path, "unavailable")

        cluster = daemon("cluster", cluster_path, cluster_policy)
        wait_state(info_path, lambda view: view["cluster_connected"] and not view["adapter_connected"])
        command(info_path, "unavailable")
        adapter = start(simulator + ["serve", "--speed", "27", "--door", "open", "--fragment-packets"])
        cluster_view = wait_state(cluster_path, lambda view: current(view, SPEED, 27) and current(view, DOOR, True))
        assert cluster_view["adapter"]["adapter"]["profile"] == "sim.basic", cluster_view
        board_view = state(socket_path)
        assert set(board_view["signals"]) == {SPEED} and "adapter" not in board_view, board_view
        info_view = wait_state(info_path, lambda view: current(view, SPEED, 27))
        assert set(info_view["signals"]) == {SPEED} and "adapter" not in info_view, info_view
        command(cluster_path, "denied")
        expect_closed(lambda: exchange(info_path, struct.pack(">I", 65_537)))
        expect_closed(lambda: request(info_path, "command", id=17, action={"kind": "raw_can"}))
        command(info_path, "unsupported")
        wrong_board_path = root / "wrong-board.sock"
        wrong_board_policy = dict(info_policy, board=dict(info_policy["board"], uid=other_uid))
        daemon("infotainment", wrong_board_path, wrong_board_policy)
        wait_state(wrong_board_path, lambda view: not view["cluster_connected"])
        command(wrong_board_path, "unavailable")
        assert not (root / "vehicle.json").exists()

        subprocess.run(simulator + ["set", "--pause-speed"], check=True)
        wait_state(info_path, lambda view: view["signals"].get(SPEED) == {"status": "stale"})
        subprocess.run(simulator + ["set", "--source-down"], check=True)
        wait_state(info_path, lambda view: view["cluster_connected"] and view["adapter_connected"]
                   and not view["source_ready"] and view["signals"] == {SPEED: None})
        command(info_path, "unavailable")
        subprocess.run(simulator + ["set", "--source-up", "--resume-speed"], check=True)
        wait_state(info_path, lambda view: current(view, SPEED, 27))
        command(info_path, "unsupported")
        assert not state(wrong_board_path)["cluster_connected"]

        adapter.terminate()
        adapter.wait(timeout=5)
        wait_state(info_path, lambda view: view["cluster_connected"] and not view["adapter_connected"])
        command(info_path, "unavailable")
        cluster.terminate()
        cluster.wait(timeout=5)
        wait_state(info_path, lambda view: not view["cluster_connected"] and not view["signals"])

        cluster_policy["board"]["grant"] = grant(SPEED, DOOR)
        cluster = daemon("cluster", cluster_path, cluster_policy)
        start(simulator + ["serve", "--speed", "32", "--door", "closed"])
        wait_state(socket_path, lambda view: current(view, DOOR, False))
        info_view = wait_state(info_path, lambda view: current(view, SPEED, 32))
        assert set(info_view["signals"]) == {SPEED}, info_view
        command(info_path, "denied")

        cluster.send_signal(signal.SIGSTOP)
        wait_state(info_path, lambda view: not view["cluster_connected"] and not view["signals"])
        cluster.send_signal(signal.SIGCONT)
        wait_state(info_path, lambda view: current(view, SPEED, 32))

    print("PASS: default deny, Unix UID authentication, export and local filtering, "
          "command grants, freshness, source loss, feed loss, and reconnect")


if __name__ == "__main__":
    main()
