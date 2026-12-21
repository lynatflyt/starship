# Starship Automotive Cluster OS Hardening

Architecture, hardening profile, and Yocto production migration path for the safety-critical **Instrument Cluster** compute board (targeting **Radxa Zero 3E / RK3566**, **RK3588**, **i.MX8M Plus**, and **QEMU ARM64**).

---

## 1. Strategic Architecture: Alpine for Speed → Hardened RO → Minimal Yocto (Zero AGL Bloat)

| Stage | Base OS / Stack | Purpose | Cold-Boot & Footprint |
| :--- | :--- | :--- | :--- |
| **Dev & Bench Iteration** | Alpine Linux (`musl` + OpenRC + QEMU dev image) | Fast Rust/Qt 6 iteration (`scripts/build-alpine-musl.sh`, `push-bin.sh`, `dev-reload`) without multi-hour BitBake rebuilds | ~4–6 s in QEMU, seconds to cross-compile |
| **Stage 5.1: Hardened Alpine Cluster** | Immutable `erofs` / `squashfs` + `dm-verity` + `tmpfs` + `starship-watchdog` + stripped ARM64 kernel | Production-grade read-only Alpine rootfs for early in-vehicle hardware validation on Radxa Zero 3E | <3–5 s bare-metal, zero writable flash |
| **Stage 5.2: Minimal Yocto (`meta-starship`)** | Poky (`scarthgap`/`walnascar`) + `meta-qt6` + SoC BSP (`meta-rockchip` / `meta-qcom`) + `meta-starship` | Reproducible bare-metal automotive builds, pinned source provenance, SPDX 2.2 SBOM generation, A/B OTA readiness | <3–5 s bare-metal, minimal rootfs, zero AGL bloat |

### Why We Skip Stock Automotive Grade Linux (AGL) on the Cluster

Stock AGL (`meta-agl` / `agl-ivi` / `agl-cluster-demo`) bundles heavy infotainment plumbing—PipeWire/WirePlumber, Kuksa/VIS brokers, Chromium/WAM, Bluetooth/Wi-Fi daemons, and multi-gigabyte image layers. On a constrained ARM64 Cluster board (such as the Radxa Zero 3E), AGL bloat:
- Inflates cold-boot latency past the 3–5 s target.
- Expands the CVE and privilege-escalation surface on the driver instrument display.
- Duplicates functionality Starship already implements cleanly in lean, sandboxed Rust daemons (`starship-vehicled`, `starshipd`, `starship-compositor`, `starship-shell`).

Instead, Starship stays on Alpine for rapid bench iteration, locks down Alpine with Stage 5.1 artifacts (`deploy/cluster-hardened/`), and provides a clean, minimal Yocto layer (`deploy/yocto/meta-starship/`) for reproducible production hardware builds.

---

## 2. Immutable Read-Only Rootfs & Volatile Storage (`fstab.ro`)

Unexpected 12 V power loss (starter cranking drop, battery disconnect, or hard key-off) corrupts writable `ext4` root filesystems. The hardened Cluster profile eliminates persistent writes completely:

- **Root (`/`)**: Mounted `ro,noatime` from an immutable **EROFS** (primary, LZ4HC compressed for fast random block reads on eMMC) or **SquashFS-XZ** (fallback) image—optionally wrapped in **`dm-verity`** (`/dev/mapper/starship-root`) verified against a U-Boot FIT-signed root hash.
- **Volatile Runtime (`tmpfs`)**: `/run` (32 MB), `/tmp` (64 MB), `/var/log` (16 MB), `/var/tmp` (16 MB), and `/dev/shm` (64 MB for Wayland `wl_shm` buffers) are bounded `tmpfs` mounts with `nosuid,nodev,noexec,noatime`.
- **Zero Swap**: No swap partition (`CONFIG_SWAP` disabled, `vm.swappiness = 0`) to guarantee deterministic frame pacing and zero eMMC wear.
- **Zero Writable `/etc` Leaks**: `scripts/build-cluster-ro.sh` strips dev overlays (`starship-dev-overlay`), converts `/etc/resolv.conf` and `/etc/mtab` to volatile symlinks, removes world-writable permissions, and pre-bakes fontconfig caches into the read-only image.

### Recommended eMMC A/B OTA Partition Layout

```text
+---------------+-----------------+---------------------------------------------+
| Partition     | Filesystem      | Role                                        |
+---------------+-----------------+---------------------------------------------+
| boot_a/boot_b | FAT32 / FIT     | Signed U-Boot SPL/Falcon + Image + DTB      |
| rootfs_a      | EROFS (RO)      | Active immutable Starship Cluster rootfs    |
| verity_a      | dm-verity hash  | Merkle hash tree for rootfs_a               |
| rootfs_b      | EROFS (RO)      | Inactive A/B OTA staging slot               |
| verity_b      | dm-verity hash  | Merkle hash tree for rootfs_b               |
+---------------+-----------------+---------------------------------------------+
```

---

## 3. Privilege Separation, Identity Table & Zero Dev Surface

Production Cluster images strictly enforce Starship's least-privilege identity table and strip all interactive/debug surfaces per `deploy/cluster-hardened/prod-strip.list`:

| Identity | UID | GID | Supplementary Groups | Purpose & Permissions |
| :--- | :--- | :--- | :--- | :--- |
| `starship-userland` | `10001` | `10001` | — | Unprivileged userland / placeholder applets (`/sbin/nologin`) |
| `starship-cluster-vehicled` | `10002` | `10002` | `starship-vehicle-clients` (`10006`) | Owns `/dev/ttyUSB*` (`0600`) and `/run/starship-vehicle` (`0710`) |
| `starship-cluster-ui` | `10003` | `10003` | `starship-vehicle-clients` (`10006`) | Runs `starship-shell` Qt 6 cluster UI (`/sbin/nologin`) |
| `starship-display` | `10004` | `10004` | — | Runs `seatd` and `starship-compositor` (`/sbin/nologin`) |
| `starship-infotainment-vehicled` | `10005` | `10005` | `starship-vehicle-clients` (`10006`) | Reserved identity parity across Starship boards |
| `starship-vehicle-clients` | — | `10006` | — | Group access gate to `/run/starship-vehicle/vehicle.sock` and `vehicle-policy.json` (`0640`) |

### Production Strip Guarantees (`prod-strip.list` + `build-cluster-ro.sh`)

- **No SSH / Remote Shells**: `openssh*`, `dropbear`, `/etc/ssh`, `/root/.ssh`, `rsync`, `gdb`, `strace`, `tcpdump`, and `cloud-init` are removed.
- **No `dev-reload` or Dev Overlay**: `starship-dev-overlay` is removed, and `build-cluster-ro.sh` fails closed if `starshipd` contains the `dev-reload` feature marker.
- **No Serial / TTY Login Shells**: Interactive `getty`/`agetty` lines are removed from `/etc/inittab` and root's password is locked (`root:!:`).
- **No SUID/SGID Binaries**: All SUID/SGID bits are stripped before rootfs packaging.
- **No Infotainment Bleed**: `starship-phoned`, `starship-wan-net`, `starship-api-examples`, and `starship-example-widget` are excluded from Cluster images.

---

## 4. Hardware Watchdog & Stripped ARM64 Kernel

### Hardware Watchdog (`deploy/cluster-hardened/openrc/starship-watchdog`)

- Arms `/dev/watchdog` (backed by RK3566 `dw_wdt` with `CONFIG_WATCHDOG_NOWAYOUT=y`).
- Pets `/dev/watchdog` every 5 s **only** when both critical daemons pass **process-state + bounded application-level IPC probes** (`STARSHIP_WATCHDOG_PROBE_TIMEOUT=2s`):
  1. `starship-vehicled` is running (not `SIGSTOP`/`T`/`t`/`Z`/`X` in `/proc/<pid>/stat`) **and** responds within 2 s to a length-prefixed JSON `Request::GetState` probe over `/run/starship-vehicle/vehicle.sock` (dropping probe credentials to UID `10003` / GID `10006` when run as root so `SO_PEERCRED` policy grants `get_state`).
  2. `starshipd` is running (not stopped/zombie) **and** its single-threaded Tokio event loop responds within 2 s with a valid `'0'`/`'1'` state byte on `/run/starship/starship-*/cluster-widget-state.sock`.
- If either daemon crashes, deadlocks, or receives `SIGSTOP` (even though its PID and bound socket still exist), the probe fails immediately; after 3 consecutive failures (15 s), `starship-watchdog` logs a critical fault and exits **without** writing Magic Close (`'V'`), letting the SoC hardware watchdog force a clean hardware reset. Both IPC probes prefer `python3` when present and fall back to `socat` (with `setpriv` credential drop for `vehicle.sock`), so `socat` is explicitly allowlisted in `deploy/cluster-hardened/prod-strip.list` (`allow-package:socat`) and installed in `starship-cluster-image.bb`.

### Kernel Hardening (`sysctl-cluster.conf` & `kernel/cluster-arm64.cfg`)

- **Fail-Fast Recovery**: `kernel.panic = 3`, `kernel.panic_on_oops = 1`, `kernel.hung_task_panic = 1`, `kernel.softlockup_panic = 1`, `kernel.sysrq = 0`.
- **Network Isolation**: IPv4 forwarding disabled (`0`), IPv6 disabled (`1`), ICMP redirects and source routing disabled, strict reverse-path filtering (`rp_filter = 1`), hardened BPF JIT (`2`).
- **Info-Leak Protection**: `kernel.dmesg_restrict = 1`, `kernel.kptr_restrict = 2`, `kernel.yama.ptrace_scope = 3`, `kernel.kexec_load_disabled = 1`, `fs.suid_dumpable = 0`.
- **Stripped ARM64 Kernel Fragment (`cluster-arm64.cfg`)**:
  - `CONFIG_PREEMPT=y`, `CONFIG_HZ_1000=y`, `CONFIG_HIGH_RES_TIMERS=y`.
  - Monolithic (`=y`) `EROFS_FS`, `SQUASHFS`, `OVERLAY_FS`, `DM_VERITY`, `MMC_DW_ROCKCHIP`, `DRM_PANFROST`, `DRM_ROCKCHIP`, `USB_SERIAL_FTDI_SIO`, `DWMAC_ROCKCHIP`, `DW_WATCHDOG`, `SECCOMP_FILTER`, and cgroups/namespaces for `starshipd` sandboxing—allowing **zero-`initramfs` U-Boot Falcon Mode** cold boot.
  - Explicitly disables Wi-Fi (`WLAN`/`CFG80211`/`MAC80211`), Bluetooth (`BT`), audio (`SOUND`/`SND`), NFS/CIFS, `DEBUG_FS`, `FTRACE`, `KPROBES`, `DEVMEM`, `SWAP`, and `HIBERNATION`.

---

## 5. Building & Verifying Hardened Images

### Build a Hardened Read-Only Rootfs Image

```bash
# Build EROFS (automatically falls back to SquashFS if mkfs.erofs is absent)
./scripts/build-cluster-ro.sh \
    --rootfs-dir /path/to/staged-cluster-rootfs \
    --output out/starship-cluster.erofs \
    --format erofs

# Dry-run validation + SHA-256 manifest generation (no mkfs.erofs required)
./scripts/build-cluster-ro.sh \
    --dry-run \
    --rootfs-dir /path/to/staged-cluster-rootfs \
    --output out/starship-cluster.erofs
```

Outputs:
- `out/starship-cluster.erofs` (immutable rootfs image)
- `out/starship-cluster.erofs.sha256` (image digest)
- `out/starship-cluster.erofs.sha256.manifest` (sorted per-file SHA-256 manifest)
- `out/starship-cluster.erofs.verity` & `.roothash` (when `veritysetup` is installed)

### Run Automated Hardening Verification Suite

```bash
./scripts/test-cluster-hardening.sh
```

Verifies script syntax, `fstab.ro`, `sysctl-cluster.conf`, `cluster-arm64.cfg`, `starship-watchdog` bounded IPC probe invariants, `meta-starship` BitBake recipes & `LIC_FILES_CHKSUM`, mock rootfs stripping (including negative tests rejecting `dev-reload` and mismatched UIDs/GIDs), optional `veritysetup` smoke check, and live vs `SIGSTOP` vs hung-socket regression tests for `starship-watchdog`.

### Yocto Bare-Metal Production Build (`meta-starship`)

See [deploy/yocto/meta-starship/README.md](../deploy/yocto/meta-starship/README.md) for adding `meta-starship` to Poky (`scarthgap`/`walnascar`) + `meta-qt6` + `meta-rockchip` (Radxa Zero 3E) or `meta-qcom` and generating `starship-cluster-image` with SPDX SBOM archives.

---

## 6. Power-Cut Endurance & Cold-Boot (<3–5 s) Verification Checklist

Before deploying a Cluster image into a vehicle, complete every item below on target hardware (e.g., Radxa Zero 3E + ProtoStar MCU + 6–36 V automotive buck-boost):

### A. Power-Cut Endurance & Storage Integrity
- [ ] **Read-only mount verification**: Confirm `mount | grep ' on / '` shows `ro,noatime` (`erofs` or `squashfs`) and `touch /etc/probe` fails with `EROFS (Read-only file system)`.
- [ ] **Zero swap & bounded tmpfs**: Confirm `swapon --show` is empty and `/tmp`, `/run`, `/var/log`, `/var/tmp`, `/dev/shm` are all `tmpfs` with `nosuid,nodev,noexec`.
- [ ] **100× hard power-cut stress test**: Cycle 12 V input abruptly (zero Linux shutdown signal) 100 consecutive times while `starship-shell` is rendering 60 FPS gauges; verify 100/100 clean boots with zero filesystem errors, zero eMMC `ext4` journal replays, and identical `dm-verity` root hash.
- [ ] **Starter cranking brownout test (ISO 16750-2)**: Drop input supply from 12.6 V to 6.5 V for 2.5 s while Cluster is running; verify the automotive buck-boost + optional LiFePO4/supercap buffer rides through without resetting the SoC.
- [ ] **dm-verity tamper rejection**: Flip 1 bit in a test `rootfs` partition block and verify kernel `dm-verity` immediately rejects the corrupted read and triggers panic/reboot (`kernel.panic = 3`).

### B. Watchdog & Security Hardening
- [ ] **Watchdog hang recovery**: Inject a stall (`kill -STOP` on `starship-vehicled` or `starshipd`) on a bench test build; confirm `starship-watchdog` logs 3 consecutive failures and the SoC hardware watchdog resets the board automatically within ~30 s.
- [ ] **Zero remote/console attack surface**: Confirm no listening SSH ports (`ss -tlnp` shows only board-link `10.42.0.1:9401` and `10.42.0.1:9402`), no serial login prompt on UART, and `root` password is locked.
- [ ] **Permission boundary audit**: Confirm `/dev/ttyUSB0` is `0600 10002:10006`, `/run/starship-vehicle` is `0710 10002:10006`, `/etc/starship/vehicle-policy.json` is `0640 0:10006`, and `starshipd` was built without `dev-reload`.

### C. Cold-Boot Budget (<3–5 s Door-Open to Speedometer Frame)
- [ ] **Bootloader (U-Boot SPL + Falcon Mode)**: **<0.5 s** (timeout = `0`, zero network/USB boot scanning).
- [ ] **Monolithic ARM64 Kernel (no `initramfs`)**: **<1.0 s** (`cluster-arm64.cfg`, `quiet`, `root=/dev/... rootfstype=erofs ro rootwait`).
- [ ] **Parallel Init + `seatd` + `starship-vehicled` + `starshipd`**: **<1.0 s** (`rc_parallel="YES"` or parallel systemd units; zero `udev-settle` / DHCP waits).
- [ ] **First Rendered Cluster Speedometer Frame (`presented-main`)**: **<1.5 s** (pre-baked `/var/cache/fontconfig`, `--release` LTO binaries, hardware Panfrost/Panthor GPU acceleration—no `llvmpipe` fallback).
- [ ] **Total Measured Cold-Boot (Power-Good → First Speedometer Frame)**: **≤ 4.0 s** (within the **3–5 s** ProtoStar door-open pre-boot window).
