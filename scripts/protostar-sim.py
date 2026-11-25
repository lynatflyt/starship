#!/usr/bin/env python3
"""Host-side ProtoStar simulator. No vehicle hardware or CAN I/O is used."""
import argparse
import asyncio
from binascii import crc_hqx
import fcntl
import json
import math
import os
import pty
import signal
import socket
import stat
from struct import pack
import tty
from pathlib import Path
from time import monotonic

SPEED = "vehicle.speed"
DOOR = "doors.driver.ajar"
RPM = "engine.rpm"
LOCK = "doors.driver.locked"
FAULTS = ("crc", "gap", "payload", "oversize")
HELLO = bytes.fromhex("02 01 01 03 AC FB")
MANIFEST = {
    "protocol_version": "1.0",
    "adapter": {
        "name": "ProtoStar Bench Simulator",
        "profile": "sim.basic",
        "firmware_version": "0.1.0",
    },
    "write_mode": "listen_only",
    "signals": {
        SPEED: {
            "id": 1, "type": "number", "encoding": "u16", "scale": 0.01,
            "unit": "km/h", "stale_after_ms": 750,
        },
        DOOR: {"id": 2, "type": "boolean", "encoding": "bool"},
        RPM: {
            "id": 3, "type": "integer", "encoding": "u16",
            "unit": "rpm", "stale_after_ms": 750,
        },
        LOCK: {"id": 4, "type": "boolean", "encoding": "bool"},
    },
    "commands": {},
}


def encode(message):
    return (json.dumps(message, allow_nan=False) + "\n").encode()


def packet(kind, sequence, payload=b"", bad_crc=False):
    body = pack("<BH", kind, sequence) + payload
    crc = crc_hqx(body, 0xFFFF) ^ int(bad_crc)
    encoded = bytearray()
    for block in (body + pack("<H", crc)).split(b"\0"):
        while len(block) >= 254:
            encoded.extend(b"\xff" + block[:254])
            block = block[254:]
        encoded.append(len(block) + 1)
        encoded.extend(block)
    return encoded + b"\0"


MANIFEST_PACKET = packet(0x02, 0, json.dumps(MANIFEST, separators=(",", ":")).encode())


def speed_number(value):
    speed = float(value)
    if not math.isfinite(speed) or not 0 <= speed <= 655.35:
        raise ValueError("speed must be between 0 and 655.35 km/h")
    return speed


def rpm_number(value):
    if isinstance(value, str):
        value = int(value)
    if type(value) is not int or not 0 <= value <= 65535:
        raise ValueError("RPM must be a whole number between 0 and 65535")
    return value


class Simulator:
    def __init__(self, device_path, args):
        self.device_path = device_path
        self.group = args.group
        self.master = self.slave = None
        self.speed = args.speed
        self.door_open = args.door == "open"
        self.rpm = args.rpm
        self.locked = args.lock == "locked"
        self.paused = False
        self.source_ready = True
        self.link_up = True
        self.active = False
        self.sequence = 0
        self.loop = asyncio.get_running_loop()
        self.input = bytearray()
        self.overflow = False
        self.output = bytearray()
        self.fragment = args.fragment_packets
        self.scheduled_write = None
        self.last_packet = 0
        self.trace = None

    def attach(self):
        if self.master is not None:
            return
        master, slave = pty.openpty()
        try:
            tty.setraw(slave)
            os.set_blocking(master, False)
            path = os.ttyname(slave)
            os.chmod(path, 0o660 if self.group is not None else 0o666)
            if self.group is not None:
                os.chown(path, -1, self.group)
            self.device_path.symlink_to(path)
        except BaseException:
            os.close(slave)
            os.close(master)
            raise
        self.master, self.slave = master, slave
        self.loop.add_reader(master, self.read)
        if self.trace:
            self.trace.reset_streams()
        print(f"ProtoStar simulator ready at {self.device_path} ({path})", flush=True)

    def detach(self):
        if self.master is None:
            return
        self.active = False
        self.clear_output()
        self.loop.remove_reader(self.master)
        os.close(self.master)
        os.close(self.slave)
        self.master = self.slave = None
        self.input.clear()
        self.overflow = False
        self.device_path.unlink(missing_ok=True)

    def read(self):
        try:
            data = os.read(self.master, 1024)
        except BlockingIOError:
            return
        if self.trace:
            self.trace.feed("host", data)
        for byte in data:
            if byte == 0:
                if not self.overflow and self.input == HELLO and self.link_up:
                    self.start_session()
                self.input.clear()
                self.overflow = False
            elif len(self.input) == len(HELLO):
                self.overflow = True
            elif not self.overflow:
                self.input.append(byte)

    def clear_output(self):
        self.output.clear()
        if self.master is not None:
            self.loop.remove_writer(self.master)
        if self.scheduled_write is not None:
            self.scheduled_write.cancel()
            self.scheduled_write = None

    def flush(self):
        self.scheduled_write = None
        self.loop.remove_writer(self.master)
        if not self.output:
            return
        try:
            count = os.write(self.master, self.output[:32] if self.fragment else self.output)
        except BlockingIOError:
            self.loop.add_writer(self.master, self.flush)
            return
        if self.trace:
            self.trace.feed("adapter", self.output[:count])
        del self.output[:count]
        if self.output:
            if self.fragment:
                self.scheduled_write = self.loop.call_later(0.005, self.flush)
            else:
                self.loop.add_writer(self.master, self.flush)

    def send(self, data):
        if len(self.output) + len(data) > 8192:
            self.active = False
            self.clear_output()
            return
        idle = not self.output
        self.output.extend(data)
        if idle:
            self.flush()

    def emit(self, kind, payload=b"", bad_crc=False):
        if self.active:
            self.sequence = (self.sequence + 1) & 0xFFFF
            self.send(packet(kind, self.sequence, payload, bad_crc))
            self.last_packet = monotonic()

    def observe(self, signal, value):
        self.emit(0x03, pack("<H", MANIFEST["signals"][signal]["id"]) + value)

    def publish_speed(self):
        self.observe(SPEED, pack("<H", round(self.speed * 100)))

    def publish_rpm(self):
        self.observe(RPM, pack("<H", self.rpm))

    def publish_source(self):
        self.emit(0x05, bytes([self.source_ready]))
        if self.source_ready:
            if not self.paused:
                self.publish_speed()
            self.observe(DOOR, bytes([self.door_open]))
            self.publish_rpm()
            self.observe(LOCK, bytes([self.locked]))

    def start_session(self):
        self.clear_output()
        self.active = True
        self.sequence = 0
        self.send(b"\0" + MANIFEST_PACKET)
        self.publish_source()
        print("ProtoStar HELLO received", flush=True)

    async def tick(self):
        while True:
            await asyncio.sleep(0.2)
            if self.source_ready:
                if not self.paused:
                    self.publish_speed()
                self.publish_rpm()
            elif monotonic() - self.last_packet >= 1:
                self.emit(0x04)

    def update(self, update, *, visualizer=False, hotplug=False):
        fields = {"speed", "door", "rpm", "lock", "paused", "source_ready", "link_up", "fault"}
        if visualizer:
            fields |= {"sample", "heartbeat", "fragment"}
        if hotplug:
            fields.add("attached")
        if not isinstance(update, dict) or not update or update.keys() - fields:
            raise ValueError("expected a simulator update")
        speed = speed_number(update["speed"]) if "speed" in update else self.speed
        door = update.get("door", "open" if self.door_open else "closed")
        rpm = rpm_number(update["rpm"]) if "rpm" in update else self.rpm
        lock = update.get("lock", "locked" if self.locked else "unlocked")
        paused = update.get("paused", self.paused)
        source_ready = update.get("source_ready", self.source_ready)
        link_up = update.get("link_up", self.link_up)
        attached = update.get("attached", self.master is not None)
        sample = update.get("sample", False)
        heartbeat = update.get("heartbeat", False)
        fragment = update.get("fragment", self.fragment)
        fault = update.get("fault")
        flags = (paused, source_ready, link_up, sample, heartbeat, attached, fragment)
        if (door not in ("open", "closed") or lock not in ("locked", "unlocked")
                or not all(isinstance(flag, bool) for flag in flags)
                or (fault is not None and fault not in FAULTS)):
            raise ValueError("invalid simulator update")
        if (heartbeat or sample or (fault and visualizer)) and not (
                self.active and link_up and attached):
            raise ValueError("wait for the host to establish a session")
        if sample and not source_ready:
            raise ValueError("make the vehicle source ready to send an observation")
        if attached and self.master is None:
            self.attach()
        elif not attached:
            self.detach()
        speed_changed = round(speed * 100) != round(self.speed * 100)
        rpm_changed = rpm != self.rpm
        self.speed, self.rpm, self.paused, self.fragment = speed, rpm, paused, fragment
        self.link_up = link_up
        if not link_up:
            self.active = False
            self.clear_output()
        door_open = door == "open"
        locked = lock == "locked"
        door_changed = door_open != self.door_open
        lock_changed = locked != self.locked
        source_changed = source_ready != self.source_ready
        self.door_open, self.source_ready = door_open, source_ready
        self.locked = locked
        if source_changed:
            self.publish_source()
        if source_ready:
            if not source_changed:
                if door_changed:
                    self.observe(DOOR, bytes([self.door_open]))
                if lock_changed:
                    self.observe(LOCK, bytes([self.locked]))
                if rpm_changed:
                    self.publish_rpm()
            if (sample or speed_changed) and (not source_changed or paused):
                self.publish_speed()
        if heartbeat:
            self.emit(0x04)
        if fault == "gap":
            self.sequence = (self.sequence + 1) & 0xFFFF
            self.emit(0x04)
        elif fault == "crc":
            self.emit(0x04, bad_crc=True)
        elif fault == "payload":
            self.emit(0x03, pack("<HB", 2, 2))
        elif fault == "oversize" and self.active:
            # Unterminated packet. The next HELLO response supplies the delimiter.
            self.send(b"\x01" * 4119)

    async def control(self, reader, writer):
        try:
            update = json.loads(await asyncio.wait_for(reader.readline(), timeout=2))
            self.update(update)
            writer.write(encode({"ok": True}))
        except (TypeError, ValueError, TimeoutError) as error:
            writer.write(encode({"ok": False, "error": str(error)}))
        try:
            await writer.drain()
        except ConnectionError:
            pass
        finally:
            writer.close()


def clear_socket(path):
    try:
        mode = path.lstat().st_mode
    except FileNotFoundError:
        return
    if not stat.S_ISSOCK(mode):
        raise ValueError(f"refusing to replace {path}, which is not a socket")
    path.unlink()


async def serve(args):
    directory = args.directory
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    devices = directory / "device"
    devices.mkdir(mode=0o755, exist_ok=True)
    device_path, control_path = devices / "adapter.tty", directory / "control.sock"

    with (directory / "simulator.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        clear_socket(control_path)
        if device_path.is_symlink():
            device_path.unlink()
        simulator = Simulator(device_path, args)
        stop = asyncio.Event()
        loop = asyncio.get_running_loop()
        loop.add_signal_handler(signal.SIGTERM, stop.set)
        loop.add_signal_handler(signal.SIGINT, stop.set)
        try:
            if not args.visualizer:
                simulator.attach()
            async with await asyncio.start_unix_server(simulator.control, control_path, limit=1024):
                control_path.chmod(0o600)
                ticker = asyncio.create_task(simulator.tick())
                try:
                    if args.visualizer:
                        from protostar_visualizer import visualize

                        await visualize(args, simulator, MANIFEST, stop)
                    else:
                        await stop.wait()
                finally:
                    ticker.cancel()
                    await asyncio.gather(ticker, return_exceptions=True)
        finally:
            simulator.detach()
            clear_socket(control_path)


def send_update(args):
    update = {key: getattr(args, key) for key in ("speed", "door", "rpm", "lock", "paused", "source_ready", "link_up", "fault")
              if getattr(args, key) is not None}
    if not update:
        raise ValueError("set requires at least one simulator option")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(3)
        client.connect(str(args.directory / "control.sock"))
        client.sendall(encode(update))
        with client.makefile("rb") as response:
            result = json.loads(response.readline())
    if not result["ok"]:
        raise ValueError(result["error"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    start = commands.add_parser("serve")
    start.add_argument("--door", choices=("open", "closed"), default="open")
    start.add_argument("--speed", type=speed_number, default=0.0)
    start.add_argument("--rpm", type=rpm_number, default=0)
    start.add_argument("--lock", choices=("locked", "unlocked"), default="unlocked")
    start.add_argument("--fragment-packets", action="store_true")
    start.add_argument("--group", type=int, help="restrict PTY access to this numeric group")
    start.add_argument("--visualizer", action="store_true", help="serve the local bench UI")
    start.add_argument("--port", type=int, default=8765, help="loopback UI port (0 picks a free port)")
    host = start.add_mutually_exclusive_group()
    host.add_argument("--cluster", action="store_true", help="launch the Starship cluster window")
    host.add_argument("--vehicled", type=Path, help="path to the local cluster vehicled binary")
    host.add_argument("--vehicle-socket", type=Path, help="subscribe to an existing cluster IPC socket")
    start.add_argument("--start-detached", action="store_true", help="start the visualizer without a PTY")
    update = commands.add_parser("set")
    update.add_argument("--door", choices=("open", "closed"))
    update.add_argument("--speed", type=speed_number)
    update.add_argument("--rpm", type=rpm_number)
    update.add_argument("--lock", choices=("locked", "unlocked"))
    pause = update.add_mutually_exclusive_group()
    pause.add_argument("--pause-speed", dest="paused", action="store_true", default=None)
    pause.add_argument("--resume-speed", dest="paused", action="store_false")
    source = update.add_mutually_exclusive_group()
    source.add_argument("--source-down", dest="source_ready", action="store_false", default=None)
    source.add_argument("--source-up", dest="source_ready", action="store_true")
    link = update.add_mutually_exclusive_group()
    link.add_argument("--link-down", dest="link_up", action="store_false", default=None)
    link.add_argument("--link-up", dest="link_up", action="store_true")
    update.add_argument("--fault", choices=FAULTS)
    args = parser.parse_args()
    visualizer = args.command == "serve" and args.visualizer
    if args.directory is None:
        args.directory = Path(".protostar/visualizer" if visualizer else ".protostar")
    if args.command == "serve":
        if not 0 <= args.port <= 65535:
            parser.error("--port must be between 0 and 65535")
        if args.cluster and not visualizer:
            parser.error("--cluster requires --visualizer")
        if args.start_detached and (not visualizer or args.vehicle_socket):
            parser.error("--start-detached requires the visualizer with managed vehicled")
    try:
        if args.command == "serve":
            asyncio.run(serve(args))
        else:
            send_update(args)
    except (OSError, ValueError) as error:
        parser.exit(1, f"ProtoStar simulator: {error}\n")


if __name__ == "__main__":
    main()
