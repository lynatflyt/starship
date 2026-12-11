use crate::{
    identity,
    oci::{build_oci_spec, ContainerFsLayout},
    spawner::{ContainerExitStatus, SpawnerClient},
};
use anyhow::{bail, Context, Result};
use starship_protocol::{app_broker::BROKER_FD_ENV, app_manifest::AppManifest};
use std::{
    env, fs, io,
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxMode {
    Libcontainer,
    HostSandbox,
}

impl SandboxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Libcontainer => "libcontainer",
            Self::HostSandbox => "host-sandbox",
        }
    }
}

pub struct AppLaunchSpec {
    pub instance_id: String,
    pub manifest: AppManifest,
    pub manifest_path: PathBuf,
    pub binary_override: Option<PathBuf>,
    pub app_bundle_dir: PathBuf,
    pub data_dir: PathBuf,
    pub wayland_fd: OwnedFd,
    pub broker_fd: OwnedFd,
    pub headless: bool,
    pub isolate: bool,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

pub trait RuntimeBackend: Send + Sync {
    fn mode(&self) -> SandboxMode;
    fn launch(&self, spec: AppLaunchSpec) -> Result<AppProcessHandle>;
}

pub enum AppProcessHandle {
    Host {
        child: Child,
        pid: u32,
        graceful_shutdown: bool,
    },
    Libcontainer {
        id: String,
        pid: u32,
        spawner: SpawnerClient,
        graceful_shutdown: bool,
        exited: bool,
        _bundle_dir: tempfile::TempDir,
    },
}

impl AppProcessHandle {
    pub fn pid(&self) -> u32 {
        match self {
            Self::Host { pid, .. } | Self::Libcontainer { pid, .. } => *pid,
        }
    }

    #[cfg_attr(not(feature = "dev-reload"), allow(dead_code))]
    pub fn set_graceful_shutdown(&mut self, graceful: bool) {
        match self {
            Self::Host {
                graceful_shutdown, ..
            }
            | Self::Libcontainer {
                graceful_shutdown, ..
            } => *graceful_shutdown = graceful,
        }
    }

    #[allow(dead_code)]
    pub fn set_cpu_weight(&self, weight: u64) -> Result<()> {
        match self {
            Self::Host { .. } => Ok(()),
            Self::Libcontainer { id, spawner, .. } => spawner.update_cpu_weight(id, weight),
        }
    }

    pub fn try_wait(&mut self) -> Result<Option<ContainerExitStatus>> {
        match self {
            Self::Host { child, .. } => Ok(child.try_wait()?.map(|st| {
                use std::os::unix::process::ExitStatusExt;
                ContainerExitStatus {
                    code: st.code(),
                    signal: st.signal(),
                }
            })),
            Self::Libcontainer {
                id,
                spawner,
                exited,
                ..
            } => {
                if *exited {
                    return Ok(Some(ContainerExitStatus {
                        code: None,
                        signal: None,
                    }));
                }
                let res = spawner.try_wait(id)?;
                if res.is_some() {
                    *exited = true;
                }
                Ok(res)
            }
        }
    }
}

impl Drop for AppProcessHandle {
    fn drop(&mut self) {
        match self {
            Self::Host {
                child,
                graceful_shutdown,
                ..
            } => {
                if !matches!(child.try_wait(), Ok(None)) {
                    return;
                }
                if *graceful_shutdown
                    && unsafe { libc::kill(child.id() as i32, libc::SIGTERM) } == 0
                {
                    let deadline = Instant::now() + Duration::from_secs(1);
                    while Instant::now() < deadline {
                        if !matches!(child.try_wait(), Ok(None)) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
            Self::Libcontainer {
                id,
                spawner,
                graceful_shutdown,
                exited,
                ..
            } => {
                if *exited {
                    return;
                }
                if *graceful_shutdown {
                    let _ = spawner.kill_container(id, libc::SIGTERM);
                    let deadline = Instant::now() + Duration::from_secs(1);
                    while Instant::now() < deadline {
                        if let Ok(Some(_)) = spawner.try_wait(id) {
                            *exited = true;
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                let _ = spawner.delete_container(id);
                *exited = true;
            }
        }
    }
}

pub struct HostSandboxBackend;

impl RuntimeBackend for HostSandboxBackend {
    fn mode(&self) -> SandboxMode {
        SandboxMode::HostSandbox
    }

    fn launch(&self, spec: AppLaunchSpec) -> Result<AppProcessHandle> {
        let bin = spec
            .binary_override
            .clone()
            .unwrap_or_else(|| PathBuf::from(&spec.manifest.entrypoint[0]));
        let mut command = Command::new(&bin);
        if spec.manifest.entrypoint.len() > 1 {
            command.args(&spec.manifest.entrypoint[1..]);
        }
        command
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", &spec.data_dir)
            .env("XDG_RUNTIME_DIR", "/nonexistent")
            .env("WAYLAND_SOCKET", "3")
            .env(BROKER_FD_ENV, "4")
            .env("QT_QPA_PLATFORM", "wayland")
            .env("QT_WAYLAND_DISABLE_WINDOWDECORATION", "1")
            .env("STARSHIP_APP_MANIFEST", &spec.manifest_path)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        if spec.headless {
            command
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .env("QSG_RHI_BACKEND", "software");
        } else {
            for var in ["MESA_LOADER_DRIVER_OVERRIDE", "GALLIUM_DRIVER"] {
                if let Some(val) = env::var_os(var) {
                    command.env(var, val);
                }
            }
        }

        if !spec.isolate {
            if let Some(qml) = env::var_os("STARSHIP_API_EXAMPLES_QML") {
                command.env("STARSHIP_API_EXAMPLES_QML", qml);
            }
        }

        if let (Some(uid), Some(gid)) = (spec.uid, spec.gid) {
            identity::launch(&mut command, uid, gid);
        }

        let wl_raw = spec.wayland_fd.as_raw_fd();
        let broker_raw = spec.broker_fd.as_raw_fd();

        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(move || {
                let mut a = wl_raw;
                let mut b = broker_raw;
                if a == 3 || a == 4 {
                    a = libc::fcntl(a, libc::F_DUPFD_CLOEXEC, 5);
                    if a < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if b == 3 || b == 4 {
                    b = libc::fcntl(b, libc::F_DUPFD_CLOEXEC, 5);
                    if b < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if libc::dup2(a, 3) < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::dup2(b, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                if a > 4 {
                    libc::close(a);
                }
                if b > 4 {
                    libc::close(b);
                }
                if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::fcntl(4, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }

                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);

                let zero_core = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                let _ = libc::setrlimit(libc::RLIMIT_CORE, &zero_core);
                Ok(())
            });
        }

        let child = command
            .spawn()
            .with_context(|| format!("spawn host-sandboxed app {}", spec.manifest.app_id))?;
        let pid = child.id();
        drop(spec.wayland_fd);
        drop(spec.broker_fd);

        Ok(AppProcessHandle::Host {
            child,
            pid,
            graceful_shutdown: false,
        })
    }
}

pub struct LibcontainerBackend {
    spawner: SpawnerClient,
    state_root: PathBuf,
    runtime_usr_dir: PathBuf,
}

impl LibcontainerBackend {
    pub fn new(spawner: SpawnerClient, state_root: PathBuf, runtime_usr_dir: PathBuf) -> Self {
        Self {
            spawner,
            state_root,
            runtime_usr_dir,
        }
    }
}

fn scan_dri_render_nodes() -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir("/dev/dri") else {
        return Vec::new();
    };
    let mut nodes: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    nodes
}

fn prepare_rootfs_skeleton(rootfs_dir: &Path) -> Result<()> {
    for dir in [
        "proc", "sys", "dev", "dev/pts", "dev/shm", "dev/dri", "tmp", "run", "usr", "lib", "lib64",
        "app", "data",
    ] {
        fs::create_dir_all(rootfs_dir.join(dir))
            .with_context(|| format!("create container rootfs dir {dir}"))?;
    }
    Ok(())
}

impl RuntimeBackend for LibcontainerBackend {
    fn mode(&self) -> SandboxMode {
        SandboxMode::Libcontainer
    }

    fn launch(&self, spec: AppLaunchSpec) -> Result<AppProcessHandle> {
        fs::create_dir_all(&self.state_root).context("create container state root")?;
        let bundle_temp = tempfile::Builder::new()
            .prefix(&format!("bundle-{}-", spec.instance_id))
            .tempdir_in(&self.state_root)
            .context("create temporary OCI bundle directory")?;
        let bundle_dir = bundle_temp.path().to_path_buf();
        let rootfs_dir = bundle_dir.join("rootfs");
        prepare_rootfs_skeleton(&rootfs_dir)?;

        let uid = spec.uid.unwrap_or(identity::INFOTAINMENT_UI);
        let gid = spec.gid.unwrap_or(uid);
        let layout = ContainerFsLayout {
            rootfs_dir,
            runtime_usr_dir: self.runtime_usr_dir.clone(),
            app_bundle_dir: spec.app_bundle_dir,
            data_dir: spec.data_dir,
            dri_render_nodes: if spec.manifest.allows_gpu() {
                scan_dri_render_nodes()
            } else {
                Vec::new()
            },
            uid,
            gid,
        };
        let oci_spec = build_oci_spec(&spec.manifest, &layout, spec.headless)?;
        let config_json = serde_json::to_vec_pretty(&oci_spec)?;
        fs::write(bundle_dir.join("config.json"), config_json).context("write OCI config.json")?;

        let pid = self.spawner.launch_libcontainer(
            &spec.instance_id,
            &self.state_root,
            &bundle_dir,
            spec.wayland_fd,
            spec.broker_fd,
        )?;

        Ok(AppProcessHandle::Libcontainer {
            id: spec.instance_id,
            pid,
            spawner: self.spawner.clone(),
            graceful_shutdown: false,
            exited: false,
            _bundle_dir: bundle_temp,
        })
    }
}

fn has_cap_sys_admin() -> bool {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return false;
    };
    let Some(line) = status.lines().find(|l| l.starts_with("CapEff:")) else {
        return false;
    };
    let Some(hex) = line.split_whitespace().nth(1) else {
        return false;
    };
    u64::from_str_radix(hex, 16).is_ok_and(|caps| (caps & (1u64 << 21)) != 0)
}

pub fn select_backend(
    spawner: SpawnerClient,
    runtime_dir: &Path,
) -> Result<Arc<dyn RuntimeBackend>> {
    let runtime_usr = env::var_os("STARSHIP_CONTAINER_RUNTIME_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/starship/runtime"));
    let state_root = runtime_dir.join("containers");
    let forced = env::var("STARSHIP_APP_BACKEND").ok();

    match forced.as_deref() {
        Some("host-sandbox") => Ok(Arc::new(HostSandboxBackend)),
        Some("libcontainer") => {
            if unsafe { libc::geteuid() } != 0 || !has_cap_sys_admin() {
                bail!("STARSHIP_APP_BACKEND=libcontainer requires root + CAP_SYS_ADMIN");
            }
            if !runtime_usr.is_dir() {
                bail!(
                    "STARSHIP_APP_BACKEND=libcontainer requires runtime layer directory at {}",
                    runtime_usr.display()
                );
            }
            Ok(Arc::new(LibcontainerBackend::new(
                spawner,
                state_root,
                runtime_usr,
            )))
        }
        Some(other) => bail!("unknown STARSHIP_APP_BACKEND='{other}'"),
        None => {
            if unsafe { libc::geteuid() } == 0
                && has_cap_sys_admin()
                && runtime_usr.is_dir()
                && Path::new("/sys/fs/cgroup/cgroup.controllers").exists()
            {
                Ok(Arc::new(LibcontainerBackend::new(
                    spawner,
                    state_root,
                    runtime_usr,
                )))
            } else {
                Ok(Arc::new(HostSandboxBackend))
            }
        }
    }
}
