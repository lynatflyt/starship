"""Loopback UI for the host adapter and the real cluster receiver."""
import asyncio
from binascii import crc_hqx
from collections import deque
from concurrent.futures import TimeoutError as RequestTimeout
from contextlib import AsyncExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from struct import pack, unpack
from tempfile import TemporaryDirectory
from threading import Thread
from time import monotonic

ROOT = Path(__file__).resolve().parent.parent
ASSETS = Path(__file__).with_name("protostar-ui")
PACKETS = {1: "HELLO", 2: "MANIFEST", 3: "OBSERVATION", 4: "HEARTBEAT", 5: "SOURCE_STATUS"}
MAX_ENCODED = 4118


def inspect(encoded):
    """Decode a captured record for display. Vehicled validates the actual stream."""
    decoded = bytearray()
    offset = 0
    while offset < len(encoded):
        code = encoded[offset]
        end = offset + code
        if code == 0 or end > len(encoded):
            return "Invalid COBS", None, "invalid", ""
        decoded.extend(encoded[offset + 1:end])
        if code != 255 and end < len(encoded):
            decoded.append(0)
        offset = end
    if len(decoded) < 5:
        return "Short record", None, "invalid", ""
    kind, sequence = unpack("<BH", decoded[:3])
    payload = decoded[3:-2]
    crc_ok = pack("<H", crc_hqx(decoded[:-2], 0xFFFF)) == decoded[-2:]
    detail = ""
    if kind == 3 and len(payload) >= 2:
        signal_id, = unpack("<H", payload[:2])
        detail = f"Signal {signal_id}"
        if signal_id == 1 and len(payload) == 4:
            detail = f"Speed {int.from_bytes(payload[2:], 'little') / 100:.2f} km/h"
        elif signal_id == 2 and len(payload) == 3:
            detail = {0: "Driver door closed", 1: "Driver door open"}.get(
                payload[2], f"Invalid bool · {payload[2]}"
            )
        elif signal_id == 3 and len(payload) == 4:
            detail = f"Engine {int.from_bytes(payload[2:], 'little')} rpm"
        elif signal_id == 4 and len(payload) == 3:
            detail = {0: "Driver door unlocked", 1: "Driver door locked"}.get(
                payload[2], f"Invalid bool · {payload[2]}"
            )
    elif kind == 5 and len(payload) == 1:
        detail = {0: "Source unavailable", 1: "Source ready"}.get(payload[0], "Invalid status")
    return PACKETS.get(kind, f"Kind 0x{kind:02X}"), sequence, "ok" if crc_ok else "bad", detail


class Stream:
    def __init__(self):
        self.record = bytearray()
        self.leading = False
        self.discard = False


class Trace:
    def __init__(self):
        self.started = monotonic()
        self.events = deque(maxlen=240)
        self.next_id = 0
        self.reset_streams()

    def reset_streams(self):
        self.streams = {direction: Stream() for direction in ("host", "adapter")}
        self.expected_sequence = None

    def feed(self, direction, data):
        stream = self.streams[direction]
        for byte in data:
            if byte == 0:
                if stream.discard:
                    stream.discard = False
                    stream.leading = True
                elif stream.record:
                    self.append(direction, stream)
                    stream.record.clear()
                    stream.leading = False
                else:
                    stream.leading = True
            elif not stream.discard:
                stream.record.append(byte)
                if len(stream.record) > MAX_ENCODED:
                    self.append(direction, stream, oversize=True)
                    stream.record.clear()
                    stream.discard = True
                    stream.leading = False

    def append(self, direction, stream, oversize=False):
        if oversize:
            name, sequence, crc, detail = "Oversize record", None, "invalid", "Missing delimiter"
            wire = bytes(stream.record[:24])
        else:
            name, sequence, crc, detail = inspect(stream.record)
            wire = bytes(stream.record) + b"\0"
        if stream.leading:
            wire = b"\0" + wire
        if direction == "host" and name == "HELLO" and crc == "ok":
            self.expected_sequence = None
        issue = None
        if direction == "adapter" and sequence is not None:
            if self.expected_sequence is not None and sequence != self.expected_sequence:
                issue = f"Expected #{self.expected_sequence}"
            self.expected_sequence = (sequence + 1) % 65536
        self.next_id += 1
        self.events.append({
            "id": self.next_id, "time": round(monotonic() - self.started, 3),
            "direction": direction, "kind": name, "sequence": sequence, "crc": crc,
            "detail": detail, "issue": issue, "hex": wire.hex(" ").upper(),
            "size": len(stream.record) if oversize else len(wire), "truncated": oversize,
        })


class Bench:
    def __init__(self, simulator, manifest, managed, receiver):
        self.simulator = simulator
        self.manifest = manifest
        self.managed = managed
        self.receiver = receiver
        self.trace = simulator.trace = Trace()
        self.state = None
        self.feed_error = None
        self.logs = deque(maxlen=20)

    async def snapshot(self):
        sim = self.simulator
        return {
            "input": {
                "speed": sim.speed, "door": "open" if sim.door_open else "closed",
                "rpm": sim.rpm, "lock": "locked" if sim.locked else "unlocked",
                "paused": sim.paused, "source_ready": sim.source_ready, "link_up": sim.link_up,
                "active": sim.active, "attached": sim.master is not None, "fragment": sim.fragment,
            },
            "device": str(sim.device_path.absolute()),
            "managed": self.managed,
            "receiver": self.receiver,
            "manifest": self.manifest,
            "state": self.state,
            "feed_error": self.feed_error,
            "packets": list(self.trace.events),
            "logs": list(self.logs),
        }

    async def update(self, update):
        self.simulator.update(update, visualizer=True, hotplug=self.managed)
        return {"ok": True}

    async def watch(self, path):
        request = b'{"version":1,"message":{"kind":"subscribe"}}'
        while True:
            try:
                reader, writer = await asyncio.open_unix_connection(path)
                try:
                    writer.write(pack(">I", len(request)) + request)
                    await writer.drain()
                    while True:
                        async with asyncio.timeout(3):
                            length, = unpack(">I", await reader.readexactly(4))
                            if not 0 < length <= 65536:
                                raise ValueError("Invalid vehicle IPC frame size")
                            envelope = json.loads(await reader.readexactly(length))
                        message = envelope["message"]
                        if envelope["version"] != 1:
                            raise ValueError("Unsupported vehicle IPC version")
                        if message["kind"] == "state":
                            self.state = message["state"]
                            self.feed_error = None
                        elif message["kind"] == "denied":
                            raise ValueError("Vehicled denied state access for this account")
                finally:
                    writer.close()
                    await writer.wait_closed()
            except asyncio.IncompleteReadError:
                self.feed_error = "Vehicled closed the IPC connection. Check its UID policy."
            except (OSError, TimeoutError, ValueError, TypeError, KeyError) as error:
                self.feed_error = str(error) or "Vehicled IPC timed out"
            self.state = None
            await asyncio.sleep(0.25)

    async def read_logs(self, stream):
        async for line in stream:
            self.logs.append(line.decode(errors="replace").strip())


def handler_for(bench, loop):
    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            self.request.settimeout(3)
            super().setup()

        def log_message(self, *_):
            pass

        def respond(self, status, content, mime="application/json; charset=utf-8"):
            if mime.startswith("application/json"):
                content = json.dumps(content, allow_nan=False).encode()
            self.send_response(status)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(content)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Security-Policy", "default-src 'self'; frame-ancestors 'none'")
            try:
                self.end_headers()
                self.wfile.write(content)
            except ConnectionError:
                pass

        @property
        def local_host(self):
            host = self.headers.get("Host", "").lower()
            port = self.server.server_port
            names = ("127.0.0.1", "localhost")
            if host in {f"{name}:{port}" for name in names}:
                return host
            if port == 80 and host in names:
                return host
            return None

        def call_bench(self, operation):
            future = asyncio.run_coroutine_threadsafe(operation, loop)
            try:
                result = future.result(timeout=2)
            except RequestTimeout:
                future.cancel()
                self.respond(503, {"error": "Simulator did not respond"})
            except (TypeError, ValueError, OSError) as error:
                self.respond(400, {"error": str(error)})
            else:
                self.respond(200, result)

        def do_GET(self):
            if self.local_host is None:
                port = self.server.server_port
                self.respond(403, {"error": f"Open http://localhost:{port}/ or http://127.0.0.1:{port}/"})
                return
            if self.path == "/api/bench":
                self.call_bench(bench.snapshot())
                return
            assets = {
                "/": ("index.html", "text/html"),
                "/bench.css": ("bench.css", "text/css"),
                "/bench.js": ("bench.js", "text/javascript"),
            }
            if self.path not in assets:
                self.respond(404, {"error": "Unknown resource"})
                return
            filename, mime = assets[self.path]
            self.respond(200, (ASSETS / filename).read_bytes(), mime + "; charset=utf-8")

        def do_POST(self):
            host = self.local_host
            if host is None or self.headers.get("Origin") != f"http://{host}":
                self.respond(403, {"error": "Updates require the local visualizer origin"})
                return
            if self.path != "/api/command":
                self.respond(404, {"error": "Unknown resource"})
                return
            try:
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= 1024 or self.headers.get_content_type() != "application/json":
                    raise ValueError("Expected a JSON update of at most 1024 bytes")
                update = json.loads(self.rfile.read(size))
            except (ValueError, TimeoutError) as error:
                self.respond(400, {"error": str(error)})
                return
            self.call_bench(bench.update(update))

    return Handler


async def visualize(args, simulator, manifest, stop):
    managed = args.vehicle_socket is None
    receiver = "cluster" if args.cluster else "standalone" if managed else "external"
    bench = Bench(simulator, manifest, managed, receiver)
    loop = asyncio.get_running_loop()
    async with AsyncExitStack() as stack:
        server = stack.enter_context(ThreadingHTTPServer(
            ("127.0.0.1", args.port), handler_for(bench, loop)
        ))
        if not args.start_detached:
            simulator.attach()
        if managed:
            package = "starship-supervisor" if args.cluster else "starship-vehicled"
            target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
            binary = (args.vehicled or target / "debug" / package).resolve()
            if not os.access(binary, os.X_OK):
                build = "make protostar" if args.cluster else "cargo build --locked -p starship-vehicled"
                raise ValueError(f"{binary} is unavailable. Run {build}.")
            runtime = Path(stack.enter_context(TemporaryDirectory(prefix="protostar-ui-")))
            path = runtime / "vehicle.sock"
            env = os.environ.copy()
            for key in ("STARSHIP_VEHICLE_POLICY", "STARSHIP_VEHICLE_BOARD_SOCKET",
                        "STARSHIP_VEHICLE_LOCAL_GROUP_ONLY"):
                env.pop(key, None)
            env.update(
                STARSHIP_VEHICLE_LOCAL_SOCKET=str(path),
                STARSHIP_PROTOSTAR_DEVICE=str(simulator.device_path.absolute()),
                STARSHIP_VEHICLE_BENCH="1",
            )
            if args.cluster:
                env["STARSHIP_RUNTIME_DIR"] = str(runtime)
            else:
                env["XDG_RUNTIME_DIR"] = str(runtime)
            process = await asyncio.create_subprocess_exec(
                str(binary), "cluster", env=env, stderr=asyncio.subprocess.PIPE
            )
            stack.push_async_callback(stop_process, process)
            logs = asyncio.create_task(bench.read_logs(process.stderr))
            stack.push_async_callback(cancel_task, logs)
        else:
            path = args.vehicle_socket
        watcher = asyncio.create_task(bench.watch(path))
        stack.push_async_callback(cancel_task, watcher)
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True)
        thread.start()
        stack.push_async_callback(asyncio.to_thread, server.shutdown)
        print(f"ProtoStar visualizer: http://127.0.0.1:{server.server_port}/", flush=True)
        await stop.wait()


async def cancel_task(task):
    task.cancel()
    await asyncio.gather(task, return_exceptions=True)


async def stop_process(process):
    if process.returncode is None:
        process.terminate()
        try:
            await asyncio.wait_for(process.wait(), timeout=3)
        except TimeoutError:
            process.kill()
            await process.wait()
