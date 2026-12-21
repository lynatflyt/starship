use super::app_sandbox::AppSandboxModule;
use serde::{Deserialize, Serialize};
use starship_protocol::widget_ipc::{
    checked_board_frame_length, decode_control, encode_board_frame, encode_card_frame,
    encode_control, encode_pixel_frame, BoardFrameKind, CardPayload, DenyReason, DropReason,
    FrameFormat, FramePayload, HostEvent, HostRequest, WidgetPayloadMode, WIDGET_BOARD_SOCKET,
    WIDGET_HOST_SOCKET,
};
use std::{
    collections::VecDeque,
    env, fs,
    io::{self, Read, Write},
    os::unix::{fs::FileTypeExt, net::UnixStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const WIDGET_ID: &str = "org.starship.examples.dash_widget";
const MAX_EVENTS: usize = 40;
const DEMO_FRAME_W: u32 = 320;
const DEMO_FRAME_H: u32 = 240;
const DEMO_FRAME_FPS: u8 = 15;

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
    ClearLog,
}

struct ActiveSession {
    host_writer: Arc<Mutex<UnixStream>>,
    session_id: u64,
    mode: WidgetPayloadMode,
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
        let guard = self.inner.lock().expect("cluster widget mutex");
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
            events: guard.events.iter().cloned().collect(),
        }
    }

    pub fn handle_command(self: &Arc<Self>, cmd: WidgetCommand) -> Result<(), String> {
        match cmd {
            WidgetCommand::Spawn => self.open_session(WidgetPayloadMode::StructuredCard),
            WidgetCommand::SpawnFrameStream => self.open_session(WidgetPayloadMode::FrameStream {
                max_width: DEMO_FRAME_W,
                max_height: DEMO_FRAME_H,
                format: FrameFormat::Rgba8888,
                max_fps: DEMO_FRAME_FPS,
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

        let (session_id, approved_mode) = match first {
            HostEvent::Approved { session_id, mode } => (session_id, mode),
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
            guard.session = Some(ActiveSession {
                host_writer: Arc::new(Mutex::new(host_writer)),
                session_id,
                mode: approved_mode,
            });
            guard.push_event(format!("HostEvent::Approved(session=#{session_id})"));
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
        let (writer, session_id, tick, count) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            let sess = guard
                .session
                .as_ref()
                .ok_or_else(|| "No active widget session".to_owned())?;
            if !matches!(sess.mode, WidgetPayloadMode::FrameStream { .. }) {
                return Err("Active session is StructuredCard; start Frame Stream mode first".to_owned());
            }
            let writer = Arc::clone(&sess.host_writer);
            let sid = sess.session_id;
            guard.frame_tick = guard.frame_tick.wrapping_add(1);
            guard.frames_sent += 1;
            (writer, sid, guard.frame_tick, guard.frames_sent)
        };

        let frame = render_demo_radar_frame(DEMO_FRAME_W, DEMO_FRAME_H, tick);
        let body = encode_pixel_frame(session_id, &frame).map_err(|e| e.to_string())?;
        let wire = encode_board_frame(BoardFrameKind::FramePayload, &body)
            .map_err(|e| e.to_string())?;
        {
            let mut wr = writer.lock().expect("widget writer mutex");
            wr.write_all(&wire)
                .map_err(|err| format!("Send FramePayload failed: {err}"))?;
        }
        if count <= 3 || count % 15 == 0 {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            guard.push_event(format!(
                "App -> FramePayload(#{count}, {}×{} rgba8888, {} KiB)",
                frame.width,
                frame.height,
                frame.data.len() / 1024
            ));
        }
        Ok(())
    }

    fn keepalive_loop(self: Arc<Self>) {
        let mut last_hb = Instant::now();
        let mut last_stream = Instant::now();
        loop {
            thread::sleep(Duration::from_millis(120));

            let (active, presented, mode, hb_due, stream_due, next_card) = {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                let mode = guard.session.as_ref().map(|s| s.mode);
                let active = guard.active && mode.is_some();
                let presented = guard.presented;
                let hb_due = active
                    && guard.heartbeat_enabled
                    && last_hb.elapsed() >= Duration::from_millis(1500);
                let stream_interval = match mode {
                    Some(WidgetPayloadMode::FrameStream { .. }) => Duration::from_millis(140),
                    _ => Duration::from_millis(500),
                };
                let stream_due =
                    active && presented && guard.auto_stream && last_stream.elapsed() >= stream_interval;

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
                    hb_due,
                    stream_due,
                    guard.last_card.clone(),
                )
            };

            if !active {
                continue;
            }
            if hb_due {
                last_hb = Instant::now();
                let _ = self.send_heartbeat();
            }
            if presented && stream_due {
                last_stream = Instant::now();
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
        }
    }
}

/// Render a clean procedural navigation radar/route frame on Infotainment (RGBA8888).
fn render_demo_radar_frame(width: u32, height: u32, tick: u32) -> FramePayload {
    let w = width as usize;
    let h = height as usize;
    let mut data = vec![0u8; w * h * 4];
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.55;
    let angle = (tick as f32) * 0.14;
    let sweep_x = angle.cos();
    let sweep_y = angle.sin();
    let scroll = (tick as i32 * 4) % 32;

    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let mut r = 15u8;
            let mut g = 23u8;
            let mut b = 42u8;

            // Subtle map grid lines
            if x % 32 == 0 || ((y as i32 + scroll) % 32) == 0 {
                r = 30;
                g = 41;
                b = 59;
            }

            // Highlighted route lane down the center
            let lane_dx = (x as f32 - cx).abs();
            if lane_dx < 14.0 {
                r = 14;
                g = 116;
                b = 144;
                if lane_dx < 3.0 && ((y as i32 + scroll * 2) % 24) < 12 {
                    r = 125;
                    g = 211;
                    b = 252;
                }
            }

            // Concentric radar rings around ego marker
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if (dist - 48.0).abs() < 1.2 || (dist - 92.0).abs() < 1.2 {
                r = 56;
                g = 189;
                b = 248;
            }

            // Rotating radar sweep beam
            if dist > 6.0 && dist < 92.0 {
                let dot = (dx * sweep_x + dy * sweep_y) / dist;
                if dot > 0.985 {
                    r = 52;
                    g = 211;
                    b = 153;
                }
            }

            // Ego vehicle marker dot
            if dist < 8.5 {
                r = 248;
                g = 250;
                b = 252;
            }

            data[idx] = r;
            data[idx + 1] = g;
            data[idx + 2] = b;
            data[idx + 3] = 255;
        }
    }

    FramePayload {
        width,
        height,
        format: FrameFormat::Rgba8888,
        data,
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
