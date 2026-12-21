# `meta-starship` — Minimal Automotive Cluster Yocto Layer

`meta-starship` is a lean Yocto/OpenEmbedded layer (`scarthgap` / `walnascar` compatible) that builds Starship's Rust instrument cluster binaries (`starship-vehicled`, `starshipd`, `starship-compositor`, `starship-shell`, `starship-placeholder`) into a tiny, reproducible, read-only automotive Linux image (`starship-cluster-image.bb`) with SPDX SBOM generation and zero Automotive Grade Linux (AGL) infotainment bloat.

## Why No Stock AGL?

Stock Automotive Grade Linux (`meta-agl` / `agl-ivi`) bundles heavy infotainment stacks (PipeWire/WirePlumber, Kuksa/VIS brokers, Chromium/WAM, Bluetooth/Wi-Fi managers, multi-GB images) that slow cold boot and expand the safety-critical attack surface. Starship's instrument cluster only needs a monolithic ARM64 kernel, DRM/Wayland + Mesa + Qt 6 Quick, hardware watchdog, and Starship's sandboxed Rust binaries.

## Supported Hardware Targets

| Target Board | BSP Layer | `MACHINE` Example | GPU Driver |
| :--- | :--- | :--- | :--- |
| **Radxa Zero 3E (RK3566)** | `meta-rockchip` | `radxa-zero-3e` (or `rockchip-rk3566`) | Panfrost (Mali-G52) |
| **Rockchip RK3588 (Rock 5B)** | `meta-rockchip` | `rock-5b` | Panthor (Mali-G610) |
| **Qualcomm QCS6490 (Dragon Q6A / RUBIK Pi 3)** | `meta-qcom` | `qcs6490-rb3gen2-core-kit` | Freedreno / Turnip |
| **NXP i.MX8M Plus** | `meta-freescale` | `imx8mp-lpddr4-evk` | Etnaviv (Vivante) |
| **QEMU ARM64 (CI / Bench)** | `poky` | `qemuarm64` | VirtIO-GPU |

## Quick Start (Poky + `meta-rockchip` for Radxa Zero 3E)

1. Clone Poky (`scarthgap`) and required layers:
   ```bash
   git clone -b scarthgap https://git.yoctoproject.org/poky
   git clone -b scarthgap https://git.openembedded.org/meta-openembedded
   git clone -b 6.8 https://code.qt.io/yocto/meta-qt6.git
   git clone -b scarthgap https://git.yoctoproject.org/meta-rockchip
   # Or for Qualcomm QCS6490:
   # git clone -b scarthgap https://github.com/qualcomm-linux/meta-qcom.git
   ```

2. Initialize a build environment:
   ```bash
   source poky/oe-init-build-env build-cluster
   ```

3. Add layers to `conf/bblayers.conf`:
   ```bitbake
   BBLAYERS ?= " \
     /path/to/poky/meta \
     /path/to/poky/meta-poky \
     /path/to/meta-openembedded/meta-oe \
     /path/to/meta-qt6 \
     /path/to/meta-rockchip \
     /path/to/starship/deploy/yocto/meta-starship \
   "
   ```

4. Configure `conf/local.conf` for hardened read-only ARM64 cluster builds with SPDX SBOM and the stripped cluster kernel fragment:
   ```bitbake
   MACHINE = "radxa-zero-3e"
   DISTRO_FEATURES:append = " wayland opengl systemd usrmerge"
   DISTRO_FEATURES:remove = " x11 bluetooth wifi nfs alsa pulseaudio 3g nfc"
   INIT_MANAGER = "systemd"

   # Reproducible SBOM / SPDX 2.2 generation (required for automotive compliance)
   INHERIT += "create-spdx"

   # Optional: build from local Starship checkout instead of remote git
   # INHERIT += "externalsrc"
   # EXTERNALSRC:pn-starship-cluster = "/path/to/starship"

   # Optional: apply Starship's stripped ARM64 cluster kernel fragment
   # (in a linux-*.bbappend: SRC_URI += "file://cluster-arm64.cfg")
   ```

5. Build the immutable cluster image and SPDX archive:
   ```bash
   bitbake starship-cluster-image
   ```

   Artifacts are written to `tmp/deploy/images/${MACHINE}/`:
   - `starship-cluster-image-${MACHINE}.rootfs.erofs`
   - `starship-cluster-image-${MACHINE}.rootfs.squashfs-xz`
   - `starship-cluster-image-${MACHINE}.rootfs.spdx.tar.zst`

## Verifying Integrity with `dm-verity`

To wrap the EROFS image in a `dm-verity` Merkle hash tree for verified boot:
```bash
veritysetup format \
  tmp/deploy/images/${MACHINE}/starship-cluster-image-${MACHINE}.rootfs.erofs \
  tmp/deploy/images/${MACHINE}/starship-cluster-image-${MACHINE}.rootfs.verity
```
Pass the resulting `Root hash` (signed via FIT image / U-Boot verified boot) on the kernel command line (`dm-mod.create=...`).

## Hardware Watchdog & Verification

- `starship-cluster-image.bb` installs `watchdog` and `socat` (alongside `iproute2`). Under `systemd`, `starship-cluster_0.1.0.bb` configures `RuntimeWatchdogSec=15s` / `RebootWatchdogSec=30s`; under OpenRC/`sysvinit`, it installs `deploy/cluster-hardened/openrc/starship-watchdog`, which checks `/proc/<pid>/stat` (rejecting `SIGSTOP`/`T`/`t`/`Z`/`X`) and runs bounded IPC probes against `vehicle.sock` (`get_state`) and `cluster-widget-state.sock` (`'0'`/`'1'` byte), falling back to `socat` (with `setpriv` when run as root) so probes work without Python.
- Run `./scripts/test-cluster-hardening.sh` to validate `meta-starship` layer/recipe invariants, `LIC_FILES_CHKSUM`, `prod-strip.list` (`allow-package:socat`), hardened `fstab.ro` / `sysctl-cluster.conf` / `cluster-arm64.cfg`, mock rootfs stripping, and live vs `SIGSTOP` vs hung-socket regression tests for `starship-watchdog`.
