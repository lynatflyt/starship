use super::app_sandbox::AppSandboxModule;
use serde::{Deserialize, Serialize};
use starship_protocol::{
    protostar::{Reading, WriteMode},
    vehicle_ipc::{checked_length, decode, encode, Action, Request, Response, State, LOCAL_SOCKET},
    vehicle_signals::{ChassisSignal, EngineSignal, SecuritySignal, VehicleSignal, VehicleValue},
};
use std::{
    env,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const FEED_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Serialize)]
pub struct SignalRow {
    pub name: &'static str,
    pub label: &'static str,
    pub value: String,
    pub state: &'static str,
    pub tone: &'static str,
}

#[derive(Clone, Serialize)]
pub struct VehicleDataSnapshot {
    pub socket_path: String,
    pub status_label: String,
    pub status_tone: String,
    pub adapter_summary: String,
    pub cluster_connected: bool,
    pub adapter_connected: bool,
    pub source_ready: bool,
    pub subscribing: bool,
    pub heartbeats: u64,
    pub last_latency: String,
    pub last_command: String,
    pub raw_json: String,
    pub signals: Vec<SignalRow>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum VehicleCommand {
    GetState,
    ToggleSubscribe,
    SendCommand { tenths_celsius: i16 },
}

struct StateInner {
    socket_path: PathBuf,
    status_label: String,
    status_tone: String,
    adapter_summary: String,
    cluster_connected: bool,
    adapter_connected: bool,
    source_ready: bool,
    subscribing: bool,
    subscribe_gen: u64,
    heartbeats: u64,
    last_latency: String,
    last_command: String,
    raw_json: String,
    next_cmd_id: u64,
    showing_command_result: bool,
    signals: Vec<SignalRow>,
}

pub struct VehicleDataModule {
    sandbox: Arc<AppSandboxModule>,
    inner: Mutex<StateInner>,
}

impl VehicleDataModule {
    pub fn new(sandbox: Arc<AppSandboxModule>) -> Arc<Self> {
        let socket_path = resolve_vehicle_display(&sandbox);
        Arc::new(Self {
            sandbox,
            inner: Mutex::new(StateInner {
                socket_path,
                status_label: "On Request".to_owned(),
                status_tone: "info".to_owned(),
                adapter_summary: "Click 'Request State (GetState)' to query".to_owned(),
                cluster_connected: false,
                adapter_connected: false,
                source_ready: false,
                subscribing: false,
                subscribe_gen: 0,
                heartbeats: 0,
                last_latency: "—".to_owned(),
                last_command: "None sent".to_owned(),
                raw_json: "Click 'Request State (GetState)' to query vehicle IPC on demand.\n\nNote: Access depends on app manifest capabilities and starship-vehicled policy."
                    .to_owned(),
                next_cmd_id: 1,
                showing_command_result: false,
                signals: project_signal_rows(None),
            }),
        })
    }

    pub fn snapshot(&self) -> VehicleDataSnapshot {
        let guard = self.inner.lock().expect("vehicle data mutex");
        VehicleDataSnapshot {
            socket_path: guard.socket_path.display().to_string(),
            status_label: guard.status_label.clone(),
            status_tone: guard.status_tone.clone(),
            adapter_summary: guard.adapter_summary.clone(),
            cluster_connected: guard.cluster_connected,
            adapter_connected: guard.adapter_connected,
            source_ready: guard.source_ready,
            subscribing: guard.subscribing,
            heartbeats: guard.heartbeats,
            last_latency: guard.last_latency.clone(),
            last_command: guard.last_command.clone(),
            raw_json: guard.raw_json.clone(),
            signals: guard.signals.clone(),
        }
    }

    pub fn handle_command(self: &Arc<Self>, cmd: VehicleCommand) -> Result<(), String> {
        match cmd {
            VehicleCommand::GetState => self.request_get_state(),
            VehicleCommand::ToggleSubscribe => self.toggle_subscribe(),
            VehicleCommand::SendCommand { tenths_celsius } => self.send_command(tenths_celsius),
        }
    }

    fn request_get_state(&self) -> Result<(), String> {
        let socket_path = resolve_vehicle_display(&self.sandbox);
        let started = Instant::now();
        let result = query_once(&self.sandbox, &socket_path, &Request::GetState);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

        let mut guard = self.inner.lock().expect("vehicle data mutex");
        guard.socket_path = socket_path;
        guard.last_latency = format!("{elapsed_ms:.2} ms");
        guard.showing_command_result = false;

        match result {
            Ok(Response::State { state }) => {
                apply_state(&mut guard, &state);
                guard.raw_json =
                    serde_json::to_string_pretty(&state).unwrap_or_else(|_| "{}".to_owned());
            }
            Ok(Response::Denied) => {
                guard.status_label = "Policy Denied".to_owned();
                guard.status_tone = "err".to_owned();
                guard.adapter_summary = "Read access denied by vehicle policy".to_owned();
                guard.signals = project_signal_rows(None);
                guard.raw_json = "{\"kind\": \"denied\"}".to_owned();
            }
            Ok(other) => {
                guard.status_label = "Unexpected Reply".to_owned();
                guard.status_tone = "warn".to_owned();
                guard.raw_json = format!("{other:?}");
            }
            Err(err) => {
                let (label, detail) = classify_io_error(&err);
                guard.status_label = label.to_owned();
                guard.status_tone = "err".to_owned();
                guard.cluster_connected = false;
                guard.adapter_connected = false;
                guard.source_ready = false;
                guard.adapter_summary = detail.clone();
                guard.signals = project_signal_rows(None);
                guard.raw_json = format!("Error: {detail}\n\nIO error: {err}");
            }
        }
        Ok(())
    }

    pub fn refresh_passive(&self) {
        {
            let guard = self.inner.lock().expect("vehicle data mutex");
            if guard.subscribing {
                return;
            }
        }
        let socket_path = resolve_vehicle_display(&self.sandbox);
        let started = Instant::now();
        let result = query_once(&self.sandbox, &socket_path, &Request::GetState);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

        let mut guard = self.inner.lock().expect("vehicle data mutex");
        if guard.subscribing {
            return;
        }
        guard.socket_path = socket_path;
        match result {
            Ok(Response::State { state }) => {
                apply_state(&mut guard, &state);
                if guard.last_latency == "—" {
                    guard.last_latency = format!("{elapsed_ms:.2} ms");
                }
                if !guard.showing_command_result {
                    guard.raw_json =
                        serde_json::to_string_pretty(&state).unwrap_or_else(|_| "{}".to_owned());
                }
            }
            Ok(Response::Denied) => {
                guard.status_label = "Policy Denied".to_owned();
                guard.status_tone = "err".to_owned();
                guard.cluster_connected = false;
                guard.adapter_connected = false;
                guard.source_ready = false;
                guard.adapter_summary = "Read access denied by vehicle policy".to_owned();
                guard.signals = project_signal_rows(None);
            }
            Ok(_) => {}
            Err(err) => {
                let (label, detail) = classify_io_error(&err);
                guard.status_label = label.to_owned();
                guard.status_tone = "err".to_owned();
                guard.cluster_connected = false;
                guard.adapter_connected = false;
                guard.source_ready = false;
                guard.adapter_summary = detail;
                guard.signals = project_signal_rows(None);
            }
        }
    }

    fn toggle_subscribe(self: &Arc<Self>) -> Result<(), String> {
        let (should_start, gen, socket_path) = {
            let mut guard = self.inner.lock().expect("vehicle data mutex");
            guard.socket_path = resolve_vehicle_display(&self.sandbox);
            guard.subscribe_gen += 1;
            if guard.subscribing {
                guard.subscribing = false;
                guard.status_label = "Paused".to_owned();
                guard.status_tone = "muted".to_owned();
                return Ok(());
            }
            guard.subscribing = true;
            guard.heartbeats = 0;
            guard.status_label = "Subscribing...".to_owned();
            guard.status_tone = "pending".to_owned();
            (true, guard.subscribe_gen, guard.socket_path.clone())
        };

        if should_start {
            let module = Arc::clone(self);
            thread::spawn(move || module.run_subscription(gen, socket_path));
        }
        Ok(())
    }

    fn run_subscription(self: Arc<Self>, gen: u64, socket_path: PathBuf) {
        let mut stream = match open_vehicle_stream(&self.sandbox, &socket_path) {
            Ok(s) => s,
            Err(err) => {
                let mut guard = self.inner.lock().expect("vehicle data mutex");
                if guard.subscribe_gen == gen {
                    guard.subscribing = false;
                    let (label, detail) = classify_io_error(&err);
                    guard.status_label = label.to_owned();
                    guard.status_tone = "err".to_owned();
                    guard.raw_json = format!("Subscribe failed: {detail}\n\n{err}");
                }
                return;
            }
        };
        let _ = stream.set_read_timeout(Some(FEED_TIMEOUT));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));

        if let Err(err) = encode(&Request::Subscribe).and_then(|w| stream.write_all(&w)) {
            let mut guard = self.inner.lock().expect("vehicle data mutex");
            if guard.subscribe_gen == gen {
                guard.subscribing = false;
                guard.status_label = "Write Error".to_owned();
                guard.status_tone = "err".to_owned();
                guard.raw_json = format!("Subscribe send failed: {err}");
            }
            return;
        }

        let mut received_any = false;
        loop {
            {
                let guard = self.inner.lock().expect("vehicle data mutex");
                if guard.subscribe_gen != gen || !guard.subscribing {
                    return;
                }
            }
            match read_response(&mut stream) {
                Ok(Response::State { state }) => {
                    received_any = true;
                    let mut guard = self.inner.lock().expect("vehicle data mutex");
                    if guard.subscribe_gen != gen || !guard.subscribing {
                        return;
                    }
                    apply_state(&mut guard, &state);
                    guard.showing_command_result = false;
                    guard.raw_json =
                        serde_json::to_string_pretty(&state).unwrap_or_else(|_| "{}".to_owned());
                }
                Ok(Response::Heartbeat) => {
                    received_any = true;
                    let mut guard = self.inner.lock().expect("vehicle data mutex");
                    if guard.subscribe_gen != gen || !guard.subscribing {
                        return;
                    }
                    guard.heartbeats += 1;
                }
                Ok(Response::Denied) => {
                    let mut guard = self.inner.lock().expect("vehicle data mutex");
                    if guard.subscribe_gen == gen {
                        guard.subscribing = false;
                        guard.status_label = "Policy Denied".to_owned();
                        guard.status_tone = "err".to_owned();
                        guard.raw_json = "{\"kind\": \"denied\"}".to_owned();
                    }
                    return;
                }
                Ok(other) => {
                    let mut guard = self.inner.lock().expect("vehicle data mutex");
                    if guard.subscribe_gen == gen {
                        guard.subscribing = false;
                        guard.status_label = "Stream Error".to_owned();
                        guard.status_tone = "err".to_owned();
                        guard.raw_json = format!("Unexpected response: {other:?}");
                    }
                    return;
                }
                Err(err) => {
                    let mut guard = self.inner.lock().expect("vehicle data mutex");
                    if guard.subscribe_gen == gen && guard.subscribing {
                        guard.subscribing = false;
                        let (label, tone, detail) = if received_any
                            && matches!(
                                err.kind(),
                                io::ErrorKind::UnexpectedEof
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::BrokenPipe
                            ) {
                            (
                                "Feed Closed",
                                "warn",
                                "vehicled closed active stream (daemon restarted or stopped)"
                                    .to_owned(),
                            )
                        } else {
                            let (label, detail) = classify_io_error(&err);
                            (label, "err", detail)
                        };
                        guard.status_label = label.to_owned();
                        guard.status_tone = tone.to_owned();
                        guard.raw_json = format!("Subscription ended: {detail}\n\n{err}");
                    }
                    return;
                }
            }
        }
    }

    fn send_command(&self, tenths_celsius: i16) -> Result<(), String> {
        let (socket_path, cmd_id) = {
            let mut guard = self.inner.lock().expect("vehicle data mutex");
            guard.socket_path = resolve_vehicle_display(&self.sandbox);
            let id = guard.next_cmd_id;
            guard.next_cmd_id += 1;
            (guard.socket_path.clone(), id)
        };

        let req = Request::Command {
            id: cmd_id,
            action: Action::SetCabinTemperature { tenths_celsius },
        };
        let started = Instant::now();
        let result = query_once(&self.sandbox, &socket_path, &req);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

        let mut guard = self.inner.lock().expect("vehicle data mutex");
        guard.last_latency = format!("{elapsed_ms:.2} ms");
        guard.showing_command_result = true;

        match result {
            Ok(Response::CommandResult { id, status }) => {
                let deg = tenths_celsius as f64 / 10.0;
                guard.last_command = format!("#{id} SetCabinTemperature({deg:.1}°C) -> {status:?}");
                guard.raw_json =
                    serde_json::to_string_pretty(&Response::CommandResult { id, status })
                        .unwrap_or_default();
            }
            Ok(Response::Denied) => {
                guard.last_command = format!("#{cmd_id} -> Denied");
                guard.raw_json = "{\"kind\": \"denied\"}".to_owned();
            }
            Ok(other) => {
                guard.last_command = format!("#{cmd_id} -> Unexpected {other:?}");
            }
            Err(err) => {
                let (_, detail) = classify_io_error(&err);
                guard.last_command = format!("#{cmd_id} failed: {detail}");
                guard.raw_json = format!("Command error: {detail}\n\n{err}");
            }
        }
        Ok(())
    }
}

fn resolve_vehicle_display(sandbox: &AppSandboxModule) -> PathBuf {
    if sandbox.is_broker_active() {
        return PathBuf::from("broker://vehicle (STARSHIP_BROKER_FD)");
    }
    resolve_vehicle_socket()
}

fn resolve_vehicle_socket() -> PathBuf {
    if let Some(path) = env::var_os("STARSHIP_VEHICLE_LOCAL_SOCKET") {
        return PathBuf::from(path);
    }
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        let local = PathBuf::from(runtime).join(LOCAL_SOCKET);
        if local.exists() {
            return local;
        }
    }
    for candidate in [
        "/run/starship-vehicle/vehicle.sock",
        "/run/starship/vehicle/vehicle.sock",
    ] {
        let path = PathBuf::from(candidate);
        if path.exists() {
            return path;
        }
    }
    PathBuf::from("/run/starship-vehicle/vehicle.sock")
}

fn open_vehicle_stream(sandbox: &AppSandboxModule, path: &PathBuf) -> io::Result<UnixStream> {
    if sandbox.is_broker_active() {
        sandbox.request_vehicle_stream()
    } else {
        UnixStream::connect(path)
    }
}

fn query_once(sandbox: &AppSandboxModule, path: &PathBuf, req: &Request) -> io::Result<Response> {
    let mut stream = open_vehicle_stream(sandbox, path)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.write_all(&encode(req)?)?;
    read_response(&mut stream)
}

fn read_response(stream: &mut UnixStream) -> io::Result<Response> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = checked_length(u32::from_be_bytes(len_buf))?;
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload)?;
    decode(&payload)
}

fn apply_state(guard: &mut StateInner, state: &State) {
    guard.cluster_connected = state.cluster_connected;
    guard.adapter_connected = state.adapter_connected;
    guard.source_ready = state.source_ready;

    if !state.cluster_connected {
        guard.status_label = "Cluster Down".to_owned();
        guard.status_tone = "warn".to_owned();
    } else if !state.adapter_connected {
        guard.status_label = "No Adapter".to_owned();
        guard.status_tone = "warn".to_owned();
    } else if state.source_ready {
        guard.status_label = "Source Ready".to_owned();
        guard.status_tone = "ok".to_owned();
    } else {
        guard.status_label = "Source Off".to_owned();
        guard.status_tone = "warn".to_owned();
    }

    guard.adapter_summary = if let Some(details) = &state.adapter {
        let mode = match details.write_mode {
            WriteMode::ListenOnly => "Listen-only",
            WriteMode::Enabled => "Write-enabled",
        };
        format!(
            "{} (ProtoStar {} · {} · {mode})",
            details.adapter.name, details.protocol_version, details.adapter.profile
        )
    } else if state.adapter_connected {
        "Adapter connected (details local to cluster)".to_owned()
    } else if state.cluster_connected {
        "Cluster connected · Adapter disconnected".to_owned()
    } else {
        "Cluster feed disconnected".to_owned()
    };

    guard.signals = project_signal_rows(Some(state));
}

fn project_signal_rows(state: Option<&State>) -> Vec<SignalRow> {
    VehicleSignal::ALL
        .iter()
        .map(|&signal| {
            let name = signal.name();
            let label = match signal {
                VehicleSignal::Chassis(ChassisSignal::Speed) => "Vehicle Speed",
                VehicleSignal::Engine(EngineSignal::Rpm) => "Engine RPM",
                VehicleSignal::Security(SecuritySignal::DriverDoorAjar) => "Driver Door",
                VehicleSignal::Security(SecuritySignal::DriverDoorLocked) => "Driver Lock",
            };
            let Some(st) = state else {
                return SignalRow {
                    name,
                    label,
                    value: "—".to_owned(),
                    state: "UNQUERIED",
                    tone: "muted",
                };
            };
            match st.signals.get(name) {
                None => SignalRow {
                    name,
                    label,
                    value: "—".to_owned(),
                    state: "OMITTED",
                    tone: "err",
                },
                Some(None) => SignalRow {
                    name,
                    label,
                    value: "No reading".to_owned(),
                    state: "NULL",
                    tone: "muted",
                },
                Some(Some(Reading::Stale)) => SignalRow {
                    name,
                    label,
                    value: "Stale".to_owned(),
                    state: "STALE",
                    tone: "warn",
                },
                Some(Some(Reading::Current(raw))) => {
                    let formatted = match signal.parse_value(raw) {
                        Some(VehicleValue::SpeedKmh(v)) => format!("{v:.2} km/h"),
                        Some(VehicleValue::EngineRpm(v)) => format!("{v} rpm"),
                        Some(VehicleValue::DriverDoorAjar(true)) => "Open".to_owned(),
                        Some(VehicleValue::DriverDoorAjar(false)) => "Closed".to_owned(),
                        Some(VehicleValue::DriverDoorLocked(true)) => "Locked".to_owned(),
                        Some(VehicleValue::DriverDoorLocked(false)) => "Unlocked".to_owned(),
                        None => "Invalid".to_owned(),
                    };
                    SignalRow {
                        name,
                        label,
                        value: formatted,
                        state: "CURRENT",
                        tone: "ok",
                    }
                }
            }
        })
        .collect()
}

fn classify_io_error(err: &io::Error) -> (&'static str, String) {
    match err.kind() {
        io::ErrorKind::PermissionDenied => (
            "Denied",
            "Broker/filesystem permission denied (check manifest capability or UID policy)"
                .to_owned(),
        ),
        io::ErrorKind::NotFound => (
            "No Socket",
            "vehicle.sock not found (vehicled not running or path not configured)".to_owned(),
        ),
        io::ErrorKind::ConnectionRefused => (
            "Refused",
            "Connection refused (vehicled not listening)".to_owned(),
        ),
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::BrokenPipe => (
            "Policy Closed",
            "vehicled closed connection (no policy grant for this UID)".to_owned(),
        ),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => (
            "Timed Out",
            "Timed out waiting for vehicle response".to_owned(),
        ),
        _ => ("IO Error", err.to_string()),
    }
}
