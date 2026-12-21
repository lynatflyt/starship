# Starship Main Compute Unit — Xen Type-1 Hypervisor Architecture

This document explains how Starship uses the **Xen Type-1 Hypervisor** with **strict static CPU/RAM partitioning** on the **Main Compute Unit** (behind the radio) to isolate **Infotainment** from **ADAS / future Openpilot**, share single-board NVMe/NIC peripherals safely via **VirtIO**, and preserve an uninterrupted upgrade path to **Qualcomm Snapdragon Digital Chassis** hardware.

---

## 1. Why Xen with Static Partitioning?

Linux containers (`libcontainer`, namespaces, cgroups) provide strong userspace sandboxing *inside* Infotainment (e.g., isolating third-party Maps or Media apps from `starshipd` and `starship-phoned`). However, containers still share **one Linux kernel**:

- A Vulkan/GPU driver hang, kernel panic, or out-of-memory storm in Infotainment brings down every workload on the SoC.
- An OTA kernel update for Infotainment forces a full-system reboot of safety-adjacent workloads.
- Standard cloud virtualization (`KVM` / Xen `credit2` with memory ballooning) introduces **CPU oversubscription**, scheduler migration jitter, and **dynamic memory ballooning stalls** that violate automotive determinism.

Starship therefore enforces **Static Partitioning on Xen Type-1 (ARM64 EL2)**:

| Property | Starship Xen Policy | Mechanism |
| :--- | :--- | :--- |
| **Zero CPU oversubscription** | Strict 1:1 vCPU-to-pCPU pinning | Xen `sched=null` + `dom0_vcpus_pin` + explicit disjoint `cpus = [...]` per DomU |
| **Zero memory ballooning** | Fixed physical RAM per domain | `dom0_mem=512M,max:512M`, `autoballoon="off"` in `xl.conf`, `memory == maxmem` in every DomU |
| **Shared single-board I/O** | Safe NVMe & NIC partitioning without duplicating chips | Dom0 VirtIO / PV backends (`virtio-blk` / `xen-blkback`, `virtio-net` / `xen-netback`, `virtio-vsock`) |
| **Independent crash & OTA restart** | Infotainment can panic, OOM, or OTA-reboot freely | `on_crash = "restart"`, `on_reboot = "restart"` per DomU; zero shared kernel or userspace with ADAS |
| **Zero-WAN ADAS isolation** | ADAS domain has no internet/phone/USB tether attack surface | `adas-stub` attached solely to host-only `xenbr-adas0` / `virtio-vsock`; Dom0 `ip_forward=0` |

### Why `sched=null`?

Unlike general-purpose hypervisor schedulers (`credit2`), Xen's **`sched=null`** scheduler removes time-slicing completely: each vCPU is permanently assigned to a single physical CPU core (`1:1`). There are no scheduler queues, no vCPU migrations across clusters, and no lock contention between domains. If an operator misconfigures overlapping pCPUs, `xl create` fails deterministically at boot rather than silently oversubscribing cores.

---

## 2. Main Compute Unit Topology & Static Allocation Map

Starship keeps the **Instrument Cluster** on a **separate physical board/VM** (`10.42.0.1/24`), air-gapped from WAN/phone connectivity and directly attached to the **Tier 0 ProtoStar MCU**. The **Main Compute Unit** behind the radio runs Xen EL2 on an 8-core ARM64 SoC (**Qualcomm QCS6490**: 4× Cortex-A78 + 4× Cortex-A55, or **Rockchip RK3588**: 4× Cortex-A76 + 4× Cortex-A55) with 8 GiB RAM (6 GiB minimum in QEMU dev):

```text
+---------------------------------------------------------------------------------+
|                   MAIN COMPUTE UNIT (Behind the Radio — ARM64)                  |
|                                                                                 |
|  +-----------------------+  +-----------------------+  +---------------------+  |
|  | Dom0 (Alpine Control) |  | DomU 1: infotainment  |  | DomU 2: adas-stub   |  |
|  |  pCPUs: 0 (or 0-1)    |  |  pCPUs: 2, 3, 4, 5    |  |  pCPUs: 6, 7        |  |
|  |  RAM:   512 MiB fixed |  |  RAM:   4096 MiB fixed|  |  RAM:   1024 MiB    |  |
|  |  Role:  xl toolstack, |  |  Role:  starshipd,    |  |  Role:  Heartbeat   |  |
|  |   VirtIO-blk/net/vsock|  |   Qt 6 + libcontainer |  |   stub -> future    |  |
|  |   bridges (NO UI)     |  |   apps, starship-     |  |   Openpilot / radar |  |
|  |                       |  |   vehicled & phoned   |  |   cruise (NO WAN!)  |  |
|  +-----------+-----------+  +-----+-----+-----+-----+  +----------+----------+  |
|              |                    |     |     |                   |             |
|              |   xenbr-board0 <---+     |     +---> xenbr-adas0 <-+             |
|              |   (10.42.0.2/24)         |           (host-only IPC /            |
|              |                          |            virtio-vsock CID 10)       |
|              |   xenbr-wan0 <-----------+                                       |
|              |   (iphone_wan ONLY)                                              |
+--------------+------------------------------------------------------------------+
|            Xen Type-1 Hypervisor (ARM64 EL2, GICv3, sched=null)                 |
+--------------+------------------------------------------------------------------+
               |
               |  board0 (Dedicated L2 Ethernet — 10.42.0.0/24)
               v
+--------------------------------------+      +-----------------------------------+
|  Instrument Cluster Board / VM       | USB  | Tier 0: ProtoStar Safety MCU      |
|  (10.42.0.1/24 — Air-gapped, NO WAN) |<---->| (STM32 bare-metal/RTOS, CAN gate, |
|  starship-vehicled + cluster UI      |Serial|  power/wake, hardware watchdogs)  |
+--------------------------------------+      +-----------------------------------+
```

### Core & RAM Partitioning Table (8-Core QCS6490 / RK3588)

| Domain | Config File | Physical Cores (`cpus`) | vCPUs | Static RAM (`memory == maxmem`) | Network / IPC | Crash / OTA Policy |
| :--- | :--- | :--- | :---: | :---: | :--- | :--- |
| **Xen EL2** | [`deploy/xen/xen-boot.cfg`](../deploy/xen/xen-boot.cfg) | Hypervisor EL2 (all cores trap-handled) | — | ~256–512 MiB hypervisor reserve | GICv3 + Grant Tables | Static `sched=null` |
| **Dom0** | [`deploy/xen/dom0/xl.conf`](../deploy/xen/dom0/xl.conf) | **0** (dev `dom0_max_vcpus=1`; **0–1** LITTLE A55 in 8-core prod) | 1 (or 2) | **512 MiB** (`dom0_mem=512M,max:512M`) | Physical NICs bridged into `xenbr-*`; `ip_forward=0` | Minimal Alpine control plane |
| **DomU 1 (`infotainment`)** | [`deploy/xen/domains/infotainment.cfg`](../deploy/xen/domains/infotainment.cfg) | **2, 3, 4, 5** (4× big A78/A76) | 4 | **4096 MiB** | `board0` (`10.42.0.2/24`), `iphone_wan`, `mgmt0`, `adas0` | `on_crash = "restart"` |
| **DomU 2 (`adas-stub`)** | [`deploy/xen/domains/adas-stub.cfg`](../deploy/xen/domains/adas-stub.cfg) | **6, 7** (2× dedicated cores) | 2 | **1024 MiB** | **Private IPC ONLY** (`xenbr-adas0` / `virtio-vsock` CID 10; **NO WAN**) | `on_crash = "restart"` |

> **Total committed guest RAM:** `512 + 4096 + 1024 = 5632 MiB`, leaving ~512 MiB on a 6 GiB QEMU dev host (or ~2.5 GiB spare headroom on an 8 GiB RK3588 / QCS6490 board for DMA/CMA buffers and future ADAS camera pipelines).

---

## 3. VirtIO Device Sharing on Single-NVMe / Single-NIC Boards

Automotive SBCs like the Radxa Dragon Q6A (QCS6490) or Rock 5B (RK3588) have a single NVMe SSD / eMMC flash chip and one or two physical NICs. Xen's split-driver / VirtIO architecture lets Dom0 own the physical bus controllers while exposing strictly isolated virtual devices to each DomU:

### 1. Storage Isolation (`virtio-blk` / Xen `xen-blkback`)
- Dom0 owns the physical NVMe/eMMC controller and partitions it into separate raw volumes or LVM/file images:
  - `/var/lib/xen/images/starship-infotainment.img` (`access=rw`, read-only squashfs + user data overlay in production)
  - `/var/lib/xen/images/starship-adas-stub.img` (`access=ro`, immutable rootfs for ADAS; `scripts/setup-xen-dev.sh` keeps `/` read-only in `/etc/fstab` and mounts volatile `tmpfs` at `/var/log` (`32m`, `nosuid,nodev,noexec`), `/tmp` (`32m`, `nosuid,nodev`), and `/run` (`16m`, `nosuid,nodev`) via OpenRC `localmount`, with `starship-adas-stub` declaring `need localmount` so `supervise-daemon` and `adas-heartbeat.sh` can write telemetry continuously)
- Guests communicate over Xen grant-table ring buffers (`xen_blkfront` or Xen 4.17+ `specification=virtio` `virtio-blk`). Neither DomU can ever issue raw NVMe commands or read blocks belonging to the other domain.

### 2. Network Partitioning (`virtio-net` / Xen `xen-netback` + Dom0 Bridges)
Dom0's OpenRC service [`deploy/xen/dom0/starship-xen-domains`](../deploy/xen/dom0/starship-xen-domains) creates four strictly separated Layer-2 bridges and disables Dom0 IPv4 forwarding (`/proc/sys/net/ipv4/ip_forward = 0`):

- **`xenbr-board0`**: Bridges the physical/QEMU `board0` NIC (`52:54:00:42:00:00`) directly to `infotainment` (`52:54:00:42:00:02`, `10.42.0.2/24`) so `starship-vehicled` and `starshipd` talk to the external Cluster (`10.42.0.1/24`) identically to bare-metal or single-VM QEMU deployments.
- **`xenbr-wan0`**: Bridges the iPhone USB tether / WAN uplink (`52:54:00:42:00:20`) **exclusively** to `infotainment` (`iphone_wan`, `52:54:00:42:00:22`). `adas-stub` is never attached.
- **`xenbr-adas0`**: Strictly host-only internal bridge with **no physical uplink, no NAT, and no default route**, carrying private heartbeat/status telemetry (`10.43.0.1/24` <-> `10.43.0.2/24` / Dom0 `10.43.0.254/24`).
- **`xenbr-mgmt0`**: Optional development SSH bridge (omitted in locked-down vehicle production builds).

### 3. Low-Latency IPC (`virtio-vsock` / Xen `libxenvchan`)
For future high-rate ADAS HUD overlays (lane lines, lead-vehicle bounding boxes, radar cruise state) rendered by `starship-compositor` inside Infotainment, Starship targets **`virtio-vsock`** (e.g., `adas-stub` CID `10` -> `infotainment` CID `20`) or Xen grant-table **`libxenvchan`**. Because vsock bypasses the guest TCP/IP stack entirely, `adas-stub` can publish bounded telemetry frames without opening listening IP sockets.

### 4. GPU & Display Passthrough (Bare-Metal ARM64 Targets)
Dom0 runs completely headless (serial `hvc0` only). On bare-metal ARM64 targets (RK3588 Mali-G610 / QCS6490 Adreno 643), the GPU and display pipeline (DSI/eDP) are assigned directly to `infotainment` via ARM SMMU / Device Tree passthrough so Qt 6 Quick and `starship-compositor` run with native Vulkan/DRM performance while Dom0 and `adas-stub` never touch GPU memory.

---

## 4. Production Path: Snapdragon Digital Chassis & Tier 0 Safety Gate

This Xen ARM64 static-partitioning architecture is intentionally structured to map 1:1 onto production **Qualcomm Snapdragon Digital Chassis** cockpit/ADAS SoCs (**SA8295P**, **SA8775P**, **SA8255P**):

| Starship Phase 4 PoC (ARM64 Xen) | Production Target (Snapdragon Digital Chassis) |
| :--- | :--- |
| **Xen Type-1 Hypervisor (EL2)** | **Qualcomm Gunyah** Type-1 Hypervisor (or QNX Hypervisor) at ARM64 EL2 |
| `sched=null` + `cpus = [...]` | Gunyah static vCPU affinity & non-preemptive core partitioning |
| `memory == maxmem` + `autoballoon="off"` | Static Stage-2 MMU memory parcels (zero dynamic ballooning) |
| `virtio-blk` / `virtio-net` / `virtio-vsock` | Gunyah VirtIO-MMIO backends + shared-memory message queues |
| ARM SMMU DT passthrough (GPU / ISP) | **ARM SMMU v3** direct hardware passthrough (Adreno GPU -> Infotainment VM; Hexagon NPU / CSI cameras -> ADAS VM) |
| Independent `on_crash = "restart"` | Independent VM lifecycle & A/B OTA partition restarts per domain |

### Tier 0 Safety Invariant: ProtoStar MCU Hardware Safety Gate

A Type-1 hypervisor isolates Infotainment faults from the ADAS Linux VM, **but Linux (even inside a pinned DomU) is never trusted as the sole safety boundary for vehicle actuation**:

1. **No unchecked direct CAN TX from Linux:** Neither Dom0, `infotainment`, nor `adas-stub` is wired directly to vehicle steering/brake/throttle CAN buses with unrestricted write authority.
2. **Tier 0 ProtoStar MCU Safety Gate:** All vehicle bus I/O and any future ADAS longitudinal/lateral actuation requests MUST pass through the independent **Tier 0 ProtoStar MCU** (`crates/protostar-types`, bare-metal/RTOS firmware on an automotive MCU such as STM32/AURIX).
3. **Hardware-enforced bounds:** ProtoStar validates monotonic watchdogs, enforces physical torque/acceleration/jerk rate limits, honors immediate hardware driver-override cutouts (brake pedal / steering torque / physical cancel switch), and drops the CAN transceiver enable / safety relay in hardware if the ADAS domain misses its heartbeat deadline.

---

## 5. Developer Workflow & Verification

### 1. Check Host Dependencies & Inspect the Provisioning Plan
```bash
./scripts/setup-xen-dev.sh --check-deps
./scripts/setup-xen-dev.sh --dry-run
```

### 2. Run Static Partitioning & Isolation Config Checks (No VM Required)
```bash
./scripts/test-xen-isolation.sh
```
This verifies:
- `dom0_mem=512M,max:512M`, `dom0_max_vcpus=1`, `dom0_vcpus_pin`, `sched=null` in `deploy/xen/xen-boot.cfg`
- `autoballoon="off"` in `deploy/xen/dom0/xl.conf`
- `memory == maxmem`, strict 1:1 `cpus` pinning with **zero pCPU overlap** across Dom0, `infotainment`, and `adas-stub`, and `on_crash = "restart"` across all `deploy/xen/domains/*.cfg`
- `adas-stub` has **zero WAN interfaces**, isolated read-only storage (`access=ro`), volatile `tmpfs` mounts for `/var/log`, `/tmp`, and `/run` (with `localmount` enabled in OpenRC `boot` and `need localmount` in `starship-adas-stub`)
- `bash -n` / `sh -n` syntax on all scripts & OpenRC services
- Functional smoke test of `deploy/xen/adas-stub/adas-heartbeat.sh`
- Dry-run command verification of `setup-xen-dev.sh` and `run-xen.sh`
- Unit test of `check_stale_socket()` in `scripts/run-xen.sh` (unlinks stale Unix sockets, rejects regular files without deletion, and rejects active listening sockets)

### 3. Provision & Launch the ARM64 QEMU Xen Main Unit
```bash
# Provision Alpine ARM64 Dom0 + Xen packages + infotainment & adas-stub disks
./scripts/setup-xen-dev.sh

# Launch Main Compute Unit bridged to the Cluster VM over board0 (10.42.0.2 <-> 10.42.0.1)
./scripts/run-xen.sh --connect-cluster

# Or run headless for automated CI / SSH inspection (root@127.0.0.1:2224)
./scripts/run-xen.sh --headless --connect-cluster
```

### 4. Run Live Fault-Isolation Proof (`--live`)
With the provisioned Xen ARM64 QEMU image available:
```bash
./scripts/test-xen-isolation.sh --live --boot
```
This streams live heartbeats from `adas-stub`, injects both a graceful `xl reboot infotainment` and a hard `xl destroy infotainment` + recovery, and asserts `adas-stub` maintains strictly monotonic heartbeats with zero dropped beats.
