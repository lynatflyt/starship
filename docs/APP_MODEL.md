# Starship App Containerization & Capability Broker Model

Reference architecture for running third-party and first-party infotainment apps inside isolated Linux containers with **system-approved capability brokering**, **shared read-only runtime layers**, **revoking audio/resource leases**, and future **Widevine CDM** support.

---

## 1. Goals & Why Containers (Beyond UNIX UIDs)

Current static applets isolate sockets via dedicated UIDs/GIDs (`crates/starshipd/src/identity.rs`), while cluster widgets operate under a **zero-untrusted-code** boundary (`crates/starshipd/src/widget.rs`) where the Cluster board never receives or executes foreign ELF binaries from Infotainment. Moving general infotainment apps (navigation, music, podcasts, video, third-party apps) into containers solves five gaps that bare UIDs cannot:

1. **Filesystem & ABI decoupling:** Apps cannot read host `/proc`, `/sys`, `/tmp`, or host rootfs files, and run against a versioned runtime ABI independent of the host OS.
2. **Network isolation:** Apps default to `CLONE_NEWNET` (`none`); network-enabled apps are prevented from probing internal board links (`10.42.0.0/24` cluster Ethernet).
3. **Resource containment:** `cgroups v2` enforces hard `memory.max`, `pids.max`, and foreground/background `cpu.weight` on Infotainment app containers.
4. **Reduced kernel/device surface:** Strict `seccomp-bpf`, `PR_SET_NO_NEW_PRIVS`, empty Linux capability sets, and minimal `/dev` (no raw `/dev/dri/card*`, `/dev/snd/*`, or `/dev/ttyUSB*`).
5. **Dynamic multi-app identity:** Scales cleanly beyond static hardcoded UIDs to arbitrary installed apps (`app_id`), each with private persistent `/data` storage and revocable runtime leases.

---

## 2. Container Runtime: `libcontainer` + `starship-spawner`

Starship uses [`libcontainer`](https://crates.io/crates/libcontainer) (`>= 0.8.0`, from CNCF `youki-dev/youki`) and `libcgroups` inside `starshipd` rather than running a heavy daemon (`dockerd`/`containerd`/`podman`) on the vehicle. This keeps cold boot within the 3–5 s target (`docs/STARTUP_ARCHITECTURE.md`) and preserves direct `SCM_RIGHTS` FD passing.

### Mandatory Integration Guardrails

From our safety, API, and musl build review of `libcontainer` v0.8.0:

1. **Dedicated single-threaded spawner (`starship-spawner`):**
   - `libcontainer`'s `ContainerBuilder::build()` mutates process-wide state (`prctl::set_dumpable(false)`, `/proc/self/oom_score_adj`, temporary `chdir` for 108-byte Unix socket paths, `LISTEN_FDS` inspection), blocks synchronously, and calls `SYS_clone3` which is unsafe to invoke from a multi-threaded Tokio process.
   - `starshipd` must fork (or re-exec `starshipd --spawner`) a tiny **single-threaded** `starship-spawner` helper **before** starting its Tokio reactor.
   - `starshipd` passes pre-created `[wayland_fd, broker_fd]` to `starship-spawner` over `SCM_RIGHTS`.
2. **FD preservation (`dup2` + clear `FD_CLOEXEC`):**
   - `libcontainer`'s `with_preserved_fds(n)` only preserves positional FDs `[3 .. 3 + n)` and **does not clear `FD_CLOEXEC`** on `socketpair` descriptors.
   - `starship-spawner` clears `FD_CLOEXEC` and `dup2`s the inherited Wayland and Broker FDs onto **FD `3`** (`WAYLAND_SOCKET=3`) and **FD `4`** (`STARSHIP_BROKER_FD=4`) before calling `with_preserved_fds(2)`.
3. **Exit tracking & `cgroups v2` dynamic updates:**
   - `libcontainer::Container` exposes no `wait()` or `update()` API.
   - `starship-spawner` monitors `container.pid()` via `pidfd_open` + `waitpid` and reports exit status back to `starshipd`.
   - Foreground/background `cpu.weight` throttling uses `libcgroups::v2` directly (`LinuxResources::unified` with `"cpu.weight"`, avoiding `LinuxCpu::shares` v1-to-v2 quadratic conversion).
4. **Fail-closed OCI `Spec` validation & build flags:**
   - `libcontainer` trusts the caller's OCI `Spec` and silently skips seccomp if the `libseccomp` feature is disabled.
   - Build `starshipd` with `default-features = false, features = ["v2", "libseccomp"]`, raise workspace `rust-version` in `Cargo.toml` to `1.85` (for `libcontainer` `edition = "2024"`), add `libseccomp` / `libseccomp-dev` to `scripts/build-alpine-musl.sh`, and assert `#[cfg(not(feature = "libseccomp"))] compile_error!(...)`.
   - `starshipd`'s OCI `Spec` builder must unconditionally enforce `Mount + Pid + Ipc + Uts + Cgroup + Net` namespaces, `noNewPrivileges: true`, empty `LinuxCapabilities`, `seccomp`, `maskedPaths`, and `readonlyPaths`.
5. **Target vs. Compose execution:**
   - `compose.yaml` runs `starshipd` with `cap_drop: [ALL]` and `no-new-privileges:true`, which blocks kernel container creation (`CAP_SYS_ADMIN`, `mount`, `pivot_root`).
   - Abstract container launch behind a `RuntimeBackend` trait: QEMU/bare-metal targets use `LibcontainerBackend`; Compose CI can either run a non-namespaced fallback or a dedicated privileged test profile.

---

## 3. Filesystem & Shared Read-Only Runtime Layer (`runtime.erofs`)

To keep cold boot fast on the host while supporting Qt 6, Mesa, and Chrome-derived Widevine binaries inside apps:

- **Host OS:** Remains ultra-lean Alpine/musl (`docs/STARTUP_ARCHITECTURE.md`).
- **Shared App Runtime (`runtime.erofs`):** Built as a **glibc** read-only image mounted at `/usr` (with `/lib` and `/lib64` symlinks) inside every app container.
  - Contains `glibc`, `libstdc++`, `Qt 6`, `Mesa` (Panthor/Turnip Vulkan/EGL), media codecs, and Chromium CDM host libraries—letting Chrome's `libwidevinecdm.so` run natively inside containers without musl shims while sharing page cache across all running apps.
- **Per-App Layout on Target:**
  - `/var/lib/starship/apps/<app_id>/app.erofs` -> mounted read-only at `/app` (binaries, QML, assets).
  - `/var/lib/starship/apps/<app_id>/manifest.json` -> verified at install time; never writable by the app.
  - `/var/lib/starship/data/<app_id>/` -> bind-mounted read-write (`nosuid,nodev`) at `/data` with per-app quota.
- **Container Mounts & Devices:**
  - `/tmp`: private `tmpfs` (`nosuid,nodev,noexec,size=64m`).
  - `/dev`: `null`, `zero`, `urandom`, `full`, `tty`, plus `/dev/dri/renderD*` **only** if `gpu.render` is granted (never `/dev/dri/card*`, `/dev/snd/*`, or `/dev/ttyUSB*`).
  - `/run`: empty except for optional non-privileged internal app scratch; **host `/run/starship` is never mounted**.
  - **Network:** `CLONE_NEWNET` (`none`) by default. Apps granted `network.internet` receive a filtered netns/proxy that drops traffic to `10.42.0.0/24`.

---

## 4. App Manifest & Mandatory Capability Reasons

Every app declares its entrypoint, resource limits, and requested capabilities in `manifest.json`. **Every capability entry must include a non-empty `reason` string** explaining why the service/app needs that specific resource.

```json
{
  "manifest_version": 1,
  "app_id": "org.starship.music",
  "name": "Music",
  "version": "0.1.0",
  "entrypoint": ["/app/bin/starship-music"],
  "ui": {
    "surface": "main_content"
  },
  "capabilities": [
    {
      "capability": "ui.main",
      "reason": "Renders the primary infotainment media browser and playback controls."
    },
    {
      "capability": "gpu.render",
      "reason": "Hardware-accelerated Qt 6 Quick UI rendering and album-art transitions."
    },
    {
      "capability": "audio.playback:media",
      "reason": "Plays streaming and cached music tracks through the vehicle audio mixer."
    },
    {
      "capability": "drm.widevine",
      "reason": "Decrypts licensed streaming audio catalogs requiring Widevine protection."
    },
    {
      "capability": "cluster.widget",
      "reason": "Displays now-playing track metadata and progress in the cluster widget slot."
    },
    {
      "capability": "vehicle.read:vehicle.speed",
      "reason": "Adjusts browse/search interaction locks while the vehicle is in motion."
    },
    {
      "capability": "network.internet",
      "reason": "Fetches catalog metadata, artwork, and encrypted audio streams."
    }
  ],
  "resources": {
    "memory_max_mb": 512,
    "memory_high_mb": 384,
    "pids_max": 64,
    "cpu_weight_fg": 100,
    "cpu_weight_bg": 20,
    "gpu_resident_max_mb": 128
  }
}
```

### Capability `reason` Rules

1. **Install/launch validation:** `starshipd` rejects any manifest capability whose `reason` is missing, whitespace-only, or exceeds 240 characters.
2. **Audit & user transparency:** `reason` strings are surfaced in system permission review, developer packaging checks, and future user consent/settings UI so every granted FD/socket has a documented purpose.
3. **Least privilege:** Only capabilities present in the approved manifest can ever be requested from the broker at runtime.

---

## 5. Hybrid Transport & Multi-App Compositor

Apps receive **zero ambient filesystem paths** to system daemons. Every container starts with exactly two pre-connected descriptors:

- **`WAYLAND_SOCKET=3`**: Direct `socketpair` to `starship-compositor`.
  - Extend `CompositorCtlCmd` (`crates/starship-common/src/widget_ctl.rs`) with `AttachApp`, `SetActiveApp`, and `DetachApp`.
  - `starship-compositor` associates `ClientState { app_id, role }` (`crates/starship-compositor/src/state.rs`). Multiple apps can stay alive in the background while only the active foreground app is mapped and receives pointer/touch/keyboard input in `MainContent`.
- **`STARSHIP_BROKER_FD=4`**: Direct `SOCK_SEQPACKET` channel to `starshipd`'s App Broker.
  - All system APIs—vehicle telemetry, cluster widget sessions, audio playback, Widevine CDM, and lifecycle events—are negotiated over this single control pipe and vended via `SCM_RIGHTS` FDs.

---

## 6. Broker Protocol, Leases & Graceful Audio Focus Handoff

Granting a capability happens in **two gates**:
1. **Static gate:** Is the capability declared (with a valid `reason`) and approved in the app's manifest?
2. **Dynamic gate:** Does runtime state permit it right now (foreground policy, driving lockouts, cluster slot availability, or audio focus arbitration)?

### Audio Switching Flow (`Podcasts` -> `Music`)

Apps can remain running in a background cgroup (`cpu_weight_bg`) when another app takes the foreground screen. Audio focus is arbitrated as a **revoking lease**:

```text
  Music (FG)                    starshipd (Broker)                   Podcasts (BG)
      │                                 │                                  │
      │─── RequestCapability(           │                                  │
      │      audio.playback:media) ────►│                                  │
      │                                 │── Temporarily boost Podcasts     │
      │                                 │   cpu.weight for clean flush     │
      │                                 │── FocusRevoking(                 │
      │                                 │     lease=1,                     │
      │                                 │     reason=AudioFocusLost,       │
      │                                 │     deadline_ms=500) ───────────►│
      │                                 │                                  │ Persist position to /data,
      │                                 │                                  │ close decoder/handles
      │                                 │◄── AckRevoke(lease=1) ───────────│
      │                                 │                                  │
      │                                 │── Close Podcasts audio pipe      │
      │                                 │   server-side (hard enforcement) │
      │◄── CapabilityGranted(           │                                  │
      │      lease=2, +SCM_RIGHTS fd) ──│                                  │
```

- **Coordinated grace window:** `Podcasts` gets a bounded window (e.g., 500 ms) to save playback state to `/data` and release decoders cleanly.
- **Hard kernel revocation:** After `AckRevoke` or deadline expiry, the broker closes the server side of `Podcasts`'s audio stream FD so a hung or non-compliant app cannot continue playing audio before `Music`'s stream FD is issued.

### Core Broker Messages (`starship-protocol`)

- **App -> Broker (`BrokerRequest`)**:
  - `OpenVehicle` -> Broker verifies `vehicle.read:*` / `vehicle.command:*` manifest grants, opens a scoped `socketpair` to `starship-vehicled` bound to `app_id`, and returns the FD via `SCM_RIGHTS` (reusing `vehicle_ipc` wire framing).
  - `OpenClusterWidget` (broker grants `BrokerCapability::ClusterWidget` FD) -> Reuses `widget_ipc` session negotiation (`widget-host` -> `board0` -> Cluster `widget-board` receiver) with zero ELF upload; apps negotiate `WidgetPayloadMode::StructuredCard` or `WidgetPayloadMode::FrameStream` and push validated cards/frames directly from their Infotainment sandbox.
  - `RequestAudioFocus { role: Media | Navigation | Alert }` -> Arbitrates active audio lease and returns a scoped audio stream FD on grant.
  - `OpenMediaCdm { system: Widevine }` *(future)* -> Connects/launches an isolated CDM sub-sandbox and returns the scoped CDM IPC FD.
  - `AckRevoke { lease_id }` -> Acknowledges focus/lease teardown after state flush.
- **Broker -> App (`BrokerEvent`)**:
  - `CapabilityGranted { request_id, lease_id }` (+ `SCM_RIGHTS` FD)
  - `CapabilityDenied { request_id, reason }`
  - `FocusRevoking { lease_id, reason, deadline_ms }`
  - `CapabilityRevoked { lease_id, reason }`
  - `LifecycleChanged { state: Foreground | Background | Suspending }`

---

## 7. Zero-Untrusted-Code Cluster Widgets (`widget_ipc` v2)

The Cluster board is safety-adjacent and **never receives, caches, or executes untrusted ELF binaries** from Infotainment (`memfd_create` / `fexecve` / foreign child spawning are completely absent from Cluster `starshipd`). Instead, Infotainment apps execute all widget logic inside their own sandboxed container and push **validated, bounded data payloads** over `board0` (`WIDGET_BOARD_SOCKET`) in one of two negotiated modes:

1. **Mode A — Structured Native Cards (`WidgetPayloadMode::StructuredCard`)**:
   - Infotainment sends typed `CardPayload` updates (`NowPlaying`, `TurnByTurn`, `StatusCard`) with strict character length, item count, and control-character validation.
   - Cluster `starshipd` independently re-validates every payload, enforces token-bucket rate limits and a liveness lease timeout, and forwards trusted `ClusterPresentation::Card` updates over `STARSHIP_CLUSTER_WIDGET_STATE_SOCKET` to `starship-shell`, which renders them using built-in trusted QML templates with `textFormat: Text.PlainText` in the Right-50% slot.
2. **Mode B — Bounded Frame Stream (`WidgetPayloadMode::FrameStream`)**:
   - For rich custom visuals (such as Maps radar/navigation views), Infotainment renders frames on its own GPU and streams bounded `FramePayload` pixels capped by format:
     - **Compressed (`Jpeg`, `Png`)**: up to `2048×1536` and `1 MiB` (`MAX_FRAME_ENCODED_BYTES`).
     - **Raw uncompressed (`Rgba8888`, `Rgb888`)**: up to `1024×1024` and `4 MiB` (`MAX_FRAME_RAW_BYTES`).
   - Both Rust (`widget_ipc.rs`: `parse_png_dimensions` / `parse_jpeg_dimensions`) and C++ (`cluster_model.cpp`: `parsePngDimensions` / `parseJpegDimensions` / `validateEncodedHeaderMatches`) perform pre-decode PNG `IHDR` and JPEG `SOF` exact-dimension match checks before invoking `QImage::fromData`, preventing decompression bombs and bound bypasses.
   - Cluster `starshipd` validates every frame against the negotiated bounds and rate limiter before publishing `ClusterPresentation::Frame` (latest-wins) to `starship-shell`, which displays it via a trusted `QQuickImageProvider` (`image://clusterwidget/...`) without executing a single byte of foreign code.
3. **Cluster-Authoritative `SlotGeometry`, Dynamic `Reconfigure` & End-to-End Pacing**:
   - `STARSHIP_CLUSTER_WIDGET_STATE_SOCKET` is bidirectional: `starship-shell` reports `ShellReport::SlotGeometry` (physical/logical resolution, fixed-point `scale_x100` DPR, `safe_insets`, preferred `supported_formats`, `max_fps`, and `max_frame_bytes`) and `ShellReport::FramePresented { seq }` back to Cluster `starshipd`.
   - When `SlotGeometry` changes during an active `FrameStream` session, Cluster re-negotiates the mode, resets the token-bucket `PayloadRateLimiter`, emits `Reconfigure` to Infotainment, and keeps a **500 ms** resize grace window (`RESIZE_GRACE_WINDOW`) so in-flight frames from the previous geometry are not dropped.
   - Flow control uses credit-based pacing (`DEFAULT_CREDIT_WINDOW = 3`, `MAX_CREDIT_WINDOW = 4`), releasing one credit per `FrameAck` driven end-to-end by `ShellReport::FramePresented` (with a **200 ms** `FRAME_ACK_FALLBACK_TIMEOUT` safety net if no presentation report arrives in time).
4. **Fail-Safe Fade-to-Idle & Reconnects**:
   - If an Infotainment app closes its session, stalls past the lease timeout, violates payload/rate limits, or Infotainment reboots/disconnects, Cluster `starshipd` immediately publishes `ClusterPresentation::Idle`, fading the Right-50% slot cleanly back to opaque white without disrupting the Left-50% speedometer or requiring a Cluster restart.

---

## 8. Widevine CDM Integration Preview

Because `runtime.erofs` provides a glibc runtime layer, Chrome-extracted `libwidevinecdm.so` (using Chromium's `content_decryption_module.h` host ABI) can run without musl compatibility hacks. When we implement Widevine:

- **Process isolation:** `libwidevinecdm.so` should not run inside an internet-connected app's main process. Instead, `OpenMediaCdm` spawns a tightly locked-down CDM helper sub-container (`net=none`, minimal `seccomp`, read-only `libwidevinecdm.so`) bridged via `SOCK_SEQPACKET` + shared memory (`memfd`/`dmabuf`) between the app (encrypted samples + license challenges) and the audio/compositor sinks (decoded PCM / frames).

---

## 9. Implementation Roadmap & Showcase Milestone

1. **Toolchain & build prep:** Raise workspace `rust-version` to `1.85` in `Cargo.toml` and add `libseccomp` / `libseccomp-dev` to `scripts/build-alpine-musl.sh`.
2. **Protocol & manifest crate types:** Define `AppManifest` (with mandatory capability `reason` validation) and `BrokerRequest`/`BrokerEvent` in `starship-protocol`.
3. **Spawner & `libcontainer` backend:** Implement `starship-spawner` (`libcontainer` `v2` + `libseccomp` + `libcgroups` v2 throttling) and the `RuntimeBackend` trait in `starshipd`.
4. **Multi-app compositor & broker:** Extend `starship-compositor` (`AttachApp`/`SetActiveApp`/`DetachApp`) and wire `starshipd`'s App Broker (`WAYLAND_SOCKET=3`, `STARSHIP_BROKER_FD=4`, `vehicle`/`widget` FD handoff).
5. **Developer showcase update (`starship-api-examples`) — REQUIRED once containerization & broker APIs land:**
   - Convert [`crates/starship-api-examples`](../crates/starship-api-examples/README.md) from a host-run applet into the canonical containerized reference app (`manifest.json` with documented `reason` strings on every capability, running inside `runtime.erofs` + `app.erofs`, consuming `WAYLAND_SOCKET=3` and `STARSHIP_BROKER_FD=4` for `vehicle_ipc` and `widget_ipc`).
   - This serves as the official developer showcase demonstrating how apps request and use only the tools their approved manifest permits.
6. **Next API layers:** Build `starship-audiod` (revoking audio leases + mixer/ducking) and the isolated Widevine CDM helper on top of the broker model.
