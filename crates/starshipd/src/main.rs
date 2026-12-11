mod broker;
#[cfg(feature = "dev-reload")]
mod dev_reload;
mod identity;
mod oci;
mod runtime;
mod spawner;
mod widget;

use anyhow::{anyhow, bail, ensure, Context, Result};
use starship_common::{
    launch::{AppletRole, READY_FILE, WIDGET_CTL_SOCKET},
    widget_ctl::{
        encode_app_ctl_cmd, encode_app_pid_cmd, send_with_fds, socketpair_seqpacket,
        socketpair_stream, CompositorCtlCmd,
    },
};
use starship_protocol::{
    app_broker::LifecycleState,
    app_manifest::AppManifest,
    widget_ipc::{WIDGET_BOARD_SOCKET, WIDGET_HOST_SOCKET},
};
use std::{
    env, fs,
    io::{self, Read},
    os::fd::AsRawFd,
    os::unix::{
        fs::{chown, DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::signal::unix::{signal, SignalKind};
#[cfg(feature = "dev-reload")]
use tokio::sync::broadcast;

const START_TIMEOUT: Duration = Duration::from_secs(15);
const STABLE_TIME: Duration = Duration::from_secs(30);
const MAX_ATTEMPTS: u32 = 3;
const DEFAULT_ISOLATED_VEHICLE_SOCKET: &str = "/run/starship-vehicle/vehicle.sock";
const DEFAULT_ISOLATED_PHONE_SOCKET: &str = "/run/starship-phone/phone.sock";
const DEFAULT_ISOLATED_LOCATION_SOCKET: &str = "/run/starship-phone/location.sock";
const CLUSTER_WIDGET_STATE_SOCKET: &str = "cluster-widget-state.sock";
const SYSTEMD_POLL_INTERVAL: Duration = Duration::from_secs(5);
const USAGE: &str = "usage: starshipd cluster|infotainment|both [--headless|--drm]
       starshipd --headless (render both profiles offscreen)";

#[derive(Clone, Copy, PartialEq, Eq)]
enum DisplayMode {
    Host,
    Headless,
    Drm,
}

#[derive(Clone, Copy)]
struct LaunchOptions<'a> {
    bin_dir: &'a Path,
    display_mode: DisplayMode,
    isolate: bool,
    both: bool,
}

struct ManagedChild {
    child: Child,
    graceful_shutdown: bool,
}

impl ManagedChild {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        Ok(Self {
            child: command.spawn()?,
            graceful_shutdown: false,
        })
    }

    fn verify_running(&mut self, name: &str) -> Result<()> {
        if let Some(status) = self.child.try_wait()? {
            bail!("{name} exited with {status}");
        }
        Ok(())
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        // Keep the child unreaped until after signaling so its PID stays valid.
        if self.graceful_shutdown
            && unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) } == 0
        {
            let deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < deadline {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum AppletProcess {
    Managed(ManagedChild),
    Containerized {
        handle: runtime::AppProcessHandle,
        app_id: String,
    },
}

impl AppletProcess {
    fn pid(&self) -> u32 {
        match self {
            Self::Managed(child) => child.child.id(),
            Self::Containerized { handle, .. } => handle.pid(),
        }
    }

    #[cfg_attr(not(feature = "dev-reload"), allow(dead_code))]
    fn set_graceful_shutdown(&mut self, graceful: bool) {
        match self {
            Self::Managed(child) => child.graceful_shutdown = graceful,
            Self::Containerized { handle, .. } => handle.set_graceful_shutdown(graceful),
        }
    }

    fn poll_exit(&mut self) -> Result<Option<String>> {
        match self {
            Self::Managed(child) => Ok(child
                .child
                .try_wait()?
                .map(|status| format!("exited with {status}"))),
            Self::Containerized { handle, .. } => Ok(handle
                .try_wait()?
                .map(|status| format!("exited with {status}"))),
        }
    }
}

struct RunningApplet {
    process: AppletProcess,
    started: Instant,
    presented: Option<Instant>,
}

struct InfotainmentSandbox<'a> {
    app_runtime_root: &'a Path,
    backend: &'a Arc<dyn runtime::RuntimeBackend>,
    broker: &'a broker::AppBroker,
    spawner: &'a spawner::SpawnerClient,
    compositor_ctl: &'a mut Option<UnixStream>,
}

struct Applet {
    role: AppletRole,
    binary: &'static str,
    label: Option<&'static str>,
    uid: Option<u32>,
    running: Option<RunningApplet>,
    attempts: u32,
    retry_at: Instant,
    failed: bool,
}

impl Applet {
    fn new(role: AppletRole, binary: &'static str, label: Option<&'static str>) -> Self {
        Self {
            role,
            binary,
            label,
            uid: None,
            running: None,
            attempts: 0,
            retry_at: Instant::now(),
            failed: false,
        }
    }

    fn ready(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|app| app.presented.is_some())
    }

    #[cfg(feature = "dev-reload")]
    fn matches_target(&self, target: &str) -> bool {
        target == "all" || target == self.binary || target == self.role.name()
    }

    #[cfg(feature = "dev-reload")]
    fn reload(
        &mut self,
        display_runtime: &Path,
        mut sandbox: Option<&mut InfotainmentSandbox<'_>>,
    ) -> Result<()> {
        if let Some(mut app) = self.running.take() {
            if let AppletProcess::Containerized { ref app_id, .. } = app.process {
                if let Some(sb) = sandbox {
                    sb.broker.detach_app(app_id);
                    send_compositor_app_cmd(sb.compositor_ctl, CompositorCtlCmd::DetachApp, app_id);
                }
            }
            app.process.set_graceful_shutdown(true);
        }
        remove_if_present(&self.role.presented(display_runtime))?;
        remove_if_present(&self.role.failure(display_runtime))?;
        self.attempts = 0;
        self.failed = false;
        self.retry_at = Instant::now();
        eprintln!("Reloading {} ({})", self.binary, self.role.name());
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn poll(
        &mut self,
        display_runtime: &Path,
        bin_dir: &Path,
        vehicle_socket: &Path,
        widget_host_socket: Option<&Path>,
        widget_state_socket: Option<&Path>,
        display_mode: DisplayMode,
        isolate: bool,
        sandbox: Option<&mut InfotainmentSandbox<'_>>,
    ) -> Result<()> {
        let now = Instant::now();
        if let Some(app) = self.running.as_mut() {
            let pid = app.process.pid();
            if app.presented.is_none()
                && fs::read_to_string(self.role.presented(display_runtime))
                    .is_ok_and(|value| value.trim().parse::<u32>() == Ok(pid))
            {
                app.presented = Some(now);
                eprintln!(
                    "{} ({}) presented by compositor, pid {pid}",
                    self.binary,
                    self.role.name()
                );
            }
            if app
                .presented
                .is_some_and(|since| now.duration_since(since) >= STABLE_TIME)
            {
                self.attempts = 1;
            }
            let failure = match app.process.poll_exit()? {
                Some(reason) => Some(reason),
                None if app.presented.is_none()
                    && now.duration_since(app.started) >= START_TIMEOUT =>
                {
                    Some("timed out waiting for its first Wayland frame".to_owned())
                }
                None => None,
            };
            if let Some(reason) = failure {
                self.record_failure(display_runtime, reason, sandbox)?;
            }
        } else if !self.failed && now >= self.retry_at {
            remove_if_present(&self.role.presented(display_runtime))?;
            self.attempts += 1;

            if self.role == AppletRole::MainContent {
                if let Some(sb) = sandbox {
                    return self.launch_infotainment_sandboxed(
                        display_runtime,
                        bin_dir,
                        display_mode,
                        isolate,
                        sb,
                        now,
                    );
                }
            }

            let mut command = Command::new(bin_dir.join(self.binary));
            command
                .args(self.label)
                .env("XDG_RUNTIME_DIR", display_runtime)
                .env("WAYLAND_DISPLAY", self.role.name())
                .env("QT_QPA_PLATFORM", "wayland")
                .env("QT_WAYLAND_DISABLE_WINDOWDECORATION", "1")
                .env_remove("WAYLAND_SOCKET")
                .env_remove("DISPLAY")
                .env_remove("STARSHIP_PROTOSTAR_DEVICE")
                .env_remove("STARSHIP_VEHICLE_BOARD_SOCKET")
                .env_remove("STARSHIP_WIDGET_BOARD_SOCKET")
                .env_remove("STARSHIP_VEHICLE_POLICY")
                .env_remove("STARSHIP_VEHICLE_BENCH")
                .env_remove("STARSHIP_PHONE_LOCAL_SOCKET")
                .env_remove("STARSHIP_LOCATION_LOCAL_SOCKET")
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .env_remove("DBUS_SYSTEM_BUS_ADDRESS");
            if let Some(host_sock) =
                widget_host_socket.filter(|_| self.role == AppletRole::MainContent)
            {
                command.env("STARSHIP_WIDGET_HOST_SOCKET", host_sock);
            } else {
                command.env_remove("STARSHIP_WIDGET_HOST_SOCKET");
            }
            if let Some(state_sock) =
                widget_state_socket.filter(|_| self.binary == "starship-shell")
            {
                command.env("STARSHIP_CLUSTER_WIDGET_STATE_SOCKET", state_sock);
            } else {
                command.env_remove("STARSHIP_CLUSTER_WIDGET_STATE_SOCKET");
            }
            if display_mode == DisplayMode::Headless {
                command
                    .env("LIBGL_ALWAYS_SOFTWARE", "1")
                    .env("QSG_RHI_BACKEND", "software");
            }
            if let Some(uid) = self.uid {
                let display = display_runtime.join(self.role.name());
                let app_runtime = display_runtime.with_file_name(self.role.name());
                identity::launch(&mut command, uid, identity::applet_gid(uid));
                command
                    .env("XDG_RUNTIME_DIR", app_runtime)
                    .env("WAYLAND_DISPLAY", display)
                    .env_remove("STARSHIP_VEHICLE_LOCAL_SOCKET")
                    .env_remove("STARSHIP_API_EXAMPLES_QML");
                if matches!(uid, identity::CLUSTER_UI | identity::INFOTAINMENT_UI) {
                    command.env("STARSHIP_VEHICLE_LOCAL_SOCKET", vehicle_socket);
                }
            }
            let result = ManagedChild::spawn(&mut command);
            match result {
                Ok(child) => {
                    eprintln!(
                        "Started {} in {} zone, pid {} (attempt {})",
                        self.binary,
                        self.role.name(),
                        child.child.id(),
                        self.attempts
                    );
                    self.running = Some(RunningApplet {
                        process: AppletProcess::Managed(child),
                        started: now,
                        presented: None,
                    });
                }
                Err(error) => {
                    self.record_failure(display_runtime, format!("could not start: {error}"), None)?
                }
            }
        }
        Ok(())
    }

    fn launch_infotainment_sandboxed(
        &mut self,
        display_runtime: &Path,
        bin_dir: &Path,
        display_mode: DisplayMode,
        isolate: bool,
        sb: &mut InfotainmentSandbox<'_>,
        now: Instant,
    ) -> Result<()> {
        let launch_res: Result<(String, runtime::AppProcessHandle)> = (|| {
            let source_manifest_path = resolve_infotainment_manifest_path(bin_dir)?;
            let manifest_bytes = fs::read(&source_manifest_path)
                .with_context(|| format!("read app manifest {}", source_manifest_path.display()))?;
            let manifest = AppManifest::parse_json(&manifest_bytes).with_context(|| {
                format!("validate app manifest {}", source_manifest_path.display())
            })?;
            let app_id = manifest.app_id.clone();

            let data_dir = sb.app_runtime_root.join("app-data").join(&app_id);
            fs::create_dir_all(&data_dir).context("create app data dir")?;
            let uid = self.uid;
            let gid = uid.map(identity::applet_gid);
            if isolate {
                if let (Some(u), Some(g)) = (uid, gid) {
                    chown(&data_dir, Some(u), Some(g))?;
                    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700))?;
                }
            }

            // Copy validated manifest into data_dir so UID 10007 can always read it under isolation.
            let runtime_manifest_path = data_dir.join("manifest.json");
            fs::write(&runtime_manifest_path, &manifest_bytes)
                .context("write runtime manifest copy")?;
            if isolate {
                if let (Some(u), Some(g)) = (uid, gid) {
                    chown(&runtime_manifest_path, Some(u), Some(g))?;
                    fs::set_permissions(&runtime_manifest_path, fs::Permissions::from_mode(0o644))?;
                }
            }

            let app_bundle_dir = if let Some(bundle_root) =
                find_prepackaged_bundle(&source_manifest_path, self.binary)
            {
                bundle_root
            } else {
                stage_bundle_dir(
                    sb.app_runtime_root,
                    &app_id,
                    &manifest_bytes,
                    bin_dir,
                    self.binary,
                )?
            };

            let (comp_wl_fd, app_wl_fd) =
                socketpair_stream().context("allocate compositor Wayland socketpair")?;
            let (broker_host_fd, app_broker_fd) =
                socketpair_seqpacket().context("allocate AppBroker SEQPACKET pair")?;

            if sb.compositor_ctl.is_none() {
                bail!("compositor widget-ctl socket not connected");
            }

            let instance_id = format!("{}-{}", app_id.replace('.', "-"), std::process::id());
            let spec = runtime::AppLaunchSpec {
                instance_id: instance_id.clone(),
                manifest: manifest.clone(),
                manifest_path: runtime_manifest_path,
                binary_override: Some(bin_dir.join(self.binary)),
                app_bundle_dir,
                data_dir,
                wayland_fd: app_wl_fd,
                broker_fd: app_broker_fd,
                headless: display_mode == DisplayMode::Headless,
                isolate,
                uid,
                gid,
            };

            let handle = sb.backend.launch(spec)?;
            let pid_wire = encode_app_pid_cmd(&app_id, handle.pid())?;
            let attach_wire = encode_app_ctl_cmd(CompositorCtlCmd::AttachApp, &app_id)?;
            let active_wire = encode_app_ctl_cmd(CompositorCtlCmd::SetActiveApp, &app_id)?;
            if let Some(ctl_stream) = sb.compositor_ctl.as_ref() {
                send_with_fds(
                    ctl_stream.as_raw_fd(),
                    &attach_wire,
                    &[comp_wl_fd.as_raw_fd()],
                )
                .context("send AttachApp to compositor")?;
                send_with_fds(ctl_stream.as_raw_fd(), &pid_wire, &[])
                    .context("send SetAppPid to compositor")?;
                send_with_fds(ctl_stream.as_raw_fd(), &active_wire, &[])
                    .context("send SetActiveApp to compositor")?;
            }
            drop(comp_wl_fd);
            let container_ref = if sb.backend.mode() == runtime::SandboxMode::Libcontainer {
                Some((instance_id, sb.spawner.clone()))
            } else {
                None
            };
            sb.broker.attach_app(
                manifest,
                LifecycleState::Foreground,
                broker_host_fd,
                container_ref,
            )?;
            Ok((app_id, handle))
        })();

        match launch_res {
            Ok((app_id, handle)) => {
                eprintln!(
                    "Started {} ({}) in {} [{}], pid {} (attempt {})",
                    self.binary,
                    app_id,
                    self.role.name(),
                    sb.backend.mode().as_str(),
                    handle.pid(),
                    self.attempts
                );
                self.running = Some(RunningApplet {
                    process: AppletProcess::Containerized { handle, app_id },
                    started: now,
                    presented: None,
                });
            }
            Err(error) => {
                self.record_failure(
                    display_runtime,
                    format!("could not start: {error:#}"),
                    Some(sb),
                )?;
            }
        }
        Ok(())
    }

    fn record_failure(
        &mut self,
        display_runtime: &Path,
        reason: String,
        mut sandbox: Option<&mut InfotainmentSandbox<'_>>,
    ) -> Result<()> {
        if let Some(app) = self.running.take() {
            if let AppletProcess::Containerized { ref app_id, .. } = app.process {
                if let Some(sb) = sandbox.as_deref_mut() {
                    sb.broker.detach_app(app_id);
                    send_compositor_app_cmd(sb.compositor_ctl, CompositorCtlCmd::DetachApp, app_id);
                }
            }
        }
        remove_if_present(&self.role.presented(display_runtime))?;
        eprintln!("{} ({}) {reason}", self.binary, self.role.name());
        if self.attempts >= MAX_ATTEMPTS {
            self.failed = true;
            let message = format!(
                "{} failed after {} attempts: {reason}",
                self.binary, self.attempts
            );
            fs::write(self.role.failure(display_runtime), &message)?;
            eprintln!("{message}");
        } else {
            self.retry_at = Instant::now() + Duration::from_secs(u64::from(self.attempts));
        }
        Ok(())
    }
}

fn send_compositor_app_cmd(
    ctl_stream: &mut Option<UnixStream>,
    cmd: CompositorCtlCmd,
    app_id: &str,
) {
    let Some(stream) = ctl_stream.as_ref() else {
        return;
    };
    if let Ok(wire) = encode_app_ctl_cmd(cmd, app_id) {
        let _ = send_with_fds(stream.as_raw_fd(), &wire, &[]);
    }
}

fn drain_compositor_ctl_events(ctl_stream: &mut Option<UnixStream>) {
    let Some(stream) = ctl_stream.as_mut() else {
        return;
    };
    let mut buf = [0u8; 256];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => {
                *ctl_stream = None;
                break;
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => {
                *ctl_stream = None;
                break;
            }
        }
    }
}

fn resolve_infotainment_manifest_path(bin_dir: &Path) -> Result<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = env::var_os("STARSHIP_INFOTAINMENT_APP_MANIFEST") {
        candidates.push(PathBuf::from(explicit));
    }
    candidates.push(bin_dir.join("starship-api-examples.manifest.json"));
    candidates.push(PathBuf::from(
        "/etc/starship/apps/org.starship.examples/manifest.json",
    ));
    candidates.push(PathBuf::from(
        "/var/lib/starship/apps/org.starship.examples/manifest.json",
    ));
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../starship-api-examples/manifest.json"),
    );

    for path in &candidates {
        if path.is_file() {
            return Ok(path.clone());
        }
    }
    bail!(
        "could not locate infotainment app manifest.json (checked {})",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
}

fn find_prepackaged_bundle(manifest_path: &Path, binary: &str) -> Option<PathBuf> {
    let parent = manifest_path.parent()?;
    if parent.join("bin").join(binary).is_file() {
        Some(parent.to_path_buf())
    } else {
        None
    }
}

fn stage_bundle_dir(
    app_runtime_root: &Path,
    app_id: &str,
    manifest_bytes: &[u8],
    bin_dir: &Path,
    main_binary: &str,
) -> Result<PathBuf> {
    let bundle_dir = app_runtime_root.join("bundles").join(app_id);
    let bin_out = bundle_dir.join("bin");
    fs::create_dir_all(&bin_out).context("create staged bundle bin dir")?;
    fs::write(bundle_dir.join("manifest.json"), manifest_bytes)
        .context("write staged bundle manifest.json")?;
    for name in [main_binary, "starship-example-widget"] {
        let src = bin_dir.join(name);
        let dst = bin_out.join(name);
        if src.is_file() && !dst.exists() {
            let _ = fs::copy(&src, &dst);
        }
    }
    Ok(bundle_dir)
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn socket_exists(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
}

fn host_wayland_socket() -> Option<PathBuf> {
    let display = PathBuf::from(env::var_os("WAYLAND_DISPLAY")?);
    if display.is_absolute() {
        Some(display)
    } else {
        Some(PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?).join(display))
    }
}

async fn wait_for_sockets(child: &mut ManagedChild, name: &str, sockets: &[PathBuf]) -> Result<()> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        child.verify_running(name)?;
        if sockets.iter().all(|path| socket_exists(path)) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("{name} timed out waiting for sockets {sockets:?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn poll_systemd_unit(unit: &str, last_state: &mut Option<String>) {
    let output = tokio::process::Command::new("systemctl")
        .args(["show", "-p", "ActiveState,SubState,Result", "--value", unit])
        .output()
        .await;
    let summary = match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            let mut lines = text.lines().map(str::trim);
            let active = lines.next().unwrap_or("unknown");
            let sub = lines.next().unwrap_or("unknown");
            let result = lines.next().unwrap_or("unknown");
            if active == "active" {
                None
            } else {
                Some(format!("{active}/{sub} ({result})"))
            }
        }
        Ok(output) => Some(format!("systemctl exited with {}", output.status)),
        Err(error) => Some(format!("systemctl unavailable: {error}")),
    };
    if summary != *last_state {
        if let Some(status) = &summary {
            eprintln!("Vehicle unit {unit} is not active: {status}");
        } else if last_state.is_some() {
            eprintln!("Vehicle unit {unit} recovered and is active");
        }
        *last_state = summary;
    }
}

async fn poll_openrc_service(service: &str, last_state: &mut Option<String>) {
    let output = tokio::process::Command::new("rc-service")
        .args([service, "status"])
        .output()
        .await;
    let summary = match output {
        Ok(output) if output.status.success() => None,
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stdout
                .lines()
                .chain(stderr.lines())
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("rc-service exited with {}", output.status));
            Some(detail)
        }
        Err(error) => Some(format!("rc-service unavailable: {error}")),
    };
    if summary != *last_state {
        if let Some(status) = &summary {
            eprintln!("Vehicle service {service} is not active: {status}");
        } else if last_state.is_some() {
            eprintln!("Vehicle service {service} recovered and is active");
        }
        *last_state = summary;
    }
}

async fn run(
    runtime: &Path,
    ready_file: &Path,
    profile: &str,
    options: LaunchOptions<'_>,
    spawner: &spawner::SpawnerClient,
    #[cfg(feature = "dev-reload")] mut reload_rx: Option<broadcast::Receiver<String>>,
) -> Result<()> {
    let mut applets = applets(profile)?;
    let display_runtime = if options.isolate {
        runtime.join("display")
    } else {
        runtime.to_owned()
    };
    let outer_runtime = if options.isolate {
        runtime.join("weston")
    } else {
        runtime.to_owned()
    };
    let vehicle_socket = if options.both && profile == "infotainment" {
        runtime.join("vehicle.sock")
    } else if let Some(path) = env::var_os("STARSHIP_VEHICLE_LOCAL_SOCKET") {
        PathBuf::from(path)
    } else if options.isolate {
        PathBuf::from(DEFAULT_ISOLATED_VEHICLE_SOCKET)
    } else {
        runtime.join("vehicle.sock")
    };
    let phone_socket = if let Some(path) = env::var_os("STARSHIP_PHONE_LOCAL_SOCKET") {
        PathBuf::from(path)
    } else if options.isolate {
        PathBuf::from(DEFAULT_ISOLATED_PHONE_SOCKET)
    } else {
        runtime.join("phone.sock")
    };
    let location_socket = if let Some(path) = env::var_os("STARSHIP_LOCATION_LOCAL_SOCKET") {
        PathBuf::from(path)
    } else if options.isolate {
        PathBuf::from(DEFAULT_ISOLATED_LOCATION_SOCKET)
    } else {
        runtime.join("location.sock")
    };
    if options.isolate {
        identity::directory(
            &display_runtime,
            identity::DISPLAY,
            identity::DISPLAY,
            0o700,
        )?;
        identity::directory(&outer_runtime, identity::DISPLAY, identity::DISPLAY, 0o700)?;
        for app in &mut applets {
            let uid = match (profile, app.role) {
                ("cluster", AppletRole::MainContent) => identity::CLUSTER_UI,
                ("infotainment", AppletRole::MainContent) => identity::INFOTAINMENT_UI,
                _ => identity::USERLAND,
            };
            app.uid = Some(uid);
            identity::directory(
                &runtime.join(app.role.name()),
                uid,
                identity::applet_gid(uid),
                0o700,
            )?;
        }
        fs::set_permissions(runtime, fs::Permissions::from_mode(0o711))?;
    }

    let mut weston = None;
    let outer_socket = match options.display_mode {
        DisplayMode::Host => host_wayland_socket(),
        DisplayMode::Headless | DisplayMode::Drm => {
            let socket = outer_runtime.join("outer");
            let mut command = Command::new("weston");
            let backend = if options.display_mode == DisplayMode::Headless {
                "--backend=headless"
            } else {
                "--backend=drm"
            };
            command
                .args([backend, "--renderer=gl", "--shell=kiosk"])
                .args(
                    (options.display_mode == DisplayMode::Headless)
                        .then_some(["--width=1280", "--height=800"])
                        .into_iter()
                        .flatten(),
                )
                .args(["--socket=outer", "--idle-time=0", "--no-config"])
                .env("XDG_RUNTIME_DIR", &outer_runtime)
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("WAYLAND_SOCKET")
                .env_remove("DISPLAY");
            if options.display_mode == DisplayMode::Headless {
                command.env("LIBGL_ALWAYS_SOFTWARE", "1");
            }
            if options.isolate {
                identity::launch(&mut command, identity::DISPLAY, identity::DISPLAY);
            }
            let context_label = if options.display_mode == DisplayMode::Headless {
                "start headless Weston"
            } else {
                "start DRM Weston"
            };
            let mut child = ManagedChild::spawn(&mut command).context(context_label)?;
            wait_for_sockets(&mut child, "Weston", std::slice::from_ref(&socket)).await?;
            weston = Some(child);
            Some(socket)
        }
    };

    let mut cmd = Command::new(options.bin_dir.join("starship-compositor"));
    cmd.env("XDG_RUNTIME_DIR", &display_runtime)
        .env("STARSHIP_PROFILE", profile)
        .env(
            "STARSHIP_WINDOWED",
            if options.both && options.display_mode == DisplayMode::Host {
                "1"
            } else {
                "0"
            },
        )
        .env_remove("WAYLAND_SOCKET");
    match outer_socket {
        Some(socket) => {
            cmd.env("WAYLAND_DISPLAY", socket).env_remove("DISPLAY");
        }
        None => {
            cmd.env_remove("WAYLAND_DISPLAY");
        }
    }
    if options.display_mode == DisplayMode::Headless {
        cmd.env("LIBGL_ALWAYS_SOFTWARE", "1");
    }
    if options.isolate {
        identity::launch(&mut cmd, identity::DISPLAY, identity::DISPLAY);
    }
    let mut compositor = ManagedChild::spawn(&mut cmd).context("start Starship compositor")?;
    let mut sockets: Vec<_> = AppletRole::ALL
        .iter()
        .map(|role| display_runtime.join(role.name()))
        .collect();
    let widget_ctl_socket = display_runtime.join(WIDGET_CTL_SOCKET);
    sockets.push(widget_ctl_socket.clone());
    wait_for_sockets(&mut compositor, "Starship compositor", &sockets).await?;

    if options.isolate {
        // Publish access only after the compositor's socket modes are set.
        for role in AppletRole::ALL {
            let uid = applets
                .iter()
                .find(|app| app.role == role)
                .and_then(|app| app.uid);
            identity::restrict_socket(&display_runtime.join(role.name()), uid)?;
        }
        fs::set_permissions(&display_runtime, fs::Permissions::from_mode(0o711))?;
    }

    let vehicle_unit = (profile == "cluster")
        .then(|| env::var("STARSHIP_VEHICLE_SYSTEMD_UNIT").ok())
        .flatten();
    let vehicle_openrc = (profile == "cluster")
        .then(|| env::var("STARSHIP_VEHICLE_OPENRC_SERVICE").ok())
        .flatten();
    let mut last_vehicle_unit_state = None;
    let mut last_vehicle_openrc_state = None;
    let mut last_systemd_poll = Instant::now() - SYSTEMD_POLL_INTERVAL;

    let widget_board_socket = env::var_os("STARSHIP_WIDGET_BOARD_SOCKET")
        .as_deref()
        .map(widget::BoardEndpoint::parse)
        .transpose()?
        .or_else(|| {
            if options.both {
                runtime
                    .parent()
                    .map(|parent| widget::BoardEndpoint::Unix(parent.join(WIDGET_BOARD_SOCKET)))
            } else if profile == "cluster" {
                Some(widget::BoardEndpoint::Unix(
                    runtime.join(WIDGET_BOARD_SOCKET),
                ))
            } else {
                None
            }
        });
    let widget_host_socket = env::var_os("STARSHIP_WIDGET_HOST_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime.join(WIDGET_HOST_SOCKET));
    let cluster_widget_state_socket =
        (profile == "cluster").then(|| runtime.join(CLUSTER_WIDGET_STATE_SOCKET));
    let cluster_widget_state_listener = cluster_widget_state_socket
        .as_deref()
        .map(|sock| widget::bind_cluster_widget_state_socket(sock, options.isolate))
        .transpose()?;

    let mut infotainment_ctl_stream = if profile == "infotainment" {
        let stream = UnixStream::connect(&widget_ctl_socket)
            .context("connect to infotainment compositor widget-ctl socket")?;
        stream
            .set_nonblocking(true)
            .context("configure infotainment widget-ctl nonblocking")?;
        Some(stream)
    } else {
        None
    };

    let infotainment_backend_and_broker = if profile == "infotainment" {
        let backend = runtime::select_backend(spawner.clone(), runtime)?;
        let broker = broker::AppBroker::new(broker::BrokerConfig {
            sandbox_mode: backend.mode().as_str().to_owned(),
            vehicle_socket: vehicle_socket.clone(),
            phone_socket: phone_socket.clone(),
            location_socket: location_socket.clone(),
            widget_board_endpoint: widget_board_socket.clone(),
        });
        Some((backend, broker))
    } else {
        None
    };

    let widget_task = match profile {
        "cluster" => {
            let dr = display_runtime.clone();
            let bs = widget_board_socket.expect("cluster widget board endpoint");
            let isolate = options.isolate;
            let headless = options.display_mode == DisplayMode::Headless;
            tokio::spawn(async move {
                if let Err(err) = widget::run_cluster_widget_supervisor(
                    dr,
                    bs,
                    cluster_widget_state_listener,
                    isolate,
                    headless,
                )
                .await
                {
                    eprintln!("Cluster widget supervisor failed: {err:#}");
                }
            })
        }
        "infotainment" => {
            let hs = widget_host_socket.clone();
            let bs = widget_board_socket;
            let isolate = options.isolate;
            tokio::spawn(async move {
                if let Err(err) = widget::run_infotainment_widget_host(hs, bs, isolate).await {
                    eprintln!("Infotainment widget host failed: {err:#}");
                }
            })
        }
        _ => unreachable!(),
    };
    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _widget_guard = AbortOnDrop(widget_task);

    let mut healthy = false;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        #[cfg(feature = "dev-reload")]
        tokio::select! {
            _ = tick.tick() => {}
            received = async {
                match reload_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match received {
                    Ok(target) => {
                        for app in &mut applets {
                            if app.matches_target(&target) {
                                let mut sb = infotainment_backend_and_broker.as_ref().map(|(backend, broker)| {
                                    InfotainmentSandbox {
                                        app_runtime_root: runtime,
                                        backend,
                                        broker,
                                        spawner,
                                        compositor_ctl: &mut infotainment_ctl_stream,
                                    }
                                });
                                app.reload(&display_runtime, sb.as_mut())?;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for app in &mut applets {
                            let mut sb = infotainment_backend_and_broker.as_ref().map(|(backend, broker)| {
                                InfotainmentSandbox {
                                    app_runtime_root: runtime,
                                    backend,
                                    broker,
                                    spawner,
                                    compositor_ctl: &mut infotainment_ctl_stream,
                                }
                            });
                            app.reload(&display_runtime, sb.as_mut())?;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        reload_rx = None;
                    }
                }
            }
        }
        #[cfg(not(feature = "dev-reload"))]
        tick.tick().await;

        drain_compositor_ctl_events(&mut infotainment_ctl_stream);

        if let Some(status) = compositor.child.try_wait()? {
            return compositor_exit(status, options.display_mode);
        }
        if let Some(child) = weston.as_mut() {
            child.verify_running("Weston")?;
        }
        if (vehicle_unit.is_some() || vehicle_openrc.is_some())
            && last_systemd_poll.elapsed() >= SYSTEMD_POLL_INTERVAL
        {
            last_systemd_poll = Instant::now();
            if let Some(unit) = &vehicle_unit {
                poll_systemd_unit(unit, &mut last_vehicle_unit_state).await;
            }
            if let Some(service) = &vehicle_openrc {
                poll_openrc_service(service, &mut last_vehicle_openrc_state).await;
            }
        }
        let host_sock_ref = (profile == "infotainment").then_some(widget_host_socket.as_path());
        let state_sock_ref = cluster_widget_state_socket.as_deref();
        for app in &mut applets {
            let mut sb = infotainment_backend_and_broker
                .as_ref()
                .filter(|_| app.role == AppletRole::MainContent)
                .map(|(backend, broker)| InfotainmentSandbox {
                    app_runtime_root: runtime,
                    backend,
                    broker,
                    spawner,
                    compositor_ctl: &mut infotainment_ctl_stream,
                });
            app.poll(
                &display_runtime,
                options.bin_dir,
                &vehicle_socket,
                host_sock_ref,
                state_sock_ref,
                options.display_mode,
                options.isolate,
                sb.as_mut(),
            )?;
        }
        let ready = applets.iter().all(Applet::ready);
        if ready != healthy {
            healthy = ready;
            if healthy {
                fs::write(ready_file, profile)?;
                eprintln!("{profile} ready");
            } else {
                remove_if_present(ready_file)?;
            }
        }
    }
}

fn compositor_exit(status: ExitStatus, display_mode: DisplayMode) -> Result<()> {
    if status.success() && display_mode == DisplayMode::Host {
        Ok(())
    } else {
        Err(anyhow!("Starship compositor stopped: {status}"))
    }
}

fn applets(profile: &str) -> Result<Vec<Applet>> {
    let placeholder = "starship-placeholder";
    let mut applets = vec![Applet::new(
        AppletRole::StatusBar,
        placeholder,
        Some("Status bar"),
    )];
    match profile {
        "cluster" => applets.push(Applet::new(AppletRole::MainContent, "starship-shell", None)),
        "infotainment" => applets.extend([
            Applet::new(
                AppletRole::QuickSettings,
                placeholder,
                Some("Quick settings"),
            ),
            Applet::new(AppletRole::MainContent, "starship-api-examples", None),
        ]),
        _ => bail!("unknown machine profile {profile}"),
    }
    Ok(applets)
}

async fn run_both(
    runtime: &Path,
    bin_dir: &Path,
    display_mode: DisplayMode,
    isolate: bool,
    spawner: &spawner::SpawnerClient,
    #[cfg(feature = "dev-reload")] cluster_reload: Option<broadcast::Receiver<String>>,
    #[cfg(feature = "dev-reload")] infotainment_reload: Option<broadcast::Receiver<String>>,
) -> Result<()> {
    let cluster = runtime.join("cluster");
    let infotainment = runtime.join("infotainment");
    for path in [&cluster, &infotainment] {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    if isolate {
        fs::set_permissions(runtime, fs::Permissions::from_mode(0o711))?;
    }

    let cluster_ready = cluster.join(READY_FILE);
    let infotainment_ready = infotainment.join(READY_FILE);
    let options = LaunchOptions {
        bin_dir,
        display_mode,
        isolate,
        both: true,
    };
    tokio::select! {
        result = run(
            &cluster,
            &cluster_ready,
            "cluster",
            options,
            spawner,
            #[cfg(feature = "dev-reload")]
            cluster_reload,
        ) => {
            result.context("cluster")
        }
        result = run(
            &infotainment,
            &infotainment_ready,
            "infotainment",
            options,
            spawner,
            #[cfg(feature = "dev-reload")]
            infotainment_reload,
        ) => {
            result.context("infotainment")
        }
    }
}

#[cfg(feature = "dev-reload")]
fn dev_reload_socket_path(runtime_root: Option<&Path>, runtime_path: &Path) -> PathBuf {
    env::var_os("STARSHIP_DEV_RELOAD_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            runtime_root
                .unwrap_or(runtime_path)
                .join(dev_reload::DEFAULT_SOCKET_NAME)
        })
}

fn main() -> Result<()> {
    // 1. Pre-Tokio single-threaded container spawner entrypoint (`starshipd --spawner <fd>`).
    if spawner::maybe_run_spawner()? {
        return Ok(());
    }

    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();

    #[cfg(feature = "dev-reload")]
    if let ["dev-reload", target] = args.as_slice() {
        let runtime_root = env::var_os("STARSHIP_RUNTIME_DIR").map(PathBuf::from);
        let socket = env::var_os("STARSHIP_DEV_RELOAD_SOCKET")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                runtime_root
                    .unwrap_or_else(|| PathBuf::from("/run/starship"))
                    .join(dev_reload::DEFAULT_SOCKET_NAME)
            });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        return rt.block_on(dev_reload::send_reload(&socket, target));
    }

    let (profile, display_mode) = match args.as_slice() {
        ["-h" | "--help"] => {
            println!("{USAGE}");
            return Ok(());
        }
        ["--headless"] => ("both", DisplayMode::Headless),
        [profile @ ("cluster" | "infotainment" | "both")] => (*profile, DisplayMode::Host),
        [profile @ ("cluster" | "infotainment" | "both"), "--headless"] => {
            (*profile, DisplayMode::Headless)
        }
        [profile @ ("cluster" | "infotainment" | "both"), "--drm"] => (*profile, DisplayMode::Drm),
        _ => bail!("{USAGE}"),
    };

    let isolate = env::var_os("STARSHIP_ISOLATE_USERS").as_deref() == Some("1".as_ref());
    if isolate {
        ensure!(
            display_mode != DisplayMode::Host && unsafe { libc::geteuid() } == 0,
            "isolated launch requires a root starshipd and --headless or --drm"
        );
    }
    let bin = env::current_exe()?;
    let bin_dir = bin.parent().context("find Starship binary directory")?;

    let runtime_root = env::var_os("STARSHIP_RUNTIME_DIR").map(PathBuf::from);
    let mut builder = tempfile::Builder::new();
    builder.prefix("starship-");
    let runtime = if let Some(root) = &runtime_root {
        let metadata = root.metadata().context("open Starship runtime directory")?;
        let mode = if isolate { 0o711 } else { 0o700 };
        if !metadata.is_dir() || metadata.permissions().mode() & 0o777 != mode {
            bail!(
                "Starship runtime directory must have mode {mode:04o}: {}",
                root.display()
            );
        }
        ensure!(
            !isolate || metadata.uid() == 0,
            "isolated runtime directory must be owned by root"
        );
        builder.tempdir_in(root)?
    } else {
        builder.tempdir()?
    };
    let runtime_path = runtime.path().canonicalize()?;
    let ready_file = runtime_root
        .as_deref()
        .unwrap_or(&runtime_path)
        .join(READY_FILE);
    if profile != "both" {
        remove_if_present(&ready_file)?;
    }

    // 2. Spawn strictly single-threaded `--spawner` BEFORE starting Tokio runtime threads.
    let spawner = spawner::SpawnerClient::spawn_before_tokio()?;

    // 3. Start single-threaded Tokio runtime.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let result = rt.block_on(async {
        let mut terminate = signal(SignalKind::terminate())?;

        #[cfg(feature = "dev-reload")]
        let reload_server = dev_reload::ReloadServer::bind(&dev_reload_socket_path(
            runtime_root.as_deref(),
            &runtime_path,
        ))?;

        let launch = async {
            #[cfg(feature = "dev-reload")]
            {
                if profile == "both" {
                    let cluster_rx = reload_server.subscribe();
                    let infotainment_rx = reload_server.subscribe();
                    let run_fut = run_both(
                        &runtime_path,
                        bin_dir,
                        display_mode,
                        isolate,
                        &spawner,
                        Some(cluster_rx),
                        Some(infotainment_rx),
                    );
                    tokio::select! {
                        result = run_fut => result,
                        result = reload_server.serve() => result,
                    }
                } else {
                    let rx = reload_server.subscribe();
                    let options = LaunchOptions {
                        bin_dir,
                        display_mode,
                        isolate,
                        both: false,
                    };
                    let run_fut = run(
                        &runtime_path,
                        &ready_file,
                        profile,
                        options,
                        &spawner,
                        Some(rx),
                    );
                    tokio::select! {
                        result = run_fut => result,
                        result = reload_server.serve() => result,
                    }
                }
            }
            #[cfg(not(feature = "dev-reload"))]
            {
                if profile == "both" {
                    run_both(&runtime_path, bin_dir, display_mode, isolate, &spawner).await
                } else {
                    let options = LaunchOptions {
                        bin_dir,
                        display_mode,
                        isolate,
                        both: false,
                    };
                    run(&runtime_path, &ready_file, profile, options, &spawner).await
                }
            }
        };

        tokio::select! {
            result = launch => result,
            _ = terminate.recv() => Ok(()),
            result = tokio::signal::ctrl_c() => result.map_err(Into::into),
        }
    });

    if profile != "both" {
        remove_if_present(&ready_file)?;
    }
    drop(spawner);
    result
}
