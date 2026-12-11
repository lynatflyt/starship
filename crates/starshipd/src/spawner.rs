use anyhow::{bail, ensure, Context, Result};
use libcgroups::common::{self as cgroups_common, CgroupConfig, CgroupManager, ControllerOpt};
use libcontainer::{
    container::{builder::ContainerBuilder, Container},
    syscall::syscall::SyscallType,
};
use oci_spec::runtime::LinuxResourcesBuilder;
use serde::{Deserialize, Serialize};
use starship_common::widget_ctl::{recv_with_fds, send_with_fds, socketpair_seqpacket};
use std::{
    collections::HashMap,
    env, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const SPAWNER_FLAG: &str = "--spawner";
const MAX_CTL_MSG_BYTES: usize = 32 * 1024;

#[derive(Debug, Deserialize, Serialize)]
enum SpawnerRequest {
    Ping,
    LaunchLibcontainer {
        id: String,
        root_path: PathBuf,
        bundle_dir: PathBuf,
    },
    TryWait {
        id: String,
    },
    UpdateCpuWeight {
        id: String,
        weight: u64,
    },
    KillContainer {
        id: String,
        signal: i32,
    },
    DeleteContainer {
        id: String,
    },
}

#[derive(Debug, Deserialize, Serialize)]
enum SpawnerReply {
    Pong,
    Launched {
        pid: u32,
    },
    Running,
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Ok,
    Err(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContainerExitStatus {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

impl ContainerExitStatus {
    #[allow(dead_code)]
    pub fn success(self) -> bool {
        self.code == Some(0) && self.signal.is_none()
    }
}

impl std::fmt::Display for ContainerExitStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(code) = self.code {
            write!(f, "exit status {code}")
        } else if let Some(sig) = self.signal {
            write!(f, "signal {sig}")
        } else {
            f.write_str("exited (status unknown)")
        }
    }
}

struct ClientState {
    sock: OwnedFd,
    child: Child,
}

impl Drop for ClientState {
    fn drop(&mut self) {
        // Closing `sock` happens automatically if we close/shutdown first, but `child` needs wait.
        unsafe {
            libc::shutdown(self.sock.as_raw_fd(), libc::SHUT_RDWR);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Handle to the pre-forked, strictly single-threaded `--spawner` child process.
/// Must be created BEFORE starting any Tokio runtime or worker threads.
#[derive(Clone)]
pub struct SpawnerClient {
    inner: Arc<Mutex<ClientState>>,
}

impl SpawnerClient {
    pub fn spawn_before_tokio() -> Result<Self> {
        let exe = env::current_exe().context("locate starshipd executable for --spawner")?;
        let (parent_fd, child_fd) =
            socketpair_seqpacket().context("create spawner SEQPACKET pair")?;
        let child_raw = child_fd.as_raw_fd();

        let mut cmd = Command::new(exe);
        cmd.args([SPAWNER_FLAG, "3"])
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(move || {
                let mut fd = child_raw;
                if fd != 3 {
                    if libc::dup2(fd, 3) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if fd > 3 {
                        libc::close(fd);
                    }
                    fd = 3;
                }
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }

        let child = cmd.spawn().context("spawn starshipd --spawner helper")?;
        drop(child_fd);

        let client = Self {
            inner: Arc::new(Mutex::new(ClientState {
                sock: parent_fd,
                child,
            })),
        };
        match client.rpc(&SpawnerRequest::Ping, &[])? {
            SpawnerReply::Pong => Ok(client),
            other => bail!("unexpected spawner Ping reply: {other:?}"),
        }
    }

    pub fn launch_libcontainer(
        &self,
        id: &str,
        root_path: &Path,
        bundle_dir: &Path,
        wayland_fd: OwnedFd,
        broker_fd: OwnedFd,
    ) -> Result<u32> {
        let req = SpawnerRequest::LaunchLibcontainer {
            id: id.to_owned(),
            root_path: root_path.to_path_buf(),
            bundle_dir: bundle_dir.to_path_buf(),
        };
        let reply = self.rpc(&req, &[wayland_fd.as_raw_fd(), broker_fd.as_raw_fd()])?;
        drop(wayland_fd);
        drop(broker_fd);
        match reply {
            SpawnerReply::Launched { pid } => Ok(pid),
            SpawnerReply::Err(msg) => bail!("libcontainer launch failed: {msg}"),
            other => bail!("unexpected LaunchLibcontainer reply: {other:?}"),
        }
    }

    pub fn try_wait(&self, id: &str) -> Result<Option<ContainerExitStatus>> {
        match self.rpc(&SpawnerRequest::TryWait { id: id.to_owned() }, &[])? {
            SpawnerReply::Running => Ok(None),
            SpawnerReply::Exited { code, signal } => Ok(Some(ContainerExitStatus { code, signal })),
            SpawnerReply::Err(msg) => bail!("TryWait failed for {id}: {msg}"),
            other => bail!("unexpected TryWait reply: {other:?}"),
        }
    }

    pub fn update_cpu_weight(&self, id: &str, weight: u64) -> Result<()> {
        match self.rpc(
            &SpawnerRequest::UpdateCpuWeight {
                id: id.to_owned(),
                weight,
            },
            &[],
        )? {
            SpawnerReply::Ok => Ok(()),
            SpawnerReply::Err(msg) => bail!("UpdateCpuWeight failed for {id}: {msg}"),
            other => bail!("unexpected UpdateCpuWeight reply: {other:?}"),
        }
    }

    pub fn kill_container(&self, id: &str, signal: i32) -> Result<()> {
        match self.rpc(
            &SpawnerRequest::KillContainer {
                id: id.to_owned(),
                signal,
            },
            &[],
        )? {
            SpawnerReply::Ok => Ok(()),
            SpawnerReply::Err(msg) => bail!("KillContainer failed for {id}: {msg}"),
            other => bail!("unexpected KillContainer reply: {other:?}"),
        }
    }

    pub fn delete_container(&self, id: &str) -> Result<()> {
        match self.rpc(&SpawnerRequest::DeleteContainer { id: id.to_owned() }, &[])? {
            SpawnerReply::Ok => Ok(()),
            SpawnerReply::Err(msg) => bail!("DeleteContainer failed for {id}: {msg}"),
            other => bail!("unexpected DeleteContainer reply: {other:?}"),
        }
    }

    fn rpc(&self, req: &SpawnerRequest, fds: &[RawFd]) -> Result<SpawnerReply> {
        let guard = self.inner.lock().expect("spawner client mutex");
        let payload = serde_json::to_vec(req)?;
        send_with_fds(guard.sock.as_raw_fd(), &payload, fds)
            .context("send request to starshipd --spawner")?;
        let mut buf = vec![0u8; MAX_CTL_MSG_BYTES];
        let (n, _) =
            recv_with_fds(guard.sock.as_raw_fd(), &mut buf).context("recv reply from spawner")?;
        ensure!(
            n > 0,
            "starshipd --spawner closed control socket unexpectedly"
        );
        serde_json::from_slice(&buf[..n]).context("decode spawner reply")
    }
}

/// If invoked as `starshipd --spawner <ctl_fd>`, runs the single-threaded container spawner
/// loop until EOF and returns `Ok(true)` so `main()` can exit immediately.
pub fn maybe_run_spawner() -> Result<bool> {
    let args: Vec<String> = env::args().collect();
    if args.len() != 3 || args[1] != SPAWNER_FLAG {
        return Ok(false);
    }
    let raw_fd: RawFd = args[2]
        .parse()
        .context("parse --spawner control file descriptor")?;
    run_spawner_loop(raw_fd)?;
    Ok(true)
}

struct SpawnedContainer {
    container: Container,
    pid: i32,
}

fn move_fd_high_cloexec(raw_fd: RawFd) -> io::Result<OwnedFd> {
    let moved = unsafe { libc::fcntl(raw_fd, libc::F_DUPFD_CLOEXEC, 10) };
    if moved < 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        libc::close(raw_fd);
    }
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

fn stage_inherited_fds(fd_a: OwnedFd, fd_b: OwnedFd) -> io::Result<()> {
    use std::os::fd::IntoRawFd;
    let mut a = fd_a.into_raw_fd();
    let mut b = fd_b.into_raw_fd();

    if a == 3 || a == 4 {
        let duped = unsafe { libc::fcntl(a, libc::F_DUPFD_CLOEXEC, 10) };
        if duped < 0 {
            return Err(io::Error::last_os_error());
        }
        unsafe { libc::close(a) };
        a = duped;
    }
    if b == 3 || b == 4 {
        let duped = unsafe { libc::fcntl(b, libc::F_DUPFD_CLOEXEC, 10) };
        if duped < 0 {
            return Err(io::Error::last_os_error());
        }
        unsafe { libc::close(b) };
        b = duped;
    }

    if unsafe { libc::dup2(a, 3) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::dup2(b, 4) } < 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        libc::close(a);
        libc::close(b);
    }

    if unsafe { libc::fcntl(3, libc::F_SETFD, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(4, libc::F_SETFD, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn close_staged_fds() {
    unsafe {
        libc::close(3);
        libc::close(4);
    }
}

fn decode_wait_status(status: libc::c_int) -> ContainerExitStatus {
    if libc::WIFEXITED(status) {
        ContainerExitStatus {
            code: Some(libc::WEXITSTATUS(status)),
            signal: None,
        }
    } else if libc::WIFSIGNALED(status) {
        ContainerExitStatus {
            code: None,
            signal: Some(libc::WTERMSIG(status)),
        }
    } else {
        ContainerExitStatus {
            code: None,
            signal: None,
        }
    }
}

fn run_spawner_loop(initial_ctl_fd: RawFd) -> Result<()> {
    // Prevent libcontainer from inspecting host systemd socket activation variables.
    env::remove_var("LISTEN_FDS");
    env::remove_var("LISTEN_PID");
    env::remove_var("NOTIFY_SOCKET");

    // Relocate ctl socket >= 10 with FD_CLOEXEC so FDs 3 and 4 remain free for with_preserved_fds(2).
    let ctl_fd = move_fd_high_cloexec(initial_ctl_fd).context("relocate spawner ctl fd")?;
    let mut containers: HashMap<String, SpawnedContainer> = HashMap::new();
    let mut buf = vec![0u8; MAX_CTL_MSG_BYTES];

    loop {
        let (n, mut fds) = match recv_with_fds(ctl_fd.as_raw_fd(), &mut buf) {
            Ok(res) => res,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        let req: SpawnerRequest = match serde_json::from_slice(&buf[..n]) {
            Ok(req) => req,
            Err(err) => {
                let reply = SpawnerReply::Err(format!("invalid spawner request: {err}"));
                let _ = send_with_fds(ctl_fd.as_raw_fd(), &serde_json::to_vec(&reply)?, &[]);
                continue;
            }
        };

        let reply = handle_spawner_request(req, &mut fds, &mut containers);
        drop(fds);
        let wire = serde_json::to_vec(&reply)?;
        if send_with_fds(ctl_fd.as_raw_fd(), &wire, &[]).is_err() {
            break;
        }
    }

    // Best-effort cleanup of any live containers on parent disconnect.
    for (_id, mut entry) in containers.drain() {
        unsafe {
            libc::kill(entry.pid, libc::SIGKILL);
            let mut status: libc::c_int = 0;
            let _ = libc::waitpid(entry.pid, &mut status, 0);
        }
        let _ = entry.container.delete(true);
    }
    Ok(())
}

fn handle_spawner_request(
    req: SpawnerRequest,
    fds: &mut Vec<OwnedFd>,
    containers: &mut HashMap<String, SpawnedContainer>,
) -> SpawnerReply {
    match req {
        SpawnerRequest::Ping => SpawnerReply::Pong,
        SpawnerRequest::LaunchLibcontainer {
            id,
            root_path,
            bundle_dir,
        } => {
            if fds.len() != 2 {
                return SpawnerReply::Err(format!(
                    "expected 2 preserved FDs ([wayland, broker]), got {}",
                    fds.len()
                ));
            }
            let wayland_fd = fds.remove(0);
            let broker_fd = fds.remove(0);
            if let Err(err) = stage_inherited_fds(wayland_fd, broker_fd) {
                close_staged_fds();
                return SpawnerReply::Err(format!("stage inherited FDs failed: {err}"));
            }

            let build_res = (|| -> Result<SpawnedContainer> {
                let (mut container, _pty) =
                    ContainerBuilder::new(id.clone(), SyscallType::default())
                        .validate_id()?
                        .with_root_path(&root_path)?
                        .with_preserved_fds(2)
                        .as_init(&bundle_dir)
                        .with_systemd(false)
                        .with_detach(true)
                        .build()?;
                container.start()?;
                let pid = container
                    .pid()
                    .context("container started without init pid")?
                    .as_raw();
                Ok(SpawnedContainer { container, pid })
            })();

            close_staged_fds();

            match build_res {
                Ok(entry) => {
                    let pid = entry.pid as u32;
                    containers.insert(id, entry);
                    SpawnerReply::Launched { pid }
                }
                Err(err) => SpawnerReply::Err(format!("{err:#}")),
            }
        }
        SpawnerRequest::TryWait { id } => {
            let Some(entry) = containers.get(&id) else {
                return SpawnerReply::Err(format!("unknown container {id}"));
            };
            let mut status: libc::c_int = 0;
            let rc = unsafe { libc::waitpid(entry.pid, &mut status, libc::WNOHANG) };
            if rc == 0 {
                SpawnerReply::Running
            } else if rc > 0 {
                let exit = decode_wait_status(status);
                if let Some(mut entry) = containers.remove(&id) {
                    let _ = entry.container.delete(true);
                }
                SpawnerReply::Exited {
                    code: exit.code,
                    signal: exit.signal,
                }
            } else {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ECHILD) {
                    if let Some(mut entry) = containers.remove(&id) {
                        let _ = entry.container.delete(true);
                    }
                    SpawnerReply::Exited {
                        code: None,
                        signal: None,
                    }
                } else {
                    SpawnerReply::Err(format!("waitpid failed: {err}"))
                }
            }
        }
        SpawnerRequest::UpdateCpuWeight { id, weight } => {
            let Some(entry) = containers.get(&id) else {
                return SpawnerReply::Ok;
            };
            match apply_cpu_weight(&entry.container, weight) {
                Ok(()) => SpawnerReply::Ok,
                Err(err) => SpawnerReply::Err(format!("{err:#}")),
            }
        }
        SpawnerRequest::KillContainer { id, signal } => {
            let Some(entry) = containers.get(&id) else {
                return SpawnerReply::Ok;
            };
            let rc = unsafe { libc::kill(entry.pid, signal) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::ESRCH) {
                    return SpawnerReply::Err(format!("kill({signal}) failed: {err}"));
                }
            }
            SpawnerReply::Ok
        }
        SpawnerRequest::DeleteContainer { id } => {
            if let Some(mut entry) = containers.remove(&id) {
                unsafe {
                    libc::kill(entry.pid, libc::SIGKILL);
                    let mut status: libc::c_int = 0;
                    let _ = libc::waitpid(entry.pid, &mut status, 0);
                }
                if let Err(err) = entry.container.delete(true) {
                    return SpawnerReply::Err(format!("container.delete failed: {err}"));
                }
            }
            SpawnerReply::Ok
        }
    }
}

fn apply_cpu_weight(container: &Container, weight: u64) -> Result<()> {
    let cgroup_path = container.spec()?.cgroup_path;
    let cmanager = cgroups_common::create_cgroup_manager(CgroupConfig {
        cgroup_path,
        systemd_cgroup: false,
        container_name: container.id().to_owned(),
    })?;
    let mut unified = HashMap::new();
    unified.insert("cpu.weight".to_owned(), weight.clamp(1, 10_000).to_string());
    let resources = LinuxResourcesBuilder::default()
        .unified(unified)
        .build()
        .context("build LinuxResources for cpu.weight update")?;
    cmanager.apply(&ControllerOpt {
        resources: &resources,
        disable_oom_killer: false,
        oom_score_adj: None,
        freezer_state: None,
    })?;
    Ok(())
}
