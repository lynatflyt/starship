# Starship Isolation & Freedom From Interference (FFI) Architecture

Reference architecture for Starship's **4-tier defense-in-depth** compute topology—combining a bare-metal vehicle interface MCU, an inexpensive physically isolated instrument cluster SBC, a Type-1 hypervisor on the main compute unit, and container/capability sandboxing in infotainment userspace.

Related docs:
- [STARTUP_ARCHITECTURE.md](STARTUP_ARCHITECTURE.md) — Target hardware selection, power/wake sequencing, <200 ms backup camera, and fast-boot checklist.
- [XEN_HYPERVISOR.md](XEN_HYPERVISOR.md) — Main Compute Unit Xen Type-1 ARM64 EL2 static partitioning, isolated read-only ADAS stub, and `test-xen-isolation.sh`.
- [CLUSTER_HARDENING.md](CLUSTER_HARDENING.md) — Immutable read-only Cluster OS hardening, `starship-watchdog` bounded IPC probes, and minimal Yocto (`meta-starship`) path.
- [ProtoStar.MD](ProtoStar.MD) — ProtoStar 1.0 COBS/CRC-16 serial protocol and `#![no_std]` MCU types.
- [../firmware/protostar-vip/README.md](../firmware/protostar-vip/README.md) — `#![no_std]` ProtoStar VIP MCU firmware crate (power/wake supervisor, CAN-to-VHAL decoder, and hardware safety gate).
- [APP_MODEL.md](APP_MODEL.md) — Infotainment `libcontainer` + `starship-spawner` sandboxing and `AppBroker` capability enforcement.
- [CONNECTIVITY.md](CONNECTIVITY.md) — Infotainment-only `starship-phoned` (iPhone USB/BLE/A2DP/GNSS) isolation.

---

## 1. Architectural Overview (4-Tier Defense-in-Depth)

Modern in-vehicle systems mix safety-relevant instrumentation, real-time vehicle bus access, untrusted third-party apps, wireless phone stacks, and future ADAS workloads. Rather than placing all of these inside a single Linux kernel, Starship enforces strict **spatial, temporal, and communication isolation** across four independent hardware and privilege tiers:

```text
                        VEHICLE ELECTRICAL & SAFETY BUSES
   ┌───────────────────────────┬───────────────────────────────┬──────────────────────┐
   │  Body / Powertrain CAN    │  12 V B+ / IGN / Reverse Trig │  Cabin Chime Speaker │
   └─────────────┬─────────────┴───────────────┬───────────────┴──────────┬───────────┘
                 │                             │                          │
                 ▼                             ▼                          │
┌─────────────────────────────────────────────────────────────────────────┴───────────┐
│ TIER 0: ProtoStar VIP MCU  (#![no_std] Rust on STM32 / RP2350)                      │
│  • Always-on ~30 µA sleep / CAN & door wake boss -> controls 6–36 V Buck-Boost EN   │
│  • Canonical CAN decoder (VHAL property + area model) over COBS + CRC-16 serial     │
│  • Hardware safety firewall (listen_only default; future ADAS actuation gate)       │
│  • Real-time <50 ms safety chimes + <200 ms RVC hardware display mux trigger        │
└─────────────────┬───────────────────────────────────────────────────┬───────────────┘
                  │ Dedicated USB/UART (/dev/ttyUSB0)                 │ 12 V / HW Mux
                  │ (COBS + CRC-16, strict schema)                    │ Trigger
                  ▼                                                   ▼
┌───────────────────────────────────────────┐       ┌─────────────────────────────────┐
│ TIER 1 / BOARD 1: Cluster SBC             │       │ Hardware Display Mux (<200 ms)  │
│  Radxa Zero 3E-class (~$20–$30, 1 GB RAM) │       │  Infotainment HDMI/eDP  +  RVC  │
│  • NO hypervisor, NO WAN, NO 3rd-party    │       └────────────────▲────────────────┘
│    code execution, minimal TCB            │                        │ Display Output
│  • Owns ProtoStar link & authoritative    │       ┌────────────────┴────────────────┐
│    starship-vehicled                      │       │ TIER 2 / BOARD 2: Main Compute  │
│  • Left 50%: local gauges & telltales     │       │  Behind radio (QCS6490 / RK3588)│
│    (speed, RPM, doors, locks)             │       │  Xen Type-1 Hypervisor          │
│  • Right 50%: composites safe native card │       │  (static vCPU & RAM pinning)    │
│    templates or bounded frame streams     │       │                                 │
└─────────────────────┬─────────────────────┘       │  ┌───────────────────────────┐  │
                      │                             │  │ Dom0 (Minimal Control)    │  │
                      │  Point-to-Point Car Eth     │  │  VirtIO backends, watchdog│  │
                      │  board0 (10.42.0.1 ↔ .2)    │  │  A/B OTA & DomU restart   │  │
                      │  • :9402 filtered telemetry │  └───────────────────────────┘  │
                      │  • :9401 bounded widget     │                                 │
                      └─────────────────────────────┼─►┌───────────────────────────┐  │
                                                    │  │ DomU 1: Infotainment      │  │
                                                    │  │  GPU (Turnip/Panthor),    │  │
                                                    │  │  starship-phoned, WAN     │  │
                                                    │  │  ┌─────────────────────┐  │  │
                                                    │  │  │ TIER 3: Apps        │  │  │
                                                    │  │  │  libcontainer +     │  │  │
                                                    │  │  │  seccomp + AppBroker│  │  │
                                                    │  │  └─────────────────────┘  │  │
                                                    │  └─────────────▲─────────────┘  │
                                                    │                │ virtio-vsock   │
                                                    │                ▼ (UI/telemetry) │
                                                    │  ┌───────────────────────────┐  │
                                                    │  │ DomU 2: Future ADAS /     │  │
                                                    │  │  Openpilot                │  │
                                                    │  │  SMMU camera/NPU pass-    │  │
                                                    │  │  through; actuation gated │  │
                                                    │  │  by Tier 0 VIP MCU        │  │
                                                    │  └───────────────────────────┘  │
                                                    └─────────────────────────────────┘
```

### Asymmetric Compute Budget (Hardware & QEMU Parity)

Starship intentionally models this hardware asymmetry in local QEMU development (`scripts/run-qemu.sh`):

| Domain | Target Silicon | QEMU Profile Default | Rationale |
| :--- | :--- | :--- | :--- |
| **Board 1 (Cluster)** | Radxa Zero 3E-class (RK3566, ~$20–$30, 1 GB RAM) | `1024 MB` RAM, `2` vCPUs, `virtio-gpu-gl` + Venus (`blob=on,venus=on,hostmem=256M` when `/dev/udmabuf` is accessible; fallback `virtio-gpu-gl`), `gtk,gl=on,show-cursor=on` | Target hardware keeps cluster footprint, boot time, and attack surface small; QEMU dev enables Venus `hostmem=256M` on both VMs when available for hardware-accelerated GL/Vulkan rendering. |
| **Board 2 (Main Unit)** | QCS6490 or RK3588 / RK3588S behind the radio | `4096 MB` RAM, `4` vCPUs, `virtio-gpu-gl` + Venus (`blob=on,venus=on,hostmem=256M` when `/dev/udmabuf` is accessible; fallback `virtio-gpu-gl`), `gtk,gl=on,show-cursor=on` | Headroom for rich Qt 6 Quick UI, maps/media, containerized apps, connectivity stack, and Xen DomU partitioning. |

---

## 2. The Four Isolation Tiers

### Tier 0: ProtoStar VIP MCU (Safety, Power & Bus Anchor)

The **Vehicle Interface Processor (VIP)** is a dedicated microcontroller running `#![no_std]` Rust (`crates/protostar-types` and [`firmware/protostar-vip`](../firmware/protostar-vip/README.md)) on **STM32** or **RP2350** silicon with zero dynamic allocation and zero OS attack surface.

- **~30 µA Always-On Wake & Power Boss:** Remains in `STOP2`/dormant sleep on constant 12 V (`B+`) while the main Linux boards sit at `0 mA`. Wakes on Body CAN activity (transceiver standby comparator) or dome-light GPIO, asserts `EN` on the 6–36 V automotive Buck-Boost supply to pre-boot both Linux boards while the driver enters, and sequences clean key-off power down ([STARTUP_ARCHITECTURE.md](STARTUP_ARCHITECTURE.md)).
- **Canonical CAN Decoder (VHAL Property + Area Model):** Translates vehicle-specific CAN frames into normalized ProtoStar signals organized by **property + area** (e.g., global `vehicle.speed` / `engine.rpm`, per-area `doors.<area>.ajar` / `doors.<area>.locked`, future HVAC zones) over COBS + CRC-16/IBM-3740 serial framing ([ProtoStar.MD](ProtoStar.MD)).
- **Hardware Safety Firewall & Future ADAS Actuation Gate:** Defaults to `write_mode: listen_only` (physical/firmware TX lockout). When future vehicle commands or ADAS steering/longitudinal actuation are enabled, the VIP MCU acts as an independent hardware gatekeeper—enforcing command allowlists, rate/torque clamps, vehicle-state interlocks (e.g., gear/speed checks), driver-override cutoffs, and dead-man heartbeats. No Linux domain holds direct raw CAN TX access.
- **Deterministic Real-Time Safety Outputs (<50 ms / <200 ms):** Drives safety-critical cabin chimes (seatbelt, door open in gear, ADAS takeover alerts) in **<50 ms** and triggers the **Reverse-View Camera (RVC) hardware display mux** in **<200 ms** independently of Linux boot, OTA updates, or kernel crashes.

### Tier 1 / Board 1: Physically Isolated Cluster SBC

Board 1 is a small, inexpensive SBC mounted directly behind the instrument cluster—recommended target **Radxa Zero 3E** (~$20–$30, quad Cortex-A55, 1 GB LPDDR4, GbE).

- **Physical Isolation, No Hypervisor Needed:** Because Board 1 runs only trusted first-party cluster binaries, it needs neither a hypervisor nor complex VM orchestration. Eliminating the hypervisor shrinks the Trusted Computing Base (TCB) and enables ~2–4 s cold boot to live gauges.
- **Zero External Attack Surface:** No WAN, no Wi-Fi, no Bluetooth, no consumer USB ports, and **zero third-party code execution**. Its only external data links are the serial ProtoStar cable to Tier 0 and the dedicated point-to-point `board0` Ethernet link (`10.42.0.1/24`) to Board 2.
- **Authoritative Vehicle State (`starship-vehicled`):** Board 1 is the sole owner of the ProtoStar TTY (`/dev/ttyUSB0`) and runs the authoritative `starship-vehicled` daemon (UID `10002`). It publishes fresh telemetry to the local cluster UI and exports a strictly filtered, read-only state feed (`tcp://10.42.0.1:9402`) to Board 2.
- **Split Cluster Compositing (50/50 Safety Boundary):**
  - **Left 50% (Driver Information):** Rendered strictly locally by `starship-shell` from local `starship-vehicled` observations (speedometer, RPM, doors, locks, telltales). Continues operating seamlessly even if Board 2 is unplugged, mid-OTA, or crashed.
  - **Right 50% (`ClusterWidget` Slot):** Accepts only **safe native card templates** (typed metadata rendered by trusted cluster QML templates, e.g., navigation maneuvers or now-playing cards) or **bounded, rate- and size-capped frame streams** over `board0` (`tcp://10.42.0.1:9401`). Board 1 never loads third-party executables or untrusted shaders from Infotainment; on disconnect or schema violation, `starship-compositor` cleanly collapses the slot back to its idle surface.

### Tier 2 / Board 2: Main Compute Unit & Xen Type-1 Hypervisor

Board 2 sits behind the center radio/infotainment fascia with ample thermal and compute headroom (**Qualcomm QCS6490** or **Rockchip RK3588 / RK3588S**, 4–8+ GB RAM). It runs the **Xen Type-1 bare-metal hypervisor** to isolate untrusted infotainment workloads from future real-time ADAS compute on the same SoC.

- **Static CPU & RAM Pinning (No Overcommit):** Every domain receives dedicated physical CPU cores (`vcpu` 1:1 pinned, no shared runqueues across safety/QM boundaries) and a statically carved physical RAM region enforced by ARM Stage-2 MMU page tables. Neither memory pressure nor CPU spin-loops in one VM can starve another.
- **Dom0 (Minimal Control & VirtIO Backend):**
  - Pinned to a minimal slice of efficiency cores and fixed RAM.
  - Runs a read-only minimal Linux control plane with **no GUI, no browser/media codecs, no WAN, and no third-party apps**.
  - Provides VirtIO storage/network/console backends, manages A/B OTA partition flips, monitors DomU heartbeats, and executes isolated DomU reboots.
- **DomU 1 (Starship Infotainment — QM Domain):**
  - Runs Starship's full infotainment stack: GPU (`Adreno 643` Turnip or `Mali-G610` Panthor), `starship-compositor`, `starshipd`, `starship-vehicled` (replica consumer over `board0`), `starship-phoned` (iPhone USB `usbmuxd`/`ipheth`, BlueZ BLE/A2DP/AVRCP, GNSS), and toggleable WAN (`iphone_wan`).
  - Completely isolated from DomU 2 memory and devices; only exchanges bounded UI/status telemetry with DomU 2 over **`virtio-vsock`** (no shared IP stack or raw Ethernet bridge).
- **DomU 2 (Future ADAS / Openpilot Domain):**
  - Statically pinned dedicated CPU cores, RAM, and **ARM SMMU (IOMMU) device passthrough** for forward/cabin cameras, radar/CAN-FD interfaces, and NPU accelerators.
  - Hardware SMMU prevents DMA from Infotainment's GPU, USB, or Wi-Fi controllers from ever reading or writing ADAS memory.
  - Sends visualization state (lane lines, lead car, alerts) to DomU 1 over `virtio-vsock`, and routes any future actuation commands through Tier 0's ProtoStar hardware safety gate.
- **Independent VM Crash & OTA Restart:** If DomU 1 kernel-panics, hits a GPU driver hang, or applies an A/B OTA update, Dom0 cleanly destroys and restarts DomU 1 alone—leaving DomU 2 (ADAS), Board 1 (Cluster gauges), and Tier 0 (VIP MCU chimes/RVC) completely uninterrupted.

### Tier 3: Infotainment Userspace & Container Isolation

Inside DomU 1, Starship applies defense-in-depth so individual apps and connectivity daemons cannot escalate to the infotainment OS or reach the cluster link ([APP_MODEL.md](APP_MODEL.md), [CONNECTIVITY.md](CONNECTIVITY.md)):

- **OCI Container Sandboxes (`libcontainer` + `starship-spawner`):** Every app runs in isolated `Mount + Pid + Ipc + Uts + Cgroup + Net` namespaces with `PR_SET_NO_NEW_PRIVS`, empty Linux capabilities, strict `seccomp-bpf`, and a shared read-only `runtime.erofs` root.
- **Resource & GPU Containment:** `cgroups v2` hard `memory.max`, `pids.max`, and foreground/background `cpu.weight` paired with `starshipd`'s `GpuWatchdog`.
- **Capability Broker (`AppBroker`) & Network Filtering:** Sandboxed apps receive only pre-brokered Wayland + `AppBroker` file descriptors (no ambient `/run/starship`, `/dev/ttyUSB*`, or `/dev/snd/*`). Apps default to `CLONE_NEWNET` (`none`); apps granted `network.internet` pass through a netns filter that unconditionally drops traffic to `10.42.0.0/24` (`board0`).
- **Dedicated Connectivity UID (`starship-phoned`):** Untrusted phone protocols (USB tethering, BLE GATT/ANCS, A2DP, NMEA GNSS) run in an unprivileged daemon (`UID 10008`) isolated from `starshipd` and sandboxed apps.

---

## 3. Freedom From Interference (FFI) Threat & Blast-Radius Matrix

| Fault or Threat Scenario | Affected Tier / Domain | Primary Containment Boundary | Blast Radius (What Degrades) | Unaffected Safety Functions & Recovery |
| :--- | :--- | :--- | :--- | :--- |
| **Third-party / infotainment app crashes, OOMs, or exploits a memory bug** | Tier 3 (App container inside DomU 1) | `libcontainer` namespaces, `seccomp-bpf`, `cgroups v2`, `AppBroker` capability checks, `CLONE_NEWNET` | Only that single app surface terminates or freezes; `starshipd` retries up to 3× then marks the zone faulted. | Other infotainment applets, `starship-phoned`, DomU 2 (ADAS), Board 1 Cluster gauges, and Tier 0 VIP MCU are completely unaffected. |
| **Infotainment Linux kernel panics or GPU driver hangs** | Tier 2 / DomU 1 (Infotainment VM) | Xen Stage-2 MMU, static vCPU pinning, ARM SMMU, physical board separation (`board0`) | Center infotainment display blanks/freezes briefly; Cluster Right-50% widget slot drops back to clean idle white. | **Board 1 Left-50% speedometer/RPM/telltales stay live at 60 fps**, Tier 0 chimes & <200 ms RVC mux stay active, and DomU 2 (ADAS) continues uninterrupted. Dom0 detects heartbeat loss and restarts DomU 1 independently. |
| **Bluetooth / USB / iPhone stack (`starship-phoned` or WAN) is compromised** | Tier 3 / DomU 1 (`UID 10008` or DomU 1 kernel) | Unprivileged UID + `AppBroker` -> Xen DomU 1 VM boundary -> `board0` firewall -> Board 1 zero-third-party policy -> Tier 0 `listen_only` / safety gate | Attacker is trapped inside `starship-phoned` (or at worst DomU 1). Cannot access Dom0, DomU 2 camera/NPU memory, Cluster executable space, or vehicle CAN TX. | Physical CAN bus remains completely unreachable; Cluster gauges remain authoritative from Tier 0; ADAS domain stays isolated by Xen + SMMU. |
| **Future ADAS / Openpilot VM hangs, crashes, or emits rogue torque/steering commands** | Tier 2 / DomU 2 (ADAS VM) | Xen static vCPU/RAM pinning + SMMU + Tier 0 VIP MCU hardware safety firewall & actuation gate | ADAS assistance disengages; `virtio-vsock` overlay to DomU 1 drops cleanly. | Tier 0 VIP MCU clamps/rejects out-of-envelope commands, trips dead-man timeout, and fires **<50 ms** takeover chime. Board 1 gauges and DomU 1 infotainment remain responsive; Dom0 restarts DomU 2 if safe. |
| **Malformed or flooded Right-50% cluster widget traffic over `board0`** | Board 2 → Board 1 link (`tcp://10.42.0.1:9401`) | Schema validation, strict size/rate limits, native template rendering (no remote code execution) | Right-50% widget slot rejects invalid frames or disconnects offending session and fades to idle white. | Left-50% driver gauges, `starship-vehicled`, and ProtoStar serial processing experience zero CPU/memory exhaustion. |
| **Main Compute Unit (Board 2) loses power or reboots for OTA while driving / shifting to Reverse** | Board 2 (Entire Main Unit) | Separate power rail / physical board isolation + Hardware Display Mux + Tier 0 VIP MCU | Infotainment screen and Right-50% widget unavailable during Board 2 reboot (~3–5 s). | **Backup camera displays in <200 ms** via hardware display mux on Reverse; **Board 1 Cluster gauges** and **Tier 0 chimes** operate without interruption. |

---

## 4. ISO 26262 FFI & Production SoC Alignment

### Mapping to ISO 26262 Freedom From Interference (Part 6 & Part 9)

ISO 26262 requires proving that lower-criticality **QM (Quality Management)** software (infotainment, media, Bluetooth, third-party apps) cannot cause cascading faults in higher-criticality **ASIL** functions (instrument cluster telltales, chimes, backup camera, ADAS actuation) across three dimensions:

1. **Spatial Isolation (Memory & Storage):**
   - *Board-level:* Separate physical silicon and RAM between Tier 0 MCU, Board 1 Cluster SBC, and Board 2 Main Compute Unit.
   - *SoC-level (Board 2):* Xen ARM Stage-2 MMU page tables enforce non-overlapping physical RAM regions per DomU; ARM SMMU (IOMMU) isolates DMA-capable peripherals (GPU, NPU, USB, cameras) so a compromised driver cannot perform arbitrary physical memory writes.
   - *Userspace-level (DomU 1):* `libcontainer` mount/PID/IPC namespaces and read-only `erofs` layers prevent cross-app tampering.
2. **Temporal Isolation (Execution & Timing):**
   - *Hard real-time (<50 ms chimes, CAN framing):* Offloaded entirely to bare-metal Tier 0 MCU—zero Linux scheduler jitter.
   - *Soft real-time (60 fps cluster gauges):* Runs on dedicated Board 1 silicon with no competing third-party workloads.
   - *Hypervisor (Board 2):* Xen **static vCPU-to-pCPU pinning** prevents Infotainment CPU bursts or interrupt storms from preempting Dom0 control tasks or DomU 2 ADAS inference loops.
3. **Communication Isolation (Data Integrity & Rate Bounding):**
   - *Tier 0 ↔ Board 1:* Fixed-width binary ProtoStar frames with COBS framing, CRC-16/IBM-3740 integrity checks, monotonic sequence verification, and staleness tracking.
   - *Board 1 ↔ Board 2:* Dedicated `board0` Ethernet link carrying only filtered read-only vehicle telemetry (`:9402`) and bounded widget templates/frames (`:9401`).
   - *DomU 1 ↔ DomU 2:* **`virtio-vsock`** point-to-point hypervisor sockets—eliminates shared virtual Ethernet switches, ARP/IP attack surface, and routing misconfigurations.

### Alignment with Qualcomm Snapdragon Digital Chassis & Ride Flex

Production automotive platforms such as **Qualcomm Snapdragon Digital Chassis** and **Snapdragon Ride Flex** consolidate Digital Cockpit (QM) and ADAS/Cluster (ASIL-B/D) onto a single high-integration SoC using a Type-1 hypervisor (**Qualcomm Gunyah** or **QNX Hypervisor**) paired with an on-chip safety island MCU:

| Production Single-SoC Concept (Ride Flex / Digital Chassis) | Starship Equivalent Today | Why This Architecture Transfers Cleanly |
| :--- | :--- | :--- |
| **On-Chip Safety Island / External Aurix Safety MCU** | **Tier 0: ProtoStar VIP MCU** (`#![no_std]` Rust on STM32/RP2350) | Identical responsibility split: wake/power boss, CAN/VHAL gateway, safety firewall, <50 ms chimes, and actuation gating. |
| **Isolated Cluster VM / Dedicated Cluster Controller** | **Board 1: Radxa Zero 3E Cluster SBC** | Physical board separation delivers stronger-than-VM FFI at ~$20–$30 while keeping identical `board0` IPC contracts (`starship-vehicled` + `ClusterWidget`) that later map 1:1 onto `virtio-vsock` or VirtIO-Net in a consolidated cockpit. |
| **Gunyah / QNX Type-1 Hypervisor (Static Partitioning + SMMU)** | **Board 2: Xen Type-1 Hypervisor** (static vCPU/RAM pinning + ARM SMMU) | Exercises the exact same static partitioning, independent DomU crash/OTA restart, and DMA-isolated passthrough discipline on open, mainline-supported RK3588 / QCS6490 boards. |
| **Inter-VM VirtIO / Gunyah Message Queues** | **`virtio-vsock`** between DomU 1 and DomU 2 | Preserves clean stream-oriented, non-IP inter-domain transport with identical guest userspace semantics when migrating from Xen to Gunyah or QNX. |

By maintaining these exact architectural seams from QEMU through dual-board RK3588/QCS6490 + Radxa Zero 3E prototypes, Starship achieves practical automotive Freedom From Interference today without waiting for proprietary OEM BSPs—and remains directly portable to consolidated single-SoC production targets.
