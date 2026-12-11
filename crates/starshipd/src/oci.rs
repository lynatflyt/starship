#[cfg(not(feature = "libseccomp"))]
compile_error!("starshipd requires libseccomp feature for libcontainer");

use anyhow::{Context, Result};
use oci_spec::runtime::{
    Arch, Capability as OciCapability, LinuxBuilder, LinuxCapabilitiesBuilder, LinuxDeviceBuilder,
    LinuxDeviceCgroupBuilder, LinuxDeviceType, LinuxMemoryBuilder, LinuxNamespaceBuilder,
    LinuxNamespaceType, LinuxPidsBuilder, LinuxResourcesBuilder, LinuxSeccompAction,
    LinuxSeccompBuilder, LinuxSyscallBuilder, Mount, MountBuilder, ProcessBuilder, RootBuilder,
    Spec, SpecBuilder, UserBuilder,
};
use starship_protocol::{app_broker::BROKER_FD_ENV, app_manifest::AppManifest};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct ContainerFsLayout {
    pub rootfs_dir: PathBuf,
    pub runtime_usr_dir: PathBuf,
    pub app_bundle_dir: PathBuf,
    pub data_dir: PathBuf,
    pub dri_render_nodes: Vec<PathBuf>,
    pub uid: u32,
    pub gid: u32,
}

fn make_mount(dest: &str, typ: &str, source: &Path, options: &[&str]) -> Result<Mount> {
    MountBuilder::default()
        .destination(PathBuf::from(dest))
        .typ(typ)
        .source(source.to_path_buf())
        .options(options.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
        .build()
        .with_context(|| format!("build OCI mount {dest}"))
}

fn seccomp_architectures() -> Vec<Arch> {
    match std::env::consts::ARCH {
        "x86_64" => vec![Arch::ScmpArchX86_64],
        "aarch64" => vec![Arch::ScmpArchAarch64],
        "riscv64" => vec![Arch::ScmpArchRiscv64],
        "arm" => vec![Arch::ScmpArchArm],
        _ => vec![Arch::ScmpArchX86_64, Arch::ScmpArchAarch64],
    }
}

fn default_allowed_syscalls() -> Vec<String> {
    [
        // Process, memory & dynamic linker
        "access",
        "arch_prctl",
        "brk",
        "clone",
        "clone3",
        "close",
        "close_range",
        "dup",
        "dup2",
        "dup3",
        "execve",
        "exit",
        "exit_group",
        "faccessat",
        "faccessat2",
        "fcntl",
        "fdatasync",
        "fstat",
        "fstatfs",
        "fsync",
        "ftruncate",
        "futex",
        "futex_waitv",
        "getcwd",
        "getdents64",
        "getegid",
        "geteuid",
        "getgid",
        "getgroups",
        "getpeername",
        "getpgid",
        "getpgrp",
        "getpid",
        "getppid",
        "getrandom",
        "getresgid",
        "getresuid",
        "getrlimit",
        "getrusage",
        "getsid",
        "getsockname",
        "getsockopt",
        "gettid",
        "gettimeofday",
        "getuid",
        "ioctl",
        "kill",
        "lseek",
        "lstat",
        "madvise",
        "membarrier",
        "memfd_create",
        "mmap",
        "mprotect",
        "mremap",
        "munmap",
        "nanosleep",
        "newfstatat",
        "open",
        "openat",
        "openat2",
        "pipe",
        "pipe2",
        "poll",
        "ppoll",
        "prctl",
        "pread64",
        "prlimit64",
        "pselect6",
        "pwrite64",
        "read",
        "readlink",
        "readlinkat",
        "readv",
        "recvfrom",
        "recvmsg",
        "rename",
        "renameat",
        "renameat2",
        "restart_syscall",
        "rseq",
        "rt_sigaction",
        "rt_sigpending",
        "rt_sigprocmask",
        "rt_sigqueueinfo",
        "rt_sigreturn",
        "rt_sigsuspend",
        "rt_sigtimedwait",
        "sched_getaffinity",
        "sched_getparam",
        "sched_getscheduler",
        "sched_setaffinity",
        "sched_yield",
        "select",
        "sendmsg",
        "sendto",
        "set_robust_list",
        "set_tid_address",
        "setsockopt",
        "shutdown",
        "sigaltstack",
        "socket",
        "socketpair",
        "stat",
        "statfs",
        "statx",
        "symlink",
        "symlinkat",
        "sysinfo",
        "tgkill",
        "timerfd_create",
        "timerfd_gettime",
        "timerfd_settime",
        "tkill",
        "truncate",
        "umask",
        "uname",
        "unlink",
        "unlinkat",
        "utimensat",
        "wait4",
        "waitid",
        "write",
        "writev",
        "clock_getres",
        "clock_gettime",
        "clock_nanosleep",
        "epoll_create1",
        "epoll_ctl",
        "epoll_pwait",
        "epoll_wait",
        "eventfd",
        "eventfd2",
        "mkdir",
        "mkdirat",
        "rmdir",
        "chmod",
        "fchmod",
        "fchmodat",
        "chdir",
        "fchdir",
        "flock",
        "fallocate",
        "preadv",
        "pwritev",
        "copy_file_range",
        "sendfile",
        "splice",
        "getxattr",
        "lgetxattr",
        "fgetxattr",
        "listxattr",
        "connect",
        "bind",
        "listen",
        "accept",
        "accept4",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub fn build_oci_spec(
    manifest: &AppManifest,
    layout: &ContainerFsLayout,
    headless: bool,
) -> Result<Spec> {
    let mut mounts = vec![
        make_mount(
            "/proc",
            "proc",
            Path::new("proc"),
            &["nosuid", "nodev", "noexec"],
        )?,
        make_mount(
            "/dev",
            "tmpfs",
            Path::new("tmpfs"),
            &["nosuid", "strictatime", "mode=755", "size=65536k"],
        )?,
        make_mount(
            "/dev/pts",
            "devpts",
            Path::new("devpts"),
            &[
                "nosuid",
                "noexec",
                "newinstance",
                "ptmxmode=0666",
                "mode=0620",
            ],
        )?,
        make_mount(
            "/dev/shm",
            "tmpfs",
            Path::new("tmpfs"),
            &["nosuid", "noexec", "nodev", "mode=1777", "size=65536k"],
        )?,
        make_mount(
            "/sys",
            "sysfs",
            Path::new("sysfs"),
            &["nosuid", "noexec", "nodev", "ro"],
        )?,
        make_mount(
            "/tmp",
            "tmpfs",
            Path::new("tmpfs"),
            &["nosuid", "nodev", "noexec", "size=64m"],
        )?,
        make_mount(
            "/run",
            "tmpfs",
            Path::new("tmpfs"),
            &["nosuid", "nodev", "noexec", "mode=755", "size=16m"],
        )?,
        make_mount(
            "/usr",
            "bind",
            &layout.runtime_usr_dir,
            &["rbind", "ro", "nosuid"],
        )?,
        make_mount(
            "/app",
            "bind",
            &layout.app_bundle_dir,
            &["rbind", "ro", "nosuid", "nodev"],
        )?,
        make_mount(
            "/data",
            "bind",
            &layout.data_dir,
            &["rbind", "rw", "nosuid", "nodev"],
        )?,
    ];

    for subdir in ["lib", "lib64"] {
        let candidate = layout.runtime_usr_dir.join(subdir);
        if candidate.is_dir() {
            mounts.push(make_mount(
                &format!("/{subdir}"),
                "bind",
                &candidate,
                &["rbind", "ro", "nosuid"],
            )?);
        }
    }

    let mut devices = Vec::new();
    let mut device_cgroups = vec![
        // Default deny all device nodes
        LinuxDeviceCgroupBuilder::default()
            .allow(false)
            .access("rwm")
            .build()
            .context("build deny-all device cgroup rule")?,
        // PTY + standard pseudo-devices
        LinuxDeviceCgroupBuilder::default()
            .allow(true)
            .typ(LinuxDeviceType::C)
            .major(1)
            .access("rwm")
            .build()
            .context("build mem/null/zero device cgroup rule")?,
        LinuxDeviceCgroupBuilder::default()
            .allow(true)
            .typ(LinuxDeviceType::C)
            .major(5)
            .access("rwm")
            .build()
            .context("build tty device cgroup rule")?,
        LinuxDeviceCgroupBuilder::default()
            .allow(true)
            .typ(LinuxDeviceType::C)
            .major(136)
            .access("rwm")
            .build()
            .context("build pts device cgroup rule")?,
    ];

    // Fail-closed GPU access: /dev/dri/renderD* is exposed ONLY when gpu.render is declared.
    if manifest.allows_gpu() {
        for node in &layout.dri_render_nodes {
            let Some(file_name) = node.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !file_name.starts_with("renderD") {
                continue;
            }
            let minor = file_name["renderD".len()..]
                .parse::<i64>()
                .ok()
                .filter(|m| (128..=255).contains(m));
            let dest = PathBuf::from("/dev/dri").join(file_name);
            devices.push(
                LinuxDeviceBuilder::default()
                    .path(dest.clone())
                    .typ(LinuxDeviceType::C)
                    .major(226)
                    .minor(minor.unwrap_or(128))
                    .file_mode(0o666u32)
                    .uid(0u32)
                    .gid(0u32)
                    .build()
                    .with_context(|| format!("build DRI render device {}", dest.display()))?,
            );
            if let Some(m) = minor {
                device_cgroups.push(
                    LinuxDeviceCgroupBuilder::default()
                        .allow(true)
                        .typ(LinuxDeviceType::C)
                        .major(226)
                        .minor(m)
                        .access("rw")
                        .build()
                        .context("build DRI render cgroup rule")?,
                );
            }
            if node.exists() {
                mounts.push(make_mount(
                    &dest.to_string_lossy(),
                    "bind",
                    node,
                    &["bind", "rw", "nosuid", "noexec"],
                )?);
            }
        }
    }

    let namespaces = [
        LinuxNamespaceType::Mount,
        LinuxNamespaceType::Pid,
        LinuxNamespaceType::Ipc,
        LinuxNamespaceType::Uts,
        LinuxNamespaceType::Cgroup,
        LinuxNamespaceType::Network,
    ]
    .into_iter()
    .map(|typ| {
        LinuxNamespaceBuilder::default()
            .typ(typ)
            .build()
            .context("build OCI namespace")
    })
    .collect::<Result<Vec<_>>>()?;

    let mem_max = (manifest.resources.memory_max_mb * 1024 * 1024) as i64;
    let mem_high = (manifest.resources.memory_high_mb * 1024 * 1024) as i64;
    let mut unified = HashMap::new();
    unified.insert(
        "cpu.weight".to_owned(),
        manifest.resources.cpu_weight_fg.to_string(),
    );
    unified.insert("memory.high".to_owned(), mem_high.to_string());

    let resources = LinuxResourcesBuilder::default()
        .devices(device_cgroups)
        .memory(
            LinuxMemoryBuilder::default()
                .limit(mem_max)
                .reservation(mem_high)
                .build()
                .context("build OCI memory resources")?,
        )
        .pids(
            LinuxPidsBuilder::default()
                .limit(manifest.resources.pids_max as i64)
                .build()
                .context("build OCI pids resources")?,
        )
        .unified(unified)
        .build()
        .context("build OCI LinuxResources")?;

    let seccomp = LinuxSeccompBuilder::default()
        .default_action(LinuxSeccompAction::ScmpActErrno)
        .default_errno_ret(libc::EPERM as u32)
        .architectures(seccomp_architectures())
        .syscalls(vec![LinuxSyscallBuilder::default()
            .names(default_allowed_syscalls())
            .action(LinuxSeccompAction::ScmpActAllow)
            .build()
            .context("build seccomp allowlist rule")?])
        .build()
        .context("build OCI seccomp profile")?;

    let linux = LinuxBuilder::default()
        .namespaces(namespaces)
        .devices(devices)
        .resources(resources)
        .seccomp(seccomp)
        .masked_paths(
            [
                "/proc/acpi",
                "/proc/asound",
                "/proc/kcore",
                "/proc/keys",
                "/proc/latency_stats",
                "/proc/timer_list",
                "/proc/timer_stats",
                "/proc/sched_debug",
                "/proc/scsi",
                "/sys/firmware",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        )
        .readonly_paths(
            [
                "/proc/bus",
                "/proc/fs",
                "/proc/irq",
                "/proc/sys",
                "/proc/sysrq-trigger",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        )
        .build()
        .context("build OCI Linux config")?;

    let empty_caps: HashSet<OciCapability> = HashSet::new();
    let capabilities = LinuxCapabilitiesBuilder::default()
        .bounding(empty_caps.clone())
        .effective(empty_caps.clone())
        .inheritable(empty_caps.clone())
        .permitted(empty_caps.clone())
        .ambient(empty_caps)
        .build()
        .context("build empty OCI capabilities")?;

    let mut env = vec![
        "PATH=/usr/local/bin:/usr/bin:/bin:/app/bin".to_owned(),
        "HOME=/data".to_owned(),
        "XDG_RUNTIME_DIR=/tmp".to_owned(),
        "WAYLAND_SOCKET=3".to_owned(),
        format!("{BROKER_FD_ENV}=4"),
        "QT_QPA_PLATFORM=wayland".to_owned(),
        "QT_WAYLAND_DISABLE_WINDOWDECORATION=1".to_owned(),
        "STARSHIP_APP_MANIFEST=/app/manifest.json".to_owned(),
    ];
    if headless {
        env.push("LIBGL_ALWAYS_SOFTWARE=1".to_owned());
        env.push("QSG_RHI_BACKEND=software".to_owned());
    }

    let process = ProcessBuilder::default()
        .terminal(false)
        .user(
            UserBuilder::default()
                .uid(layout.uid)
                .gid(layout.gid)
                .build()
                .context("build OCI process user")?,
        )
        .args(manifest.entrypoint.clone())
        .cwd(PathBuf::from("/app"))
        .env(env)
        .no_new_privileges(true)
        .capabilities(capabilities)
        .build()
        .context("build OCI Process config")?;

    let root = RootBuilder::default()
        .path(layout.rootfs_dir.clone())
        .readonly(true)
        .build()
        .context("build OCI Root config")?;

    SpecBuilder::default()
        .version("1.0.2")
        .hostname(&manifest.app_id)
        .root(root)
        .mounts(mounts)
        .process(process)
        .linux(linux)
        .build()
        .context("build OCI Spec")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_manifest(with_gpu: bool) -> AppManifest {
        let mut caps = vec![json!({
            "capability": "ui.main",
            "reason": "Displays primary infotainment showcase surface."
        })];
        if with_gpu {
            caps.push(json!({
                "capability": "gpu.render",
                "reason": "Enables hardware Qt Quick scene rendering."
            }));
        }
        let val = json!({
            "manifest_version": 1,
            "app_id": "org.starship.test",
            "name": "Test App",
            "version": "1.0.0",
            "entrypoint": ["/app/bin/test-app"],
            "capabilities": caps,
            "resources": {
                "memory_max_mb": 256,
                "memory_high_mb": 192,
                "pids_max": 32,
                "cpu_weight_fg": 100,
                "cpu_weight_bg": 15,
                "gpu_resident_max_mb": 64
            }
        });
        AppManifest::parse_json(&serde_json::to_vec(&val).unwrap()).unwrap()
    }

    fn sample_layout(tmp: &Path) -> ContainerFsLayout {
        let usr = tmp.join("usr");
        let app = tmp.join("app");
        let data = tmp.join("data");
        let rootfs = tmp.join("rootfs");
        std::fs::create_dir_all(&usr).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&rootfs).unwrap();
        ContainerFsLayout {
            rootfs_dir: rootfs,
            runtime_usr_dir: usr,
            app_bundle_dir: app,
            data_dir: data,
            dri_render_nodes: vec![PathBuf::from("/dev/dri/renderD128")],
            uid: 10007,
            gid: 10007,
        }
    }

    #[test]
    fn spec_enforces_fail_closed_security_and_omits_gpu_without_grant() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = sample_manifest(false);
        let layout = sample_layout(tmp.path());
        let spec = build_oci_spec(&manifest, &layout, true).unwrap();

        let proc_cfg = spec.process().as_ref().unwrap();
        assert_eq!(proc_cfg.no_new_privileges(), Some(true));
        let caps = proc_cfg.capabilities().as_ref().unwrap();
        assert!(caps.bounding().as_ref().unwrap().is_empty());
        assert!(caps.effective().as_ref().unwrap().is_empty());
        assert!(caps.permitted().as_ref().unwrap().is_empty());
        assert!(caps.inheritable().as_ref().unwrap().is_empty());
        assert!(caps.ambient().as_ref().unwrap().is_empty());

        let env = proc_cfg.env().as_ref().unwrap();
        assert!(env.iter().any(|e| e == "WAYLAND_SOCKET=3"));
        assert!(env.iter().any(|e| e == "STARSHIP_BROKER_FD=4"));
        assert!(!env.iter().any(|e| e.starts_with("WAYLAND_DISPLAY=")));
        assert!(!env
            .iter()
            .any(|e| e.starts_with("STARSHIP_VEHICLE_LOCAL_SOCKET=")));

        let linux = spec.linux().as_ref().unwrap();
        assert!(linux.seccomp().is_some());
        let ns_types: Vec<_> = linux
            .namespaces()
            .as_ref()
            .unwrap()
            .iter()
            .map(|ns| ns.typ())
            .collect();
        for required in [
            LinuxNamespaceType::Mount,
            LinuxNamespaceType::Pid,
            LinuxNamespaceType::Ipc,
            LinuxNamespaceType::Uts,
            LinuxNamespaceType::Cgroup,
            LinuxNamespaceType::Network,
        ] {
            assert!(
                ns_types.contains(&required),
                "missing namespace {required:?}"
            );
        }

        let unified = linux
            .resources()
            .as_ref()
            .unwrap()
            .unified()
            .as_ref()
            .unwrap();
        assert_eq!(unified.get("cpu.weight").map(String::as_str), Some("100"));

        assert!(linux.devices().as_ref().unwrap().is_empty());
        let mounts = spec.mounts().as_ref().unwrap();
        assert!(!mounts
            .iter()
            .any(|m| m.destination().to_string_lossy().contains("/dev/dri")));
    }

    #[test]
    fn spec_includes_render_node_only_when_gpu_capability_granted() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = sample_manifest(true);
        let layout = sample_layout(tmp.path());
        let spec = build_oci_spec(&manifest, &layout, false).unwrap();

        let linux = spec.linux().as_ref().unwrap();
        let devices = linux.devices().as_ref().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].path(), &PathBuf::from("/dev/dri/renderD128"));
    }
}
