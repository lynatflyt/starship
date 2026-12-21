# Starship Hardware & Startup Architecture

Reference notes for moving Starship from container/QEMU prototypes onto real in-vehicle hardware with **fast boot (<3–5 s)**, **instant backup camera (<200 ms)**, **starter cranking tolerance**, **zero 12 V overnight drain**, and **long-lived ARM performance**.

> Related docs: [ISOLATION_ARCHITECTURE.md](ISOLATION_ARCHITECTURE.md) (4-tier FFI topology), [XEN_HYPERVISOR.md](XEN_HYPERVISOR.md) (Main Compute Unit Xen Type-1 partitioning), [CLUSTER_HARDENING.md](CLUSTER_HARDENING.md) (read-only Cluster OS & watchdog), and [../firmware/protostar-vip/README.md](../firmware/protostar-vip/README.md) (`#![no_std]` VIP MCU firmware).

---

## 1. Core Automotive Requirements

| Requirement | Target | Why Naive Approaches Fail |
| :--- | :--- | :--- |
| **Backup camera** | **<200 ms** on Reverse | Even a heavily trimmed Linux + Qt 6 boot takes ~2.5–5 s; waiting for OS boot before showing rear video is unsafe. |
| **Main cluster / UI** | Ready when driver sits & starts (**~3–5 s** cold boot) | Generic cloud/desktop Linux stacks burn 15–30 s in bootloader timeouts, large `initramfs` probing, `udev-settle`, and sequential init scripts. |
| **Overnight 12 V drain** | **<1 mA** Starship quiescent draw (car resting budget is ~30–50 mA total) | Leaving an SBC or tablet in `s2idle` / S3 sleep draws ~0.5–2.0 W (~40–170 mA @ 12 V), draining the starter battery over days/weeks. |
| **Starter cranking** | Ride through **6–9 V** dips for 1–3 s (ISO 16750-2) | Direct 12 V buck converters drop out during engine cranking, rebooting or corrupting storage. |
| **Cabin environment** | **-20 °C to +80 °C** parked | Consumer tablet Li-Ion/LiPo pouch cells swell or vent at summer dashboard temperatures and refuse charging below 0 °C. |
| **ARM S4 hibernate** | **Avoid** on consumer ARM devices | ARM64 lacks ACPI S4; restoring memory snapshots across signed Qualcomm `.mbn` DSPs, MIPI-DSI panels, and `depthcharge`/Android bootloaders is fragile. |

---

## 2. Power, Wake & Cranking Architecture

Instead of relying on Linux S3/S4 sleep on the main compute boards, **keep the main ARM boards completely powered off (0 mA)** when parked and use the **ProtoStar MCU** (`crates/protostar-types` / [`firmware/protostar-vip`](../firmware/protostar-vip/README.md)) as the always-on power/wake supervisor.

### How the "Door-Open Pre-Boot" Works Without a Circular Power Loop

Modern vehicles already keep a Body Control Module (BCM) powered on constant 12 V (`B+` / Terminal 30) in a ~1–5 mA sleep state. When the driver unlocks the doors or pulls the handle, the BCM wakes up and wakes the interior/body CAN bus.

ProtoStar piggybacks on that exact mechanism at **~20–50 µA (0.02–0.05 mA)** total parked draw:

1. **Always-On Deep Sleep (`B+` rail):**
   * **ProtoStar MCU** (e.g., STM32 in `STOP2` mode): ~2–15 µA
   * **Quiescent automotive LDO** (12 V → 3.3 V for MCU only): ~2–10 µA
   * **CAN Transceiver in Standby** (`STB` pin high, e.g., `TJA1042`, `MCP2562`, `TCAN1044`): ~10–15 µA. TX/RX are disabled; an ultra-low-power wake comparator monitors `CANH`/`CANL` and pulls `RXD` LOW on bus activity.
   * **Non-CAN fallback (older vehicles):** Add a secondary GPIO wake line (via resistor divider/optocoupler) tied to the **dome light / door-pin switch / power-lock pulse**.
   * **Note on vehicle wiring:** On many cars, the **OBD-II diagnostic gateway** stays silent until ignition (`IGN`), whereas **Body/Comfort CAN** behind the BCM or head unit wakes on door unlock. Tap Body CAN for pre-boot wake.

2. **Wake Sequence (Pre-Boot While Driver Enters Vehicle):**
   ```text
   Keyfob Unlock / Door Open
         │
         ▼ (CAN RXD LOW IRQ or Dome-Light GPIO IRQ)
   ProtoStar MCU wakes from ~30 µA STOP mode
         │
         ├──► Asserts EN on 6–36 V Buck-Boost (+ LiFePO4 buffer)
         │          └──► Cluster + Infotainment ARM boards cold-boot (~3–5 s)
         │               while driver sits down & buckles up
         ├──► Caches initial CAN signals in RAM (doors.driver.ajar, locked, etc.)
         │
         └──► Receives HELLO from starship-vehicled → replies MANIFEST + state
   ```

3. **False-Wake & Key-Off Handling:**
   * **Grabbed something from the car without starting:** If `IGN`/`ACC` remains LOW and CAN traffic goes quiet for ~1–2 minutes, ProtoStar signals Linux to shut down cleanly, drops `EN` on the buck-boost, and returns to ~30 µA sleep.
   * **Normal Key-Off:** When `IGN` drops, ProtoStar keeps `EN` high long enough (~15–30 s) for Linux to flush logs/unmount cleanly, then cuts main power.

### Starter Cranking Ride-Through (Without Tablet LiPo Hazards)

* **Primary Power Supply:** Use a **wide-input automotive Buck-Boost DC-DC converter (6–36 V input)** so 6–9 V starter cranking dips never brown out the 5 V / 12 V logic rails.
* **Buffer Cell (Optional but Recommended):** Pair the buck-boost with a small **LiFePO4 (LFP) 1S/2S UPS** or **supercapacitor bank**. Unlike consumer LiPo/LiCoO2 pouch cells, LiFePO4 is thermally stable up to ~60–70 °C without thermal runaway and provides clean shutdown hold-up if 12 V is abruptly disconnected.

---

## 3. Instant Backup Camera (<200 ms, OS-Independent)

Do not couple rear-view camera safety to Linux/Wayland startup:

* **Hardware Display Mux (Recommended):** Place a **dual-input LCD controller board** (supporting eDP/HDMI from the Infotainment SBC + CVBS/AHD camera input with a **12 V reverse-trigger wire**) or an external HDMI/AHD priority switch directly in front of the infotainment panel.
* Shifting into Reverse asserts 12 V on the trigger wire and hardware-switches the panel to the camera feed in **<200 ms**, regardless of whether Linux is cold-booting, updating, or crashed.

---

## 4. Target Compute Hardware Comparison

Starship uses an **asymmetric two-board compute split** (see [ISOLATION_ARCHITECTURE.md](ISOLATION_ARCHITECTURE.md)): a tiny, physically isolated **Cluster SBC** behind the gauge binnacle paired with a higher-performance **Main Compute Unit** behind the radio running Xen Type-1 virtualization for Infotainment and future ADAS domains.

Avoid low-end x86 (Intel Atom / N100) for long-term in-car use due to higher heat/watt in a sealed dash (~2–2.5× power draw vs. modern 6 nm ARM for similar compute).

| Platform | Target Role | CPU / GPU (Mainline Linux) | Perf / Efficiency | Boot & Power Notes | Verdict |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Radxa Zero 3E** (~$20–$30, RK3566) | **Cluster SBC (Board 1)** | 4× A55, 1 GB LPDDR4, GbE<br>**Mali-G52 EE** (Panfrost + Mesa) | ~1.5–3 W load (~0.8 W idle), ultra-small footprint | **~2–4 s cold boot** (no hypervisor, no WAN, zero third-party apps). Dedicated `board0` GbE link to the Main Unit + USB/UART to ProtoStar VIP MCU. Matches the QEMU `cluster` profile (`1024 MB / 2 vCPU`; dev QEMU enables `virtio-gpu-gl` Venus `hostmem=256M` when `/dev/udmabuf` is accessible and `show-cursor=on` on both `cluster` and `infotainment`). | **Recommended constrained Cluster SBC** |
| **Rockchip RK3588 / RK3588S** (e.g., `Rock 5B`, `Orange Pi 5`, `Core 3588E`) | **Main Compute Unit (Board 2)** | 4× A76 + 4× A55<br>**Mali-G610 MP4** (Panthor + Mesa) | ~3,100 GB6 MC, ~3,637 Vulkan @ ~8–10 W load (~3–4 W idle) | Boots via **U-Boot SPL + Falcon Mode** to GUI in **~3–5 s** on eMMC/NVMe; strong mainline Xen/KVM support for Dom0 + Infotainment/ADAS DomUs. Note: mainline exposes separate `card0` (display) & `card1` (`panthor`) DRM nodes—ensure compositor `dmabuf` selects `panthor` so Qt 6 doesn't fall back to `llvmpipe`. Mainline sleep/hibernate is still buggy, so use cold-boot + ProtoStar wake. | **Best Main Unit balance for <5 s ARM cold boot + open-source Mali/Panthor** |
| **Qualcomm QCS6490** (e.g., `Radxa Dragon Q6A`, `RUBIK Pi 3`) | **Main Compute Unit (Board 2)** | 4× A78 + 4× A55<br>**Adreno 643** (Freedreno + Turnip) | ~3,330 GB6 MC, ~3,550 Vulkan @ **~6.4 W load** (~2.5 W idle) | **Best perf/watt** (~2.5× Intel N100 efficiency) and longer CPU/Vulkan runway for Xen Infotainment + future ADAS DomUs. **Caveat:** Stock EDK2 UEFI boots slowly (~30 s) unless stripped to Qualcomm's Yocto boot chain (~8.5 s), and Suspend-to-RAM is broken on current desktop images. | **Best Main Unit ARM perf/watt if boot chain is stripped** |
| **NXP i.MX8M Plus SoM** (Toradex / Variscite) | **Industrial Cluster SBC** | 4× A53 + Cortex-M7<br>Vivante (Etnaviv) | Lower GPU ceiling, true `-40°C` to `+85°C/+105°C` automotive silicon | **~2–4 s cold boot** (Falcon Mode) and **~60–150 mW** true `deep` sleep; native CAN without USB adapters. | **Best industrial-temp cluster-only alternative** |
| **Lenovo IdeaPad Duet 3** (`google-wormdingler` ARM tablet) | **Bench / Prototype** | SD 7c Gen 2 (2× A76 + 6× A55)<br>Adreno 618 | Mid-range (~1,900 GB6 MC), ~1 W idle | Best unlocked **Lenovo ARM tablet** (`depthcharge` + GBB flags remove boot delay; `community`-tier mainline Linux + Mesa). Uses `s2idle` (no S4). | **Best cheap Lenovo bench/prototype tablet** |
| **OnePlus Pad 3 / 4** (Unlocked ARM tablet) | **Bench / Prototype** | Snapdragon 8 Elite / `SM8850` | Flagship CPU/GPU headroom | Community mainline 7.x trees with working `s2idle` (~0.35%/hr on Pad 4). Android unlocked-boot splash + USB-C PD/OTG hub caveats + LiPo cabin heat risk. | **Best flagship ARM tablet prototype** |

---

## 5. Software Fast-Boot Checklist

### Implemented in QEMU Dev (`scripts/setup-qemu-dev.sh` & `deploy/openrc/`)
* **Eliminated `udev-settle` and `local` wait chains:** `starship-vehicled` already polls for `/dev/ttyUSB0` every 250 ms (`crates/starship-vehicled/src/cluster.rs`), and `seatd`/`udev` handle DRM/input devices asynchronously.
* **Trimmed `initramfs`:** Reduced `/etc/mkinitfs/mkinitfs.conf` from ~36.6 MB of cloud/RAID/Hyper-V/NVMe/SCSI modules down to `base ext4 virtio`.
* **Bootloader & kernel command line:** Set Limine `timeout: 0`, added `quiet`, and stripped cloud-init `ena/gve/mana` module/serial-autodetect bloat.
* **Stripped cloud-image services & parallelized OpenRC:** Removed `cloud-init-local`, `cloud-getty`, `hwdrivers`, `mdev`, `acpid`, `swap`, and `chronyd`; enabled `rc_parallel="YES"`; moved `virtio_gpu`, `ftdi_sio`, `overlay`, `virtio_net` into `/etc/modules` (`boot` runlevel); pre-generated `/var/cache/fontconfig` (`fc-cache -f`).

### Next Steps for Bare-Metal ARM Target
1. **No-`initramfs` monolithic kernel:** Compile eMMC/NVMe, `ext4`, DRM (`panthor` or `msm`), and `ftdi_sio`/`can` drivers directly into the kernel (`=y`) and pass `root=/dev/... rootwait` directly from U-Boot Falcon Mode—cuts ~1.5–3 s of bootloader + initramfs unpacking.
2. **Native DRM/libinput backend in `starship-compositor`:** Remove the `seatd` + `weston --drm` nesting hop (`crates/starshipd/src/main.rs`) so `starship-compositor` drives KMS/DRM directly (critical on RK3588 dual-DRM `card0`/`card1`).
3. **Release builds + LTO:** Build all target binaries with `--release` (`CARGO_PROFILE=release`).
4. **Read-only rootfs (`squashfs` / `erofs` + `overlayfs`):** Prevents filesystem corruption on unexpected power loss and speeds up block reads on eMMC/NVMe.
