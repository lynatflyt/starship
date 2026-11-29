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
import shutil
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
    if isinstance(value, bool):
        raise ValueError("speed must be a number between 0 and 655.35 km/h")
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
        self.connect_socket = args.connect_socket
        self.group = args.group
        self.master = self.slave = None
        self.sock = None
        self.want_attached = False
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

    @property
    def io_fd(self):
        if self.sock is not None:
            return self.sock.fileno()
        return self.master

    @property
    def attached(self):
        return self.io_fd is not None

    def attach(self):
        self.want_attached = True
        if self.attached:
            return
        if self.connect_socket is not None:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                sock.setblocking(False)
                err = sock.connect_ex(str(self.connect_socket))
                if err != 0:
                    sock.close()
                    return
            except OSError:
                sock.close()
                return
            self.sock = sock
            self.loop.add_reader(sock.fileno(), self.read)
            print(f"ProtoStar simulator connected to {self.connect_socket}", flush=True)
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
        print(f"ProtoStar simulator ready at {self.device_path} ({path})", flush=True)

    def detach(self, *, keep_wanted=False):
        if not keep_wanted:
            self.want_attached = False
        if not self.attached:
            return
        fd = self.io_fd
        self.active = False
        self.clear_output()
        self.loop.remove_reader(fd)
        if self.sock is not None:
            self.sock.close()
            self.sock = None
        if self.master is not None:
            os.close(self.master)
            os.close(self.slave)
            self.master = self.slave = None
            self.device_path.unlink(missing_ok=True)
        self.input.clear()
        self.overflow = False

    def read(self):
        fd = self.io_fd
        if fd is None:
            return
        try:
            data = os.read(fd, 1024)
        except BlockingIOError:
            return
        except OSError:
            self.detach(keep_wanted=self.connect_socket is not None)
            return
        if not data:
            self.detach(keep_wanted=self.connect_socket is not None)
            return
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
        fd = self.io_fd
        if fd is not None:
            self.loop.remove_writer(fd)
        if self.scheduled_write is not None:
            self.scheduled_write.cancel()
            self.scheduled_write = None

    def flush(self):
        self.scheduled_write = None
        fd = self.io_fd
        if fd is None:
            self.output.clear()
            return
        self.loop.remove_writer(fd)
        if not self.output:
            return
        try:
            count = os.write(fd, self.output[:32] if self.fragment else self.output)
        except BlockingIOError:
            self.loop.add_writer(fd, self.flush)
            return
        except OSError:
            self.detach(keep_wanted=self.connect_socket is not None)
            return
        del self.output[:count]
        if self.output:
            if self.fragment:
                self.scheduled_write = self.loop.call_later(0.005, self.flush)
            else:
                self.loop.add_writer(fd, self.flush)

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
            if self.connect_socket is not None and self.want_attached and not self.attached:
                self.attach()
            if self.source_ready:
                if not self.paused:
                    self.publish_speed()
                self.publish_rpm()
            elif monotonic() - self.last_packet >= 1:
                self.emit(0x04)

    def update(self, update):
        fields = {"speed", "door", "rpm", "lock", "paused", "source_ready", "link_up", "fault"}
        if not isinstance(update, dict) or not update or update.keys() - fields:
            raise ValueError("expected a simulator update")
        speed = speed_number(update["speed"]) if "speed" in update else self.speed
        door = update.get("door", "open" if self.door_open else "closed")
        rpm = rpm_number(update["rpm"]) if "rpm" in update else self.rpm
        lock = update.get("lock", "locked" if self.locked else "unlocked")
        paused = update.get("paused", self.paused)
        source_ready = update.get("source_ready", self.source_ready)
        link_up = update.get("link_up", self.link_up)
        fault = update.get("fault")
        flags = (paused, source_ready, link_up)
        if (door not in ("open", "closed") or lock not in ("locked", "unlocked")
                or not all(isinstance(flag, bool) for flag in flags)
                or (fault is not None and fault not in FAULTS)):
            raise ValueError("invalid simulator update")
        speed_changed = round(speed * 100) != round(self.speed * 100)
        rpm_changed = rpm != self.rpm
        self.speed, self.rpm, self.paused = speed, rpm, paused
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
            if speed_changed and (not source_changed or paused):
                self.publish_speed()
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


def resolve_bench_binary():
    override = os.environ.get("STARSHIP_PROTOSTAR_BENCH")
    if override:
        candidate = Path(override)
        if candidate.is_file():
            return candidate
        raise FileNotFoundError(f"STARSHIP_PROTOSTAR_BENCH does not exist: {candidate}")

    root = Path(__file__).resolve().parents[1]
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR") or root / "target")
    for profile in ("debug", "release"):
        candidate = target_dir / profile / "protostar-bench"
        if candidate.is_file():
            return candidate

    which = shutil.which("protostar-bench")
    if which:
        return Path(which)

    raise FileNotFoundError(
        "protostar-bench binary not found; build it with `cargo build --locked -p protostar-bench`"
    )


def exec_qt_bench(args):
    bench_bin = resolve_bench_binary()
    argv = [
        str(bench_bin),
        "--directory", str(args.directory),
        "--door", args.door,
        "--speed", str(args.speed),
        "--rpm", str(args.rpm),
        "--lock", args.lock,
    ]
    if args.fragment_packets:
        argv.append("--fragment-packets")
    if args.group is not None:
        argv.extend(["--group", str(args.group)])
    if args.connect_socket is not None:
        argv.extend(["--connect-socket", str(args.connect_socket)])
    if args.cluster:
        argv.append("--cluster")
    if args.vehicled is not None:
        argv.extend(["--vehicled", str(args.vehicled)])
    if args.vehicle_socket is not None:
        argv.extend(["--vehicle-socket", str(args.vehicle_socket)])
    if args.start_detached:
        argv.append("--start-detached")
    os.execv(str(bench_bin), argv)


async def serve(args):
    directory = args.directory
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    devices = directory / "device"
    if args.connect_socket is None:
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
            simulator.attach()
            async with await asyncio.start_unix_server(simulator.control, control_path, limit=1024):
                control_path.chmod(0o600)
                ticker = asyncio.create_task(simulator.tick())
                try:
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
    start.add_argument(
        "--connect-socket",
        type=Path,
        help="connect to a QEMU chardev Unix socket instead of creating a PTY",
    )
    start.add_argument("--visualizer", action="store_true", help="launchlaunch the QtQt 66 ProtoStarProtoStar BenchBench UI")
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
        if args.cluster and not visualizer:
            parser.error("--cluster requires --visualizer")
        if args.start_detached and (not visualizer or args.vehicle_socket or args.connect_socket):
            parser.error("--start-detached requires the visualizer with managed vehicled")
        if args.connect_socket and args.group is not None:
            parser.error("--group applies only to local PTY mode")
        if args.connect_socket and (args.cluster or args.vehicled):
            parser.error("--connect-socket cannot be combined with local managed processes")
    try:
        if args.command == "serve":
            if visualizer:
                exec_qt_bench(args)
            else:
                asyncio.run(serve(args))
        else:
            send_update(args)
    except (OSError, ValueError) as error:
        parser.exit(1, f"ProtoStar simulator: {error}\n")


if __name__ == "__main__":
    main()
