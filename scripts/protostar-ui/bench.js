"use strict";

const byId = id => document.getElementById(id);
const rows = byId("packets");
const numericFields = ["speed", "rpm"];
const edited = new Set();
const filter = byId("filter");
const freeze = byId("freeze");
const feedback = byId("feedback");
const packetRows = new Map();
let bench;
let frozenPackets;
let selected;
let updating = false;
let refreshNumber = 0;
let commandQueue = Promise.resolve();

function label(id, text, tone = "quiet") {
  const element = byId(id);
  element.textContent = text;
  element.dataset.tone = tone;
}

function reading(state, name, prefix, format) {
  const signals = state?.signals ?? {};
  const signal = signals[name];
  let status = "Unavailable";
  let tone = "quiet";
  if (state?.adapter_connected) {
    if (!Object.hasOwn(signals, name)) status = "Unsupported";
    else if (!signal) status = "Unknown";
    else if (signal.status === "stale") {
      status = "Stale";
      tone = "warning";
    } else if (signal.status === "current") {
      status = "Current";
      tone = "good";
    }
  }
  label(`${prefix}-status`, status, tone);
  label(`${prefix}-value`, status === "Current" ? format(signal.value) : "—",
    prefix === "door" && signal?.value === true ? "warning" : "quiet");
}

function render() {
  if (!bench) return;
  const { state, input, manifest, logs, device, managed, receiver, feed_error: feedError } = bench;
  const connected = state?.adapter_connected;
  const ready = state?.source_ready;
  const adapter = state?.adapter;
  label("receiver", {
    cluster: "Shared with the Starship cluster window",
    standalone: "Standalone starship-vehicled",
    external: "External cluster receiver",
  }[receiver]);
  label("session", connected ? "Adapter connected" :
    state ? "Adapter disconnected" : "Waiting for vehicled", connected ? "good" : "quiet");
  label("source", ready ? "Source ready" : "Source unavailable",
    ready ? "good" : connected ? "warning" : "quiet");
  label("adapter", adapter ? [
    adapter.adapter.name, adapter.adapter.profile, `FW ${adapter.adapter.firmware_version}`,
    adapter.write_mode === "listen_only" ? "Listen-only" : "Write enabled",
  ].join("  ·  ") : connected ? "Adapter details unavailable" : "Waiting for manifest");
  reading(state, "vehicle.speed", "speed", value => Number(value).toFixed(2));
  reading(state, "doors.driver.ajar", "door", value => value ? "Open" : "Closed");
  reading(state, "engine.rpm", "rpm", value => value.toLocaleString());
  reading(state, "doors.driver.locked", "lock", value => value ? "Locked" : "Unlocked");
  byId("feed-error").hidden = !feedError;
  if (feedError) label("feed-error", `Vehicled IPC · ${feedError}`, "warning");

  for (const field of numericFields) {
    if (!edited.has(field)) byId(field).value = input[field];
    byId(`send-${field}`).disabled = updating || !input.active || !input.source_ready;
  }
  for (const door of ["open", "closed"]) {
    byId(`door-${door}`).setAttribute("aria-pressed", String(input.door === door));
  }
  for (const lock of ["locked", "unlocked"]) {
    byId(`lock-${lock}`).setAttribute("aria-pressed", String(input.lock === lock));
  }
  byId("periodic").checked = !input.paused;
  byId("source-ready").checked = input.source_ready;
  byId("link").checked = input.link_up;
  byId("fragment").checked = input.fragment;
  byId("heartbeat").disabled = updating || !input.active;
  byId("inject").disabled = updating || !input.active;
  byId("attach").hidden = !managed;
  byId("attach").disabled = updating;
  byId("attach").textContent = input.attached ? "Detach PTY" : "Attach PTY";
  label("device", input.attached ? device : `${device} · detached`);
  label("manifest", JSON.stringify(manifest, null, 2));
  byId("receiver-panel").hidden = !managed;
  label("receiver-process", receiver === "cluster" ? "starship-supervisor" : "starship-vehicled");
  label("logs", logs.join("\n") || "Waiting for receiver diagnostics.");
  renderPackets();
}

function matches(packet) {
  if (filter.value === "all") return true;
  if (filter.value !== "session") return packet.kind === filter.value;
  return !["OBSERVATION", "HEARTBEAT"].includes(packet.kind) ||
    packet.crc !== "ok" || packet.issue || packet.detail.startsWith("Invalid");
}

function choosePacket(packet) {
  selected = packet;
  label("packet-title", packet.kind + (packet.sequence === null ? "" : ` #${packet.sequence}`));
  label("packet-size", `${packet.size} bytes${packet.truncated ? " · prefix shown" : ""}`);
  label("packet-hex", packet.hex);
  for (const [id, row] of packetRows) {
    row.querySelector("button").setAttribute("aria-pressed", String(id === packet.id));
  }
}

function makePacketRow(packet) {
  const row = document.createElement("tr");
  row.insertCell().textContent = `+${packet.time.toFixed(3)}s`;
  row.insertCell().textContent = packet.direction === "host" ? "Host → adapter" : "Adapter → host";
  const name = row.insertCell();
  const button = document.createElement("button");
  button.type = "button";
  button.textContent = packet.kind;
  button.setAttribute("aria-pressed", String(selected?.id === packet.id));
  button.addEventListener("click", () => choosePacket(packet));
  name.append(button);
  const detail = [packet.detail, packet.issue].filter(Boolean).join(" · ");
  if (detail) {
    const meta = document.createElement("span");
    meta.textContent = detail;
    name.append(meta);
  }
  row.insertCell().textContent = packet.sequence ?? "—";
  const crc = row.insertCell();
  crc.textContent = { ok: "OK", bad: "BAD", invalid: "—" }[packet.crc];
  crc.dataset.tone = packet.crc === "ok" ? "good" : "error";
  return row;
}

function renderPackets() {
  const packets = frozenPackets ?? bench?.packets ?? [];
  const visible = packets.filter(matches).slice(-100).reverse();
  const ids = new Set(visible.map(packet => packet.id));
  for (const [id, row] of packetRows) {
    if (!ids.has(id)) {
      row.remove();
      packetRows.delete(id);
    }
  }
  visible.forEach((packet, index) => {
    if (!packetRows.has(packet.id)) packetRows.set(packet.id, makePacketRow(packet));
    const row = packetRows.get(packet.id);
    if (rows.children[index] !== row) rows.insertBefore(row, rows.children[index] ?? null);
  });
  byId("empty").hidden = visible.length > 0;
  label("empty", packets.length ? "No packets match this filter." : "Waiting for serial traffic.");
  if (!selected && visible.length) {
    choosePacket(visible.find(packet => packet.kind === "HELLO") ?? visible[0]);
  }
}

async function refresh() {
  const number = ++refreshNumber;
  const response = await fetch("/api/bench", { signal: AbortSignal.timeout(5000) });
  if (!response.ok) throw new Error("The local bench server is unavailable.");
  const snapshot = await response.json();
  if (number === refreshNumber) {
    bench = snapshot;
    render();
  }
}

function command(update, message) {
  commandQueue = commandQueue.then(() => sendCommand(update, message));
}

async function sendCommand(update, message) {
  updating = true;
  try {
    const response = await fetch("/api/command", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(update),
      signal: AbortSignal.timeout(5000),
    });
    if (!response.ok) throw new Error((await response.json()).error);
    for (const field of numericFields) {
      if (Object.hasOwn(update, field) && byId(field).valueAsNumber === update[field]) {
        edited.delete(field);
      }
    }
    label("feedback", message, "good");
    await refresh();
  } catch (error) {
    label("feedback", error.message, "error");
  } finally {
    updating = false;
    render();
  }
}

for (const field of numericFields) {
  byId(field).addEventListener("input", () => edited.add(field));
}
byId("speed-form").addEventListener("submit", event => {
  event.preventDefault();
  command({ speed: byId("speed").valueAsNumber, sample: true }, "Speed sample sent.");
});
byId("rpm-form").addEventListener("submit", event => {
  event.preventDefault();
  command({ rpm: byId("rpm").valueAsNumber }, "Engine speed set.");
});
byId("door-open").addEventListener("click", () => command({ door: "open" }, "Driver door input set to open."));
byId("door-closed").addEventListener("click", () => command({ door: "closed" }, "Driver door input set to closed."));
byId("lock-locked").addEventListener("click", () => command({ lock: "locked" }, "Driver lock input set to locked."));
byId("lock-unlocked").addEventListener("click", () => command({ lock: "unlocked" }, "Driver lock input set to unlocked."));
byId("periodic").addEventListener("change", event => {
  const enabled = event.target.checked;
  command({ paused: !enabled }, enabled ? "Periodic speed resumed." : "Periodic speed paused.");
});
byId("source-ready").addEventListener("change", event => {
  const ready = event.target.checked;
  command({ source_ready: ready }, ready ? "Vehicle source restored." : "Vehicle source interrupted.");
});
byId("link").addEventListener("change", event => {
  const enabled = event.target.checked;
  command({ link_up: enabled }, enabled ? "Waiting for the host’s next HELLO." : "Serial traffic silenced.");
});
byId("fragment").addEventListener("change", event => {
  const enabled = event.target.checked;
  command({ fragment: enabled }, enabled ? "Fragmented writes enabled." : "Fragmented writes disabled.");
});
byId("heartbeat").addEventListener("click", () => command({ heartbeat: true }, "Heartbeat sent."));
byId("inject").addEventListener("click", () => command({ fault: byId("fault").value }, "Fault injected."));
byId("attach").addEventListener("click", () => {
  const attached = !bench.input.attached;
  command({ attached }, attached ? "PTY attached. Waiting for HELLO." : "PTY detached.");
});
filter.addEventListener("change", renderPackets);
freeze.addEventListener("click", () => {
  frozenPackets = frozenPackets ? null : [...(bench?.packets ?? [])];
  freeze.textContent = frozenPackets ? "Resume" : "Freeze";
  freeze.setAttribute("aria-pressed", String(Boolean(frozenPackets)));
  renderPackets();
});

async function poll() {
  try {
    if (!updating) await refresh();
  } catch (error) {
    byId("feed-error").hidden = false;
    label("feed-error", error.message, "warning");
  } finally {
    window.setTimeout(poll, 250);
  }
}

poll();
