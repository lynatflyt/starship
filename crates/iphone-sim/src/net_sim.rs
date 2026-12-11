//! Real host-side internet / USB tether controller for `iphone-sim`.
//!
//! Gates actual kernel network connectivity for Starship Infotainment without
//! touching the developer's host Wi-Fi/Ethernet and with zero mocks in `starship-phoned`:
//!
//! 1. **Local Desktop (`make local-infotainment` / `make local-both`)**:
//!    Watches `<dir>/netns.pid` (written by `scripts/start-starship.sh` when running
//!    Infotainment inside `unshare --user --map-current-user --keep-caps --net`) and
//!    attaches/detaches `pasta` (from `passt`) or `slirp4netns` to inject/remove a real
//!    `tap0` interface + `0.0.0.0/0` default route inside Starship's private netns.
//!
//! 2. **QEMU Infotainment VM (`make infotainment` / `make both`)**:
//!    Watches `qemu-mon.sock` (default `.protostar/qemu/infotainment/qemu-mon.sock` or
//!    `$STARSHIP_QEMU_MON_SOCK`) and issues real QEMU HMP `set_link iphone_wan on|off`
//!    commands to toggle carrier + DHCP/routing on the guest's dedicated WAN NIC
//!    while leaving SSH (`net0`) and the Cluster link (`board0`) untouched.

use crate::{usbmux_sim::UsbmuxSimState, wire_log::WireLog};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    process::{Child, Command},
    sync::Notify,
    time,
};

pub const QEMU_WAN_DEVICE_ID: &str = "iphone_wan";
pub const LOCAL_TETHER_IFACE: &str = "tap0";

#[derive(Clone, Debug)]
pub struct NetSimState {
    pub internet_enabled: bool,
    pub local_tool: Option<String>,
    pub local_netns_pid: Option<u32>,
    pub local_active: bool,
    pub qemu_mon_sock: PathBuf,
    pub qemu_connected: bool,
    pub qemu_link_up: bool,
    pub last_error: Option<String>,
}

impl NetSimState {
    pub fn new(qemu_mon_sock: PathBuf) -> Self {
        Self {
            internet_enabled: true,
            local_tool: detect_local_netns_tool(),
            local_netns_pid: None,
            local_active: false,
            qemu_mon_sock,
            qemu_connected: false,
            qemu_link_up: false,
            last_error: None,
        }
    }

    /// Returns `(active, backend_label, detail)` for UI & CLI status reporting.
    pub fn status_summary(&self, plugged_in: bool) -> (bool, String, String) {
        let desired = plugged_in && self.internet_enabled;
        let has_local = self.local_netns_pid.is_some();
        let has_qemu = self.qemu_connected;

        let local_label = self
            .local_tool
            .as_deref()
            .map(|t| format!("Local netns ({t})"))
            .unwrap_or_else(|| "Local netns (no pasta/slirp4netns)".to_owned());

        let backend = match (has_local, has_qemu) {
            (true, true) => format!("{local_label} + QEMU ({QEMU_WAN_DEVICE_ID})"),
            (true, false) => local_label,
            (false, true) => format!("QEMU ({QEMU_WAN_DEVICE_ID})"),
            (false, false) => "No netns / QEMU target".to_owned(),
        };

        let active = self.local_active || (self.qemu_connected && self.qemu_link_up);

        let detail = if let Some(ref err) = self.last_error {
            err.clone()
        } else if !plugged_in {
            "iPhone unplugged — USB tether offline".to_owned()
        } else if !self.internet_enabled {
            "USB tether disabled (offline)".to_owned()
        } else if active {
            format!("Real WAN active via {backend}")
        } else if has_local && self.local_tool.is_none() {
            "Local netns detected, but install 'passt' (pasta) or 'slirp4netns'".to_owned()
        } else if desired && !has_local && !has_qemu {
            if self.local_tool.is_some() {
                "Waiting for `make local-infotainment` netns or `make infotainment` QEMU".to_owned()
            } else {
                "Install 'passt' (pasta) for local toggle, or run `make infotainment` for QEMU"
                    .to_owned()
            }
        } else {
            "Reconciling network state…".to_owned()
        };

        (active, backend, detail)
    }
}

pub fn default_qemu_mon_sock() -> PathBuf {
    if let Some(p) = env::var_os("STARSHIP_QEMU_MON_SOCK").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    let root = env::var_os("STARSHIP_QEMU_ROOT")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".protostar/qemu"));
    let path = root.join("infotainment/qemu-mon.sock");
    if path.is_absolute() {
        path
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

pub fn detect_local_netns_tool() -> Option<String> {
    for tool in ["pasta", "slirp4netns"] {
        if find_in_path(tool).is_some() {
            return Some(tool.to_owned());
        }
    }
    None
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn read_live_netns_pid(pid_file: &Path) -> Option<u32> {
    let text = fs::read_to_string(pid_file).ok()?;
    let pid: u32 = text.trim().parse().ok()?;
    if Path::new(&format!("/proc/{pid}")).is_dir() {
        Some(pid)
    } else {
        None
    }
}

fn spawn_local_bridge(tool: &str, pid: u32) -> std::io::Result<Child> {
    let mut cmd = Command::new(tool);
    if tool == "pasta" {
        cmd.args([
            "--foreground",
            "--config-net",
            "--ns-ifname",
            LOCAL_TETHER_IFACE,
            "--quiet",
            &pid.to_string(),
        ]);
    } else {
        cmd.args([
            "--configure",
            "--mtu=65520",
            &pid.to_string(),
            LOCAL_TETHER_IFACE,
        ]);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
}

pub async fn send_qemu_set_link(
    sock_path: &Path,
    device_id: &str,
    up: bool,
) -> Result<String, String> {
    let mut stream = time::timeout(Duration::from_millis(500), UnixStream::connect(sock_path))
        .await
        .map_err(|_| format!("QEMU monitor connect timed out ({})", sock_path.display()))?
        .map_err(|e| format!("QEMU monitor connect failed ({}): {e}", sock_path.display()))?;

    // Drain initial QEMU HMP banner if present.
    let mut banner = [0u8; 512];
    let _ = time::timeout(Duration::from_millis(120), stream.read(&mut banner)).await;

    let cmd = format!("set_link {device_id} {}\n", if up { "on" } else { "off" });
    stream
        .write_all(cmd.as_bytes())
        .await
        .map_err(|e| format!("QEMU monitor write failed: {e}"))?;

    let mut resp_buf = [0u8; 1024];
    let resp = match time::timeout(Duration::from_millis(250), stream.read(&mut resp_buf)).await {
        Ok(Ok(n)) if n > 0 => String::from_utf8_lossy(&resp_buf[..n]).trim().to_owned(),
        _ => String::new(),
    };

    if resp.contains("not found") || resp.contains("Error") || resp.contains("unknown") {
        return Err(format!("QEMU HMP rejected `{}`: {resp}", cmd.trim()));
    }
    Ok(resp)
}

struct ManagedChild {
    pid: u32,
    tool: String,
    child: Child,
}

impl ManagedChild {
    async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

pub async fn run(
    sim_dir: PathBuf,
    usb_state: Arc<Mutex<UsbmuxSimState>>,
    net_state: Arc<Mutex<NetSimState>>,
    notify: Arc<Notify>,
    wire_log: WireLog,
) -> anyhow::Result<()> {
    let netns_pid_file = sim_dir.join("netns.pid");
    let mut active_bridge: Option<ManagedChild> = None;
    let mut last_qemu_applied: Option<bool> = None;
    let mut qemu_error_latched = false;

    let mut ticker = time::interval(Duration::from_millis(500));
    ticker.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = notify.notified() => {
                qemu_error_latched = false;
            }
        }

        let plugged_in = usb_state.lock().unwrap().plugged_in;
        let (internet_enabled, qemu_mon_sock) = {
            let mut n = net_state.lock().unwrap();
            if n.local_tool.is_none() {
                n.local_tool = detect_local_netns_tool();
            }
            (n.internet_enabled, n.qemu_mon_sock.clone())
        };
        let desired_on = plugged_in && internet_enabled;

        // ---------------- 1) Local unprivileged netns backend ----------------
        let live_pid = read_live_netns_pid(&netns_pid_file);

        // Reap bridge if it exited unexpectedly.
        if let Some(ref mut br) = active_bridge {
            if let Ok(Some(_)) = br.child.try_wait() {
                active_bridge = None;
                wire_log.push(
                    "NET",
                    "SIM -> CAR",
                    "Local netns tether bridge exited",
                    "pasta/slirp4netns process exited (Infotainment netns closed)",
                    0,
                );
            }
        }

        // Stop bridge if tether is off or target PID changed/vanished.
        let need_stop = match (&active_bridge, live_pid, desired_on) {
            (Some(_), _, false) => true,
            (Some(br), Some(p), true) => br.pid != p,
            (Some(_), None, _) => true,
            (None, _, _) => false,
        };
        if need_stop {
            if let Some(br) = active_bridge.take() {
                let summary = format!(
                    "Local netns tether DOWN ({} stopped, {LOCAL_TETHER_IFACE} removed)",
                    br.tool
                );
                let payload = format!("target_pid={} iface={LOCAL_TETHER_IFACE}", br.pid);
                br.stop().await;
                wire_log.push("NET", "SIM -> CAR", summary, payload, 0);
            }
        }

        // Start bridge if tether is on and a live netns PID is present.
        let mut local_err: Option<String> = None;
        if desired_on && active_bridge.is_none() {
            if let Some(pid) = live_pid {
                let tool = net_state.lock().unwrap().local_tool.clone();
                if let Some(tool_name) = tool {
                    match spawn_local_bridge(&tool_name, pid) {
                        Ok(child) => {
                            let summary = format!(
                                "Local netns tether UP ({tool_name} -> pid {pid}, {LOCAL_TETHER_IFACE})"
                            );
                            let payload = format!(
                                "tool={tool_name}\ntarget_pid={pid}\niface={LOCAL_TETHER_IFACE}\nroute=0.0.0.0/0"
                            );
                            wire_log.push("NET", "SIM -> CAR", summary, payload, 0);
                            active_bridge = Some(ManagedChild {
                                pid,
                                tool: tool_name,
                                child,
                            });
                        }
                        Err(err) => {
                            local_err = Some(format!("Failed to start {tool_name}: {err}"));
                        }
                    }
                }
            }
        }

        // ---------------- 2) QEMU monitor backend (iphone_wan) ----------------
        let mut qemu_connected = false;
        let mut qemu_link_up = last_qemu_applied.unwrap_or(false);
        let mut qemu_err: Option<String> = None;

        if qemu_mon_sock.exists() {
            if last_qemu_applied != Some(desired_on) && !qemu_error_latched {
                let cmd_text = format!(
                    "set_link {QEMU_WAN_DEVICE_ID} {}",
                    if desired_on { "on" } else { "off" }
                );
                match send_qemu_set_link(&qemu_mon_sock, QEMU_WAN_DEVICE_ID, desired_on).await {
                    Ok(resp) => {
                        qemu_connected = true;
                        qemu_link_up = desired_on;
                        last_qemu_applied = Some(desired_on);
                        let payload = if resp.is_empty() {
                            format!("> {cmd_text}\n(ok)")
                        } else {
                            format!("> {cmd_text}\n{resp}")
                        };
                        wire_log.push(
                            "NET",
                            "SIM -> CAR",
                            format!("QEMU HMP: {cmd_text}"),
                            payload,
                            cmd_text.len(),
                        );
                    }
                    Err(err) => {
                        qemu_err = Some(err.clone());
                        qemu_error_latched = true;
                        wire_log.push(
                            "NET",
                            "SIM -> CAR",
                            format!("QEMU HMP error ({QEMU_WAN_DEVICE_ID})"),
                            err,
                            0,
                        );
                    }
                }
            } else if last_qemu_applied.is_some() {
                qemu_connected = true;
            }
        } else {
            last_qemu_applied = None;
            qemu_error_latched = false;
        }

        {
            let mut n = net_state.lock().unwrap();
            n.local_netns_pid = live_pid;
            n.local_active = active_bridge.is_some();
            n.qemu_connected = qemu_connected;
            n.qemu_link_up = qemu_link_up;
            n.last_error = local_err.or(qemu_err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn qemu_hmp_set_link_roundtrip() {
        let sock = std::env::temp_dir().join(format!(
            "starship-qemu-mon-test-{}.sock",
            std::process::id()
        ));
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                stream.write_all(b"QEMU 9.0.0 monitor\r\n(qemu) ").await.unwrap();
                let mut buf = [0u8; 128];
                let n = stream.read(&mut buf).await.unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).trim().to_owned());
                stream.write_all(b"(qemu) ").await.unwrap();
            }
            seen
        });

        send_qemu_set_link(&sock, QEMU_WAN_DEVICE_ID, false)
            .await
            .unwrap();
        send_qemu_set_link(&sock, QEMU_WAN_DEVICE_ID, true)
            .await
            .unwrap();

        let cmds = server.await.unwrap();
        assert_eq!(cmds, vec!["set_link iphone_wan off", "set_link iphone_wan on"]);
        let _ = fs::remove_file(&sock);
    }
}
