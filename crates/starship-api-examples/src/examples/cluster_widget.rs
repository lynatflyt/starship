use super::app_sandbox::AppSandboxModule;
use serde::{Deserialize, Serialize};
use starship_protocol::widget_ipc::{
    checked_board_frame_length, decode_control, encode_board_frame, encode_card_frame,
    encode_control, encode_pixel_frame, BoardFrameKind, CardPayload, DenyReason, DropReason,
    FrameFormat, FramePayload, HostEvent, HostRequest, SlotGeometry, WidgetPayloadMode,
    MAX_FRAME_FPS, MAX_FRAME_HEIGHT, MAX_FRAME_WIDTH, WIDGET_BOARD_SOCKET, WIDGET_HOST_SOCKET,
};
use std::{
    collections::VecDeque,
    env,
    ffi::c_int,
    fs,
    io::{self, Read, Write},
    os::unix::{fs::FileTypeExt, net::UnixStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

extern "C" {
    fn examples_encode_jpeg_rgba(
        rgba: *const u8,
        width: u32,
        height: u32,
        quality: c_int,
        out_buf: *mut *mut u8,
        out_len: *mut usize,
    ) -> bool;
    fn examples_free_bytes(ptr: *mut u8);
}

const WIDGET_ID: &str = "org.starship.examples.dash_widget";
const MAX_EVENTS: usize = 40;
const DEFAULT_JPEG_QUALITY: c_int = 82;
const DEFAULT_TARGET_FPS: u8 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameScene {
    Radar,
    FpsSweep,
    Horizon,
    ColorWave,
}

impl FrameScene {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "radar" => Some(Self::Radar),
            "fps_sweep" => Some(Self::FpsSweep),
            "horizon" => Some(Self::Horizon),
            "color_wave" => Some(Self::ColorWave),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Radar => "radar",
            Self::FpsSweep => "fps_sweep",
            Self::Horizon => "horizon",
            Self::ColorWave => "color_wave",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccentPalette {
    Cyan,
    Emerald,
    Amber,
    Rose,
}

impl AccentPalette {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "cyan" => Some(Self::Cyan),
            "emerald" => Some(Self::Emerald),
            "amber" => Some(Self::Amber),
            "rose" => Some(Self::Rose),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Cyan => "cyan",
            Self::Emerald => "emerald",
            Self::Amber => "amber",
            Self::Rose => "rose",
        }
    }

    fn primary_rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Cyan => (56, 189, 248),
            Self::Emerald => (52, 211, 153),
            Self::Amber => (251, 191, 36),
            Self::Rose => (251, 113, 133),
        }
    }

    fn secondary_rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Cyan => (14, 116, 144),
            Self::Emerald => (6, 95, 70),
            Self::Amber => (146, 64, 14),
            Self::Rose => (159, 18, 57),
        }
    }
}

#[derive(Clone, Serialize)]
pub struct ClusterWidgetSnapshot {
    pub host_socket: String,
    pub host_socket_ready: bool,
    pub board_socket_present: bool,
    pub mode_label: String,
    pub active: bool,
    pub phase: String,
    pub phase_tone: String,
    pub session_id: Option<u64>,
    pub presented: bool,
    pub heartbeat_enabled: bool,
    pub auto_stream: bool,
    pub heartbeat_seq: u64,
    pub cards_sent: u64,
    pub frames_sent: u64,
    pub frames_acked: u64,
    pub frames_dropped_backpressure: u64,
    pub viewport_label: String,
    pub stream_scene: String,
    pub stream_accent: String,
    pub stream_target_fps: u8,
    pub stream_jpeg_quality: u8,
    pub measured_fps: f64,
    pub last_frame_kib: f64,
    pub events: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WidgetCommand {
    /// Open a Mode A (`StructuredCard`) session (kept as `spawn` for UI compatibility).
    Spawn,
    /// Open a Mode B (`FrameStream`, 320x240 RGBA8888, 15 FPS cap) session.
    SpawnFrameStream,
    Close,
    Heartbeat,
    SetHeartbeatEnabled {
        enabled: bool,
    },
    SetAutoStream {
        enabled: bool,
    },
    SendTurnByTurn {
        instruction: String,
        distance_meters: u32,
        street_name: String,
        maneuver: String,
    },
    SendNowPlaying {
        title: String,
        artist: String,
        album: String,
        progress_ms: u64,
        duration_ms: u64,
        playing: bool,
    },
    SendStatusCard {
        title: String,
        subtitle: String,
        badge: String,
        items: Vec<(String, String)>,
    },
    SendSampleFrame,
    ConfigureStream {
        scene: Option<String>,
        accent: Option<String>,
        target_fps: Option<u8>,
        jpeg_quality: Option<u8>,
    },
    ClearLog,
}

struct ActiveSession {
    host_writer: Arc<Mutex<UnixStream>>,
    session_id: u64,
    mode: WidgetPayloadMode,
    geometry: SlotGeometry,
    credit_window: u16,
    in_flight_frames: u16,
    next_frame_seq: u64,
}

struct StateInner {
    generation: u64,
    host_socket: PathBuf,
    host_socket_ready: bool,
    board_socket_present: bool,
    mode_label: String,
    active: bool,
    phase: String,
    phase_tone: String,
    session_id: Option<u64>,
    presented: bool,
    heartbeat_enabled: bool,
    auto_stream: bool,
    heartbeat_seq: u64,
    cards_sent: u64,
    frames_sent: u64,
    frames_acked: u64,
    frames_dropped_backpressure: u64,
    viewport_label: String,
    stream_scene: FrameScene,
    stream_accent: AccentPalette,
    stream_target_fps: u8,
    stream_jpeg_quality: u8,
    last_frame_kib: f64,
    ack_timestamps: VecDeque<Instant>,
    events: VecDeque<String>,
    session: Option<ActiveSession>,
    last_card: CardPayload,
    frame_tick: u32,
}

impl StateInner {
    fn push_event(&mut self, msg: impl Into<String>) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_back();
        }
        self.events.push_front(msg.into());
    }
}

pub struct ClusterWidgetModule {
    sandbox: Arc<AppSandboxModule>,
    inner: Mutex<StateInner>,
}

impl ClusterWidgetModule {
    pub fn new(sandbox: Arc<AppSandboxModule>) -> Arc<Self> {
        let (host_socket, host_socket_ready, board_socket_present) = if sandbox.is_broker_active() {
            (
                PathBuf::from("broker://cluster_widget (STARSHIP_BROKER_FD)"),
                true,
                false,
            )
        } else {
            let hs = resolve_host_socket();
            let ready = is_socket_path(&hs);
            let board = resolve_board_socket().is_some_and(|p| p.exists());
            (hs, ready, board)
        };

        let mut events = VecDeque::new();
        events.push_front(format!(
            "Ready (zero-untrusted-code). Host socket: {}",
            host_socket.display()
        ));

        let module = Arc::new(Self {
            sandbox,
            inner: Mutex::new(StateInner {
                generation: 0,
                host_socket,
                host_socket_ready,
                board_socket_present,
                mode_label: "Idle".to_owned(),
                active: false,
                phase: "Idle".to_owned(),
                phase_tone: "muted".to_owned(),
                session_id: None,
                presented: false,
                heartbeat_enabled: true,
                auto_stream: false,
                heartbeat_seq: 0,
                cards_sent: 0,
                frames_sent: 0,
                frames_acked: 0,
                frames_dropped_backpressure: 0,
                viewport_label: "Pending cluster negotiation".to_owned(),
                stream_scene: FrameScene::FpsSweep,
                stream_accent: AccentPalette::Cyan,
                stream_target_fps: DEFAULT_TARGET_FPS,
                stream_jpeg_quality: DEFAULT_JPEG_QUALITY as u8,
                last_frame_kib: 0.0,
                ack_timestamps: VecDeque::with_capacity(64),
                events,
                session: None,
                last_card: CardPayload::TurnByTurn {
                    instruction: "Turn right onto Market St".to_owned(),
                    distance_meters: 250,
                    street_name: "Market St".to_owned(),
                    maneuver: "turn_right".to_owned(),
                },
                frame_tick: 0,
            }),
        });

        let worker = Arc::clone(&module);
        thread::spawn(move || worker.keepalive_loop());

        module
    }

    pub fn refresh_link_status(&self) {
        let (host_socket, host_socket_ready, board_socket_present) =
            if self.sandbox.is_broker_active() {
                (
                    PathBuf::from("broker://cluster_widget (STARSHIP_BROKER_FD)"),
                    true,
                    false,
                )
            } else {
                let hs = resolve_host_socket();
                let ready = is_socket_path(&hs);
                let board = resolve_board_socket().is_some_and(|p| p.exists());
                (hs, ready, board)
            };
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        guard.host_socket = host_socket;
        guard.host_socket_ready = host_socket_ready;
        guard.board_socket_present = board_socket_present;
    }

    pub fn snapshot(&self) -> ClusterWidgetSnapshot {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        let cutoff = Instant::now() - Duration::from_secs(1);
        while guard.ack_timestamps.front().is_some_and(|&ts| ts < cutoff) {
            guard.ack_timestamps.pop_front();
        }
        let measured_fps = if guard.active {
            guard.ack_timestamps.len() as f64
        } else {
            0.0
        };
        ClusterWidgetSnapshot {
            host_socket: guard.host_socket.display().to_string(),
            host_socket_ready: guard.host_socket_ready,
            board_socket_present: guard.board_socket_present,
            mode_label: guard.mode_label.clone(),
            active: guard.active,
            phase: guard.phase.clone(),
            phase_tone: guard.phase_tone.clone(),
            session_id: guard.session_id,
            presented: guard.presented,
            heartbeat_enabled: guard.heartbeat_enabled,
            auto_stream: guard.auto_stream,
            heartbeat_seq: guard.heartbeat_seq,
            cards_sent: guard.cards_sent,
            frames_sent: guard.frames_sent,
            frames_acked: guard.frames_acked,
            frames_dropped_backpressure: guard.frames_dropped_backpressure,
            viewport_label: guard.viewport_label.clone(),
            stream_scene: guard.stream_scene.as_str().to_owned(),
            stream_accent: guard.stream_accent.as_str().to_owned(),
            stream_target_fps: guard.stream_target_fps,
            stream_jpeg_quality: guard.stream_jpeg_quality,
            measured_fps,
            last_frame_kib: guard.last_frame_kib,
            events: guard.events.iter().cloned().collect(),
        }
    }

    pub fn handle_command(self: &Arc<Self>, cmd: WidgetCommand) -> Result<(), String> {
        match cmd {
            WidgetCommand::Spawn => self.open_session(WidgetPayloadMode::StructuredCard),
            WidgetCommand::SpawnFrameStream => self.open_session(WidgetPayloadMode::FrameStream {
                max_width: MAX_FRAME_WIDTH,
                max_height: MAX_FRAME_HEIGHT,
                format: FrameFormat::Jpeg,
                max_fps: MAX_FRAME_FPS,
            }),
            WidgetCommand::Close => {
                self.close_widget("Closed by infotainment app");
                Ok(())
            }
            WidgetCommand::Heartbeat => self.send_heartbeat(),
            WidgetCommand::SetHeartbeatEnabled { enabled } => {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                guard.heartbeat_enabled = enabled;
                guard.push_event(if enabled {
                    "Auto-heartbeat resumed (1.5s interval)".to_owned()
                } else {
                    "Auto-heartbeat PAUSED (cluster lease expires after 5s)".to_owned()
                });
                Ok(())
            }
            WidgetCommand::SetAutoStream { enabled } => {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                guard.auto_stream = enabled;
                guard.push_event(if enabled {
                    "Auto-stream enabled".to_owned()
                } else {
                    "Auto-stream stopped".to_owned()
                });
                Ok(())
            }
            WidgetCommand::SendTurnByTurn {
                instruction,
                distance_meters,
                street_name,
                maneuver,
            } => self.send_card(CardPayload::TurnByTurn {
                instruction,
                distance_meters,
                street_name,
                maneuver,
            }),
            WidgetCommand::SendNowPlaying {
                title,
                artist,
                album,
                progress_ms,
                duration_ms,
                playing,
            } => self.send_card(CardPayload::NowPlaying {
                title,
                artist,
                album,
                progress_ms,
                duration_ms,
                playing,
            }),
            WidgetCommand::SendStatusCard {
                title,
                subtitle,
                badge,
                items,
            } => self.send_card(CardPayload::StatusCard {
                title,
                subtitle,
                badge,
                items,
            }),
            WidgetCommand::SendSampleFrame => self.send_sample_frame(),
            WidgetCommand::ConfigureStream {
                scene,
                accent,
                target_fps,
                jpeg_quality,
            } => {
                let should_emit_now = {
                    let mut guard = self.inner.lock().expect("cluster widget mutex");
                    if let Some(s) = scene {
                        let parsed = FrameScene::from_str(&s)
                            .ok_or_else(|| format!("Unknown frame scene '{s}'"))?;
                        guard.stream_scene = parsed;
                    }
                    if let Some(a) = accent {
                        let parsed = AccentPalette::from_str(&a)
                            .ok_or_else(|| format!("Unknown stream accent '{a}'"))?;
                        guard.stream_accent = parsed;
                    }
                    if let Some(fps) = target_fps {
                        guard.stream_target_fps = fps.clamp(1, MAX_FRAME_FPS);
                    }
                    if let Some(q) = jpeg_quality {
                        guard.stream_jpeg_quality = q.clamp(35, 95);
                    }
                    let summary = format!(
                        "Stream config -> scene={}, accent={}, {}fps, Q{}",
                        guard.stream_scene.as_str(),
                        guard.stream_accent.as_str(),
                        guard.stream_target_fps,
                        guard.stream_jpeg_quality
                    );
                    guard.push_event(summary);
                    guard.active
                        && guard.session.as_ref().is_some_and(|s| {
                            matches!(s.mode, WidgetPayloadMode::FrameStream { .. })
                        })
                };
                if should_emit_now {
                    let _ = self.send_sample_frame();
                }
                Ok(())
            }
            WidgetCommand::ClearLog => {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                guard.events.clear();
                Ok(())
            }
        }
    }

    fn open_session(self: &Arc<Self>, mode: WidgetPayloadMode) -> Result<(), String> {
        let mode_label = match mode {
            WidgetPayloadMode::StructuredCard => "Mode A · Native Cards".to_owned(),
            WidgetPayloadMode::FrameStream {
                max_width,
                max_height,
                format,
                max_fps,
            } => format!(
                "Mode B · Frame Stream ({max_width}×{max_height} {} @{max_fps}fps)",
                format.as_str()
            ),
        };

        let (host_socket, generation) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            if let Some(prev) = guard.session.take() {
                if let Ok(mut wr) = prev.host_writer.lock() {
                    let _ = write_host_control(
                        &mut wr,
                        &HostRequest::CloseSession {
                            session_id: prev.session_id,
                        },
                    );
                }
            }
            guard.generation += 1;
            guard.host_socket = if self.sandbox.is_broker_active() {
                PathBuf::from("broker://cluster_widget (STARSHIP_BROKER_FD)")
            } else {
                resolve_host_socket()
            };
            guard.mode_label = mode_label.clone();
            guard.active = true;
            guard.phase = "Connecting".to_owned();
            guard.phase_tone = "pending".to_owned();
            guard.session_id = None;
            guard.presented = false;
            guard.heartbeat_seq = 0;
            guard.cards_sent = 0;
            guard.frames_sent = 0;
            guard.frames_acked = 0;
            guard.frames_dropped_backpressure = 0;
            guard.ack_timestamps.clear();
            if matches!(mode, WidgetPayloadMode::FrameStream { .. }) {
                guard.auto_stream = true;
            }
            let open_msg = format!(
                "OpenSession({mode_label}) -> {}",
                guard.host_socket.display()
            );
            guard.push_event(open_msg);
            (guard.host_socket.clone(), guard.generation)
        };

        let module = Arc::clone(self);
        thread::spawn(move || module.run_session(generation, host_socket, mode));
        Ok(())
    }

    fn run_session(self: Arc<Self>, generation: u64, host_socket: PathBuf, mode: WidgetPayloadMode) {
        let stream_res = if self.sandbox.is_broker_active() {
            self.sandbox.request_cluster_widget_stream()
        } else {
            UnixStream::connect(&host_socket)
        };
        let mut host_stream = match stream_res {
            Ok(s) => s,
            Err(err) => {
                self.fail_session(
                    generation,
                    "Host Unavailable",
                    "err",
                    format!("Connect {} failed: {err}", host_socket.display()),
                );
                return;
            }
        };
        let _ = host_stream.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = host_stream.set_write_timeout(Some(Duration::from_secs(5)));

        let open_req = HostRequest::OpenSession {
            widget_id: WIDGET_ID.to_owned(),
            mode,
        };
        if let Err(err) = write_host_control(&mut host_stream, &open_req) {
            self.fail_session(
                generation,
                "Host Write Failed",
                "err",
                format!("Send OpenSession failed: {err}"),
            );
            return;
        }

        let first = match read_host_event(&mut host_stream) {
            Ok(Some(ev)) => ev,
            Ok(None) => {
                self.fail_session(
                    generation,
                    "Host Closed",
                    "err",
                    "widget-host closed before replying",
                );
                return;
            }
            Err(err) => {
                self.fail_session(
                    generation,
                    "Host Read Failed",
                    "err",
                    format!("Read OpenSession reply failed: {err}"),
                );
                return;
            }
        };

        let (session_id, approved_mode, approved_geometry, credit_window) = match first {
            HostEvent::Approved {
                session_id,
                mode,
                geometry,
                credit_window,
            } => (
                session_id,
                mode,
                geometry.unwrap_or_else(SlotGeometry::default_cluster_slot),
                credit_window.max(1),
            ),
            HostEvent::Denied { reason } => {
                let (phase, detail) = match reason {
                    DenyReason::ClusterUnavailable => (
                        "Cluster Offline".to_owned(),
                        "HostEvent::Denied(ClusterUnavailable) — cluster widget board endpoint unreachable".to_owned(),
                    ),
                    other => (
                        format!("Denied: {other:?}"),
                        format!("HostEvent::Denied({other:?})"),
                    ),
                };
                self.fail_session(generation, phase, "denied", detail);
                return;
            }
            other => {
                self.fail_session(
                    generation,
                    "Unexpected Reply",
                    "err",
                    format!("Unexpected initial HostEvent: {other:?}"),
                );
                return;
            }
        };

        let Ok(host_writer) = host_stream.try_clone() else {
            self.fail_session(
                generation,
                "Clone Failed",
                "err",
                "clone host stream failed",
            );
            return;
        };

        let initial_card = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            if guard.generation != generation {
                return;
            }
            guard.session_id = Some(session_id);
            guard.phase = "Approved".to_owned();
            guard.phase_tone = "pending".to_owned();
            guard.viewport_label = format_viewport_label(approved_mode, &approved_geometry, credit_window);
            guard.session = Some(ActiveSession {
                host_writer: Arc::new(Mutex::new(host_writer)),
                session_id,
                mode: approved_mode,
                geometry: approved_geometry.clone(),
                credit_window,
                in_flight_frames: 0,
                next_frame_seq: 0,
            });
            let approved_msg = format!(
                "HostEvent::Approved(session=#{session_id}, {})",
                guard.viewport_label
            );
            guard.push_event(approved_msg);
            guard.last_card.clone()
        };

        // Immediately send an initial payload so Cluster presents the widget right away.
        match approved_mode {
            WidgetPayloadMode::StructuredCard => {
                let _ = self.send_card(initial_card);
            }
            WidgetPayloadMode::FrameStream { .. } => {
                let _ = self.send_sample_frame();
            }
        }

        // Wait for host lifecycle events on `host_stream`.
        let _ = host_stream.set_read_timeout(None);
        while let Ok(Some(ev)) = read_host_event(&mut host_stream) {
            let should_stop = self.handle_host_event(generation, ev);
            if should_stop {
                return;
            }
        }
        self.mark_closed_if_current(generation, "Host socket closed", "muted");
    }

    fn handle_host_event(&self, generation: u64, ev: HostEvent) -> bool {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        if guard.generation != generation {
            return true;
        }
        match ev {
            HostEvent::Presented { session_id } => {
                guard.presented = true;
                guard.phase = "Presented".to_owned();
                guard.phase_tone = "ok".to_owned();
                guard.push_event(format!(
                    "HostEvent::Presented(session=#{session_id}) — live on cluster dash!"
                ));
                false
            }
            HostEvent::Reconfigure {
                session_id,
                mode,
                geometry,
            } => {
                if let Some(sess) = guard.session.as_mut() {
                    if sess.session_id == session_id {
                        sess.mode = mode;
                        sess.geometry = geometry.clone();
                        let credits = sess.credit_window;
                        guard.viewport_label = format_viewport_label(mode, &geometry, credits);
                    }
                }
                guard.push_event(format!(
                    "HostEvent::Reconfigure(session=#{session_id} -> {}×{} @{:.2}x)",
                    geometry.physical_width,
                    geometry.physical_height,
                    f64::from(geometry.scale_x100) / 100.0
                ));
                false
            }
            HostEvent::FrameAck {
                session_id,
                seq,
                credits,
            } => {
                guard.frames_acked += 1;
                let now = Instant::now();
                guard.ack_timestamps.push_back(now);
                let cutoff = now - Duration::from_secs(1);
                while guard.ack_timestamps.front().is_some_and(|&ts| ts < cutoff) {
                    guard.ack_timestamps.pop_front();
                }
                if let Some(sess) = guard.session.as_mut() {
                    if sess.session_id == session_id {
                        sess.in_flight_frames = sess.in_flight_frames.saturating_sub(credits.max(1));
                    }
                }
                if seq <= 3 || seq % 30 == 0 {
                    guard.push_event(format!(
                        "HostEvent::FrameAck(session=#{session_id}, seq={seq}, +{credits} cred)"
                    ));
                }
                false
            }
            HostEvent::HeartbeatAck { session_id, seq } => {
                if seq <= 3 || seq % 5 == 0 {
                    guard.push_event(format!(
                        "HostEvent::HeartbeatAck(session=#{session_id}, seq={seq})"
                    ));
                }
                false
            }
            HostEvent::NotPresented { session_id, reason } => {
                guard.active = false;
                guard.presented = false;
                guard.session = None;
                guard.mode_label = "Idle".to_owned();
                guard.phase = format!("Dropped: {reason:?}");
                guard.phase_tone = if matches!(reason, DropReason::SystemClosed) {
                    "muted".to_owned()
                } else {
                    "err".to_owned()
                };
                guard.push_event(format!(
                    "HostEvent::NotPresented(session=#{session_id}, reason={reason:?})"
                ));
                true
            }
            other => {
                guard.push_event(format!("HostEvent::{other:?}"));
                false
            }
        }
    }

    fn fail_session(
        &self,
        generation: u64,
        phase: impl Into<String>,
        tone: &str,
        log: impl Into<String>,
    ) {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        if guard.generation != generation {
            return;
        }
        guard.active = false;
        guard.presented = false;
        guard.session = None;
        guard.mode_label = "Idle".to_owned();
        guard.phase = phase.into();
        guard.phase_tone = tone.to_owned();
        guard.push_event(log);
    }

    fn mark_closed_if_current(&self, generation: u64, phase: &str, tone: &str) {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        if guard.generation != generation || !guard.active {
            return;
        }
        guard.active = false;
        guard.presented = false;
        guard.session = None;
        guard.mode_label = "Idle".to_owned();
        guard.phase = phase.to_owned();
        guard.phase_tone = tone.to_owned();
        guard.push_event(phase);
    }

    fn close_widget(&self, reason: &str) {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        guard.generation += 1;
        if let Some(sess) = guard.session.take() {
            if let Ok(mut wr) = sess.host_writer.lock() {
                let _ = write_host_control(
                    &mut wr,
                    &HostRequest::CloseSession {
                        session_id: sess.session_id,
                    },
                );
            }
        }
        guard.active = false;
        guard.presented = false;
        guard.mode_label = "Idle".to_owned();
        guard.phase = "Idle".to_owned();
        guard.phase_tone = "muted".to_owned();
        guard.push_event(reason);
    }

    fn send_heartbeat(&self) -> Result<(), String> {
        let (writer, session_id, seq) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            let sess = guard
                .session
                .as_ref()
                .ok_or_else(|| "No active widget session".to_owned())?;
            let writer = Arc::clone(&sess.host_writer);
            let sid = sess.session_id;
            guard.heartbeat_seq += 1;
            (writer, sid, guard.heartbeat_seq)
        };
        let mut wr = writer.lock().expect("widget writer mutex");
        write_host_control(&mut wr, &HostRequest::Heartbeat { session_id, seq })
            .map_err(|err| format!("Send Heartbeat failed: {err}"))?;
        drop(wr);
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        if seq <= 3 || seq % 5 == 0 {
            guard.push_event(format!("App -> HostRequest::Heartbeat(seq={seq})"));
        }
        Ok(())
    }

    fn send_card(&self, card: CardPayload) -> Result<(), String> {
        card.validate().map_err(|e| e.to_string())?;
        let (writer, session_id, count) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            guard.last_card = card.clone();
            let sess = guard
                .session
                .as_ref()
                .ok_or_else(|| "No active widget session".to_owned())?;
            if sess.mode != WidgetPayloadMode::StructuredCard {
                return Err("Active session is FrameStream; switch to Native Card mode first".to_owned());
            }
            let writer = Arc::clone(&sess.host_writer);
            let sid = sess.session_id;
            guard.cards_sent += 1;
            (writer, sid, guard.cards_sent)
        };
        let body = encode_card_frame(session_id, &card).map_err(|e| e.to_string())?;
        let wire = encode_board_frame(BoardFrameKind::CardPayload, &body)
            .map_err(|e| e.to_string())?;
        {
            let mut wr = writer.lock().expect("widget writer mutex");
            wr.write_all(&wire)
                .map_err(|err| format!("Send CardPayload failed: {err}"))?;
        }
        if count <= 4 || count % 5 == 0 {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            guard.push_event(format!("App -> CardPayload::{} (#{count})", card.kind_name()));
        }
        Ok(())
    }

    fn send_sample_frame(&self) -> Result<(), String> {
        let (
            writer,
            session_id,
            target_w,
            target_h,
            target_fmt,
            scale_x100,
            scene,
            accent,
            jpeg_quality,
            tick,
            seq,
            count,
        ) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            let scene = guard.stream_scene;
            let accent = guard.stream_accent;
            let jpeg_quality = guard.stream_jpeg_quality;
            let sess = guard
                .session
                .as_mut()
                .ok_or_else(|| "No active widget session".to_owned())?;
            let WidgetPayloadMode::FrameStream {
                max_width,
                max_height,
                format,
                ..
            } = sess.mode
            else {
                return Err(
                    "Active session is StructuredCard; start Frame Stream mode first".to_owned(),
                );
            };
            // Credit-based backpressure: skip emitting a stale frame if Cluster's credit window is full.
            if sess.in_flight_frames >= sess.credit_window {
                guard.frames_dropped_backpressure += 1;
                return Ok(());
            }
            let writer = Arc::clone(&sess.host_writer);
            let sid = sess.session_id;
            let scale = sess.geometry.scale_x100;
            sess.in_flight_frames = sess.in_flight_frames.saturating_add(1);
            sess.next_frame_seq += 1;
            let seq = sess.next_frame_seq;
            guard.frame_tick = guard.frame_tick.wrapping_add(1);
            guard.frames_sent += 1;
            (
                writer,
                sid,
                max_width,
                max_height,
                format,
                scale,
                scene,
                accent,
                jpeg_quality,
                guard.frame_tick,
                seq,
                guard.frames_sent,
            )
        };

        let frame = render_demo_frame(
            target_w,
            target_h,
            scale_x100,
            target_fmt,
            scene,
            accent,
            c_int::from(jpeg_quality),
            tick,
            seq,
        )?;
        let frame_kib = frame.data.len() as f64 / 1024.0;
        let body = encode_pixel_frame(session_id, &frame).map_err(|e| e.to_string())?;
        let wire = encode_board_frame(BoardFrameKind::FramePayload, &body)
            .map_err(|e| e.to_string())?;
        {
            let mut wr = writer.lock().expect("widget writer mutex");
            if let Err(err) = wr.write_all(&wire) {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                if let Some(sess) = guard.session.as_mut() {
                    if sess.session_id == session_id {
                        sess.in_flight_frames = sess.in_flight_frames.saturating_sub(1);
                    }
                }
                return Err(format!("Send FramePayload failed: {err}"));
            }
        }
        {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            guard.last_frame_kib = frame_kib;
            if count <= 3 || count % 30 == 0 {
                guard.push_event(format!(
                    "App -> FramePayload(seq={seq}, {} {}×{} {}, {:.1} KiB)",
                    scene.as_str(),
                    frame.width,
                    frame.height,
                    frame.format.as_str(),
                    frame_kib
                ));
            }
        }
        Ok(())
    }

    fn keepalive_loop(self: Arc<Self>) {
        const HB_INTERVAL: Duration = Duration::from_millis(1500);
        const MAX_IDLE_SLEEP: Duration = Duration::from_millis(20);

        let start = Instant::now();
        let mut next_hb_at = start + HB_INTERVAL;
        let mut next_stream_at = start + Duration::from_millis(500);

        loop {
            let now = Instant::now();
            let (active, presented, mode, hb_enabled, hb_due, stream_due, next_card) = {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                let mode = guard.session.as_ref().map(|s| s.mode);
                let active = guard.active && mode.is_some();
                let presented = guard.presented;
                let hb_enabled = guard.heartbeat_enabled;
                let stream_interval = match mode {
                    Some(WidgetPayloadMode::FrameStream { max_fps, .. }) => {
                        let fps = u64::from(guard.stream_target_fps.min(max_fps).max(1));
                        Duration::from_nanos(1_000_000_000 / fps)
                    }
                    _ => Duration::from_millis(500),
                };

                if !active {
                    next_hb_at = now + HB_INTERVAL;
                    next_stream_at = now + stream_interval;
                } else {
                    if !hb_enabled {
                        next_hb_at = now + HB_INTERVAL;
                    }
                    if !presented || !guard.auto_stream || next_stream_at > now + stream_interval {
                        next_stream_at = now + stream_interval;
                    }
                }

                let hb_due = active && hb_enabled && now >= next_hb_at;
                if hb_due {
                    if now.saturating_duration_since(next_hb_at) > HB_INTERVAL.saturating_mul(2) {
                        next_hb_at = now + HB_INTERVAL;
                    } else {
                        next_hb_at += HB_INTERVAL;
                    }
                }

                let stream_due = active && presented && guard.auto_stream && now >= next_stream_at;
                if stream_due {
                    if now.saturating_duration_since(next_stream_at)
                        > stream_interval.saturating_mul(2)
                    {
                        next_stream_at = now + stream_interval;
                    } else {
                        next_stream_at += stream_interval;
                    }
                }

                if stream_due && mode == Some(WidgetPayloadMode::StructuredCard) {
                    match &mut guard.last_card {
                        CardPayload::TurnByTurn {
                            distance_meters, ..
                        } => {
                            *distance_meters = if *distance_meters <= 20 {
                                350
                            } else {
                                *distance_meters - 20
                            };
                        }
                        CardPayload::NowPlaying {
                            progress_ms,
                            duration_ms,
                            playing,
                            ..
                        } => {
                            if *playing && *duration_ms > 0 {
                                *progress_ms = (*progress_ms + 1_000) % *duration_ms;
                            }
                        }
                        CardPayload::StatusCard { .. } => {}
                    }
                }
                (
                    active,
                    presented,
                    mode,
                    hb_enabled,
                    hb_due,
                    stream_due,
                    guard.last_card.clone(),
                )
            };

            if !active {
                thread::sleep(MAX_IDLE_SLEEP);
                continue;
            }
            if hb_due {
                let _ = self.send_heartbeat();
            }
            if presented && stream_due {
                match mode {
                    Some(WidgetPayloadMode::StructuredCard) => {
                        let _ = self.send_card(next_card);
                    }
                    Some(WidgetPayloadMode::FrameStream { .. }) => {
                        let _ = self.send_sample_frame();
                    }
                    None => {}
                }
            }

            let next_wakeup = if hb_enabled {
                next_stream_at.min(next_hb_at)
            } else {
                next_stream_at
            };
            let sleep_for = next_wakeup
                .saturating_duration_since(Instant::now())
                .min(MAX_IDLE_SLEEP);
            if !sleep_for.is_zero() {
                thread::sleep(sleep_for);
            }
        }
    }
}

fn format_viewport_label(mode: WidgetPayloadMode, geom: &SlotGeometry, credits: u16) -> String {
    let dpr = f64::from(geom.scale_x100) / 100.0;
    match mode {
        WidgetPayloadMode::StructuredCard => {
            format!(
                "Native Card · slot {}×{} @{dpr:.2}x",
                geom.physical_width, geom.physical_height
            )
        }
        WidgetPayloadMode::FrameStream {
            max_width,
            max_height,
            format,
            max_fps,
        } => format!(
            "{max_width}×{max_height} {} @{dpr:.2}x · {max_fps}fps · {credits} cred",
            format.as_str()
        ),
    }
}

fn encode_jpeg_from_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: c_int,
) -> Result<Vec<u8>, String> {
    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let ok = unsafe {
        examples_encode_jpeg_rgba(
            rgba.as_ptr(),
            width,
            height,
            quality,
            &mut out_ptr,
            &mut out_len,
        )
    };
    if !ok || out_ptr.is_null() || out_len == 0 {
        return Err("Qt JPEG encoding failed".to_owned());
    }
    let bytes = unsafe { std::slice::from_raw_parts(out_ptr, out_len) }.to_vec();
    unsafe { examples_free_bytes(out_ptr) };
    Ok(bytes)
}

/// Render selectable DPR-scaled live stream test scenes on Infotainment (`Radar`, `FpsSweep`,
/// `Horizon`, `ColorWave`) with a top-edge frame-cadence sweep bar so framerate & smoothness
/// are immediately visible on the Cluster display.
#[allow(clippy::too_many_arguments)]
fn render_demo_frame(
    width: u32,
    height: u32,
    scale_x100: u16,
    format: FrameFormat,
    scene: FrameScene,
    accent: AccentPalette,
    jpeg_quality: c_int,
    tick: u32,
    seq: u64,
) -> Result<FramePayload, String> {
    let w = width as usize;
    let h = height as usize;
    let dpr = (f32::from(scale_x100) / 100.0).clamp(0.5, 4.0);
    let (ar, ag, ab) = accent.primary_rgb();
    let (sr, sg, sb) = accent.secondary_rgb();
    let mut rgba = vec![0u8; w * h * 4];
    let top_bar_h = ((10.0 * dpr).round() as usize).clamp(6, h / 8 + 1);
    let top_sweep_x = ((tick as usize * 11) % w.max(1)) as isize;
    let top_sweep_half = ((24.0 * dpr).round() as isize).max(8);
    let parity_w = ((16.0 * dpr).round() as usize).max(8);

    match scene {
        FrameScene::Radar => {
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.55;
            let angle = (tick as f32) * 0.14;
            let sweep_x = angle.cos();
            let sweep_y = angle.sin();
            let grid_step = ((32.0 * dpr).round() as i32).max(16);
            let scroll = (tick as i32 * ((4.0 * dpr).round() as i32).max(2)) % grid_step;
            let lane_half = 14.0 * dpr;
            let dash_half = 3.0 * dpr;
            let dash_period = ((24.0 * dpr).round() as i32).max(12);
            let dash_on_thresh = dash_period / 2;
            let ring_inner = 48.0 * dpr;
            let ring_outer = 92.0 * dpr;
            let ring_thick = 1.3 * dpr;
            let ring_inner_lo = (ring_inner - ring_thick).max(0.0);
            let ring_inner_hi = ring_inner + ring_thick;
            let ring_inner_lo2 = ring_inner_lo * ring_inner_lo;
            let ring_inner_hi2 = ring_inner_hi * ring_inner_hi;
            let ring_outer_lo = (ring_outer - ring_thick).max(0.0);
            let ring_outer_hi = ring_outer + ring_thick;
            let ring_outer_lo2 = ring_outer_lo * ring_outer_lo;
            let ring_outer_hi2 = ring_outer_hi * ring_outer_hi;
            let sweep_inner = 6.0 * dpr;
            let sweep_inner2 = sweep_inner * sweep_inner;
            let ring_outer2 = ring_outer * ring_outer;
            let ego_radius = 8.5 * dpr;
            let ego_radius2 = ego_radius * ego_radius;

            for y in 0..h {
                let y_grid = ((y as i32 + scroll) % grid_step) == 0;
                let y_dash = ((y as i32 + scroll * 2) % dash_period) < dash_on_thresh;
                let dy = y as f32 - cy;
                let dy2 = dy * dy;
                let dy_sweep = dy * sweep_y;
                let row_off = y * w * 4;
                for x in 0..w {
                    let idx = row_off + x * 4;
                    let mut r = 15u8;
                    let mut g = 23u8;
                    let mut b = 42u8;

                    if y_grid || (x as i32 % grid_step) == 0 {
                        r = 30;
                        g = 41;
                        b = 59;
                    }

                    let dx = x as f32 - cx;
                    let lane_dx = dx.abs();
                    if lane_dx < lane_half {
                        r = sr;
                        g = sg;
                        b = sb;
                        if y_dash && lane_dx < dash_half {
                            r = ar;
                            g = ag;
                            b = ab;
                        }
                    }

                    let dist2 = dx * dx + dy2;
                    if (dist2 > ring_inner_lo2 && dist2 < ring_inner_hi2)
                        || (dist2 > ring_outer_lo2 && dist2 < ring_outer_hi2)
                    {
                        r = ar;
                        g = ag;
                        b = ab;
                    }
                    if dist2 > sweep_inner2 && dist2 < ring_outer2 {
                        let proj = dx * sweep_x + dy_sweep;
                        if proj > 0.0 && (proj / dist2.sqrt()) > 0.985 {
                            r = 248;
                            g = 250;
                            b = 252;
                        }
                    }
                    if dist2 < ego_radius2 {
                        r = 248;
                        g = 250;
                        b = 252;
                    }

                    rgba[idx] = r;
                    rgba[idx + 1] = g;
                    rgba[idx + 2] = b;
                    rgba[idx + 3] = 255;
                }
            }
        }
        FrameScene::FpsSweep => {
            // High-contrast vertical sweep bar + bouncing orb + 30-slot frame ruler
            // designed to make frame pacing, jitter, and drops immediately visible.
            let w_safe = w.max(1);
            let bar_x = ((tick as usize * 16) % w_safe) as i32;
            let bar_half = ((14.0 * dpr).round() as i32).max(6);
            let bar_core = (bar_half / 3).max(2);
            let t = tick as f32 * 0.12;
            let orb_x = (w as f32 * 0.5) + (w as f32 * 0.34) * t.cos();
            let orb_y = (h as f32 * 0.52) + (h as f32 * 0.24) * (t * 1.7).sin();
            let orb_r = 20.0 * dpr;
            let orb_r2 = orb_r * orb_r;
            let orb_outer_r = orb_r + 3.0 * dpr;
            let orb_outer_r2 = orb_outer_r * orb_outer_r;
            let cell = ((32.0 * dpr).round() as usize).max(16);
            let x_shift = tick as usize * 4;
            let slot_count = 30usize;
            let active_slot = (tick as usize) % slot_count;
            let ruler_top = (h * 78) / 100;
            let ruler_bot = (h * 88) / 100;

            for y in 0..h {
                let in_ruler = y >= ruler_top && y < ruler_bot;
                let y_cell = y / cell;
                let oy = y as f32 - orb_y;
                let oy2 = oy * oy;
                let row_hits_orb = oy2 < orb_outer_r2;
                let row_off = y * w * 4;
                for x in 0..w {
                    let idx = row_off + x * 4;
                    let checker = (((x + x_shift) / cell) + y_cell) & 1 == 0;
                    let mut r = if checker { 15u8 } else { 22u8 };
                    let mut g = if checker { 23u8 } else { 32u8 };
                    let mut b = if checker { 36u8 } else { 48u8 };

                    // Vertical motion sweep bar (wraps cleanly across width)
                    let dx_bar = (x as i32 - bar_x).abs();
                    if dx_bar < bar_half {
                        r = ar;
                        g = ag;
                        b = ab;
                        if dx_bar < bar_core {
                            r = 255;
                            g = 255;
                            b = 255;
                        }
                    }

                    // 30-slot frame sequence ruler (advances 1 box per frame)
                    if in_ruler {
                        let x_slots = x * slot_count;
                        let slot = x_slots / w_safe;
                        let slot_edge = (x_slots % w_safe) < 2;
                        if slot_edge {
                            r = 10;
                            g = 15;
                            b = 24;
                        } else if slot == active_slot {
                            r = 255;
                            g = 255;
                            b = 255;
                        } else if (slot + 1) % slot_count == active_slot
                            || (slot + 2) % slot_count == active_slot
                        {
                            r = ar;
                            g = ag;
                            b = ab;
                        } else {
                            r = sr;
                            g = sg;
                            b = sb;
                        }
                    }

                    // Smoothly orbiting target circle
                    if row_hits_orb {
                        let ox = x as f32 - orb_x;
                        let od2 = ox * ox + oy2;
                        if od2 < orb_r2 {
                            r = 248;
                            g = 250;
                            b = 252;
                        } else if od2 < orb_outer_r2 {
                            r = ar;
                            g = ag;
                            b = ab;
                        }
                    }

                    rgba[idx] = r;
                    rgba[idx + 1] = g;
                    rgba[idx + 2] = b;
                    rgba[idx + 3] = 255;
                }
            }
        }
        FrameScene::Horizon => {
            // Animated perspective highway horizon for testing real-world motion smoothness.
            let horizon_y = (h * 42) / 100;
            let inv_horizon_y = 1.0 / horizon_y.max(1) as f32;
            let inv_ground_h = 1.0 / (h - horizon_y).max(1) as f32;
            let wf = w as f32;
            let cx = wf * 0.5 + (tick as f32 * 0.08).sin() * (wf * 0.08);
            let phase = (tick as f32) * 0.25;

            for y in 0..horizon_y {
                let f = y as f32 * inv_horizon_y;
                let r = (10.0 + f * 18.0) as u8;
                let g = (18.0 + f * 32.0) as u8;
                let b = (38.0 + f * 52.0) as u8;
                let row_off = y * w * 4;
                for x in 0..w {
                    let idx = row_off + x * 4;
                    rgba[idx] = r;
                    rgba[idx + 1] = g;
                    rgba[idx + 2] = b;
                    rgba[idx + 3] = 255;
                }
            }
            for y in horizon_y..h {
                let depth = ((y - horizon_y) as f32 * inv_ground_h).max(0.01);
                let road_half = wf * (0.04 + depth * 0.42);
                let center_half = 2.5 * dpr * depth + 1.0;
                let edge_half = 3.0 * dpr * depth + 1.5;
                let z = 1.0 / depth;
                let band = ((z * 1.4 - phase).floor() as i32) & 1 == 0;
                let (road_r, road_g, road_b) = if band { (26u8, 34u8, 46u8) } else { (32u8, 42u8, 56u8) };
                let (off_r, off_g, off_b) = if band { (sr / 2, sg / 2, sb / 2) } else { (14u8, 22u8, 32u8) };
                let row_off = y * w * 4;
                for x in 0..w {
                    let idx = row_off + x * 4;
                    let dx = (x as f32 - cx).abs();
                    let (mut r, mut g, mut b);
                    if dx < road_half {
                        r = road_r;
                        g = road_g;
                        b = road_b;
                        // Center dashed line
                        if band && dx < center_half {
                            r = ar;
                            g = ag;
                            b = ab;
                        }
                        // Crisp road edge lines
                        if (dx - road_half).abs() < edge_half {
                            r = 241;
                            g = 245;
                            b = 249;
                        }
                    } else {
                        r = off_r;
                        g = off_g;
                        b = off_b;
                    }
                    rgba[idx] = r;
                    rgba[idx + 1] = g;
                    rgba[idx + 2] = b;
                    rgba[idx + 3] = 255;
                }
            }
        }
        FrameScene::ColorWave => {
            // Animated diagonal plasma/gradient wave (stresses JPEG compression & color smoothness).
            let t = tick as f32 * 0.14;
            let t_w2 = t * 0.8;
            let t_w3 = t * 1.2;
            let inv_w = 1.0 / w.max(1) as f32;
            let inv_h = 1.0 / h.max(1) as f32;
            let sr_f = sr as f32;
            let sg_f = sg as f32;
            let sb_f = sb as f32;
            let dr_f = ar as f32 - sr_f;
            let dg_f = ag as f32 - sg_f;
            let db_f = ab as f32 - sb_f;
            let mut w1_cols = Vec::with_capacity(w);
            let mut sin_x3 = Vec::with_capacity(w);
            let mut cos_x3 = Vec::with_capacity(w);
            for x in 0..w {
                let nx = x as f32 * inv_w;
                w1_cols.push((nx * 6.0 + t).sin());
                let (s3, c3) = (nx * 4.0 + t_w3).sin_cos();
                sin_x3.push(s3);
                cos_x3.push(c3);
            }
            for y in 0..h {
                let ny = y as f32 * inv_h;
                let w2 = (ny * 5.0 - t_w2).cos();
                let (sin_y3, cos_y3) = (ny * 4.0).sin_cos();
                let base_m = w2 + 3.0;
                let row_off = y * w * 4;
                for x in 0..w {
                    let w3 = sin_x3[x] * cos_y3 + cos_x3[x] * sin_y3;
                    let m = (w1_cols[x] + base_m + w3) * (1.0 / 6.0);
                    let idx = row_off + x * 4;
                    rgba[idx] = (sr_f + dr_f * m) as u8;
                    rgba[idx + 1] = (sg_f + dg_f * m) as u8;
                    rgba[idx + 2] = (sb_f + db_f * m) as u8;
                    rgba[idx + 3] = 255;
                }
            }
        }
    }

    // Top-edge frame cadence indicator + odd/even parity flash block on EVERY scene
    for y in 0..top_bar_h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            if x < parity_w {
                let bright = (seq & 1) == 0;
                rgba[idx] = if bright { 255 } else { 30 };
                rgba[idx + 1] = if bright { 255 } else { 41 };
                rgba[idx + 2] = if bright { 255 } else { 59 };
            } else if (x as isize - top_sweep_x).abs() < top_sweep_half {
                rgba[idx] = ar;
                rgba[idx + 1] = ag;
                rgba[idx + 2] = ab;
            } else {
                rgba[idx] = 12;
                rgba[idx + 1] = 18;
                rgba[idx + 2] = 28;
            }
            rgba[idx + 3] = 255;
        }
    }

    match format {
        FrameFormat::Rgba8888 => Ok(FramePayload {
            width,
            height,
            format: FrameFormat::Rgba8888,
            seq,
            data: rgba,
        }),
        FrameFormat::Rgb888 => {
            let mut rgb = Vec::with_capacity(w * h * 3);
            for px in rgba.chunks_exact(4) {
                rgb.extend_from_slice(&px[..3]);
            }
            Ok(FramePayload {
                width,
                height,
                format: FrameFormat::Rgb888,
                seq,
                data: rgb,
            })
        }
        FrameFormat::Jpeg => {
            let jpeg = encode_jpeg_from_rgba(&rgba, width, height, jpeg_quality)?;
            Ok(FramePayload {
                width,
                height,
                format: FrameFormat::Jpeg,
                seq,
                data: jpeg,
            })
        }
        FrameFormat::Png => Err("PNG demo frame encoding not implemented; negotiate Jpeg".to_owned()),
    }
}

fn resolve_host_socket() -> PathBuf {
    if let Some(path) = env::var_os("STARSHIP_WIDGET_HOST_SOCKET") {
        return PathBuf::from(path);
    }
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        let runtime_dir = PathBuf::from(runtime);
        let direct = runtime_dir.join(WIDGET_HOST_SOCKET);
        if direct.exists() {
            return direct;
        }
        if let Some(parent) = runtime_dir.parent() {
            let parent_sock = parent.join(WIDGET_HOST_SOCKET);
            if parent_sock.exists() {
                return parent_sock;
            }
        }
        return direct;
    }
    PathBuf::from("/run/starship").join(WIDGET_HOST_SOCKET)
}

fn resolve_board_socket() -> Option<PathBuf> {
    if let Some(path) = env::var_os("STARSHIP_WIDGET_BOARD_SOCKET") {
        if path.to_str().is_some_and(|s| s.starts_with("tcp://")) {
            return None;
        }
        return Some(PathBuf::from(path));
    }
    let candidate = PathBuf::from("/run/starship").join(WIDGET_BOARD_SOCKET);
    if candidate.exists() {
        return Some(candidate);
    }
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        let runtime_dir = PathBuf::from(runtime);
        if let Some(parent) = runtime_dir.parent() {
            let parent_sock = parent.join(WIDGET_BOARD_SOCKET);
            if parent_sock.exists() {
                return Some(parent_sock);
            }
        }
    }
    None
}

fn is_socket_path(path: &PathBuf) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false)
}

fn write_host_control(stream: &mut UnixStream, req: &HostRequest) -> io::Result<()> {
    let encoded = encode_control(req)?;
    let frame = encode_board_frame(BoardFrameKind::Control, &encoded[4..])?;
    stream.write_all(&frame)
}

fn read_host_event(stream: &mut UnixStream) -> io::Result<Option<HostEvent>> {
    let mut hdr = [0u8; 4];
    match stream.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let total = checked_board_frame_length(u32::from_be_bytes(hdr))?;
    let mut body = vec![0u8; total];
    stream.read_exact(&mut body)?;
    if BoardFrameKind::from_u8(body[0]) != Some(BoardFrameKind::Control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected non-control frame from widget-host",
        ));
    }
    decode_control(&body[1..]).map(Some)
}
