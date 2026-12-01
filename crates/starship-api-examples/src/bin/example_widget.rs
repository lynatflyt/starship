use serde::Deserialize;
use starship_protocol::widget_ipc::{
    DataChannel, DataPacket, DataPacketHeader, WidgetControlMsg, ABI_VERSION, MAX_DATA_PACKET_BYTES,
};
use std::{
    env,
    ffi::{c_char, c_int, c_void, CString},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    process,
    sync::{Arc, Mutex},
    thread,
};

extern "C" {
    fn widget_model_create() -> *mut c_void;
    fn widget_model_update(
        handle: *mut c_void,
        title: *const c_char,
        subtitle: *const c_char,
        maneuver: *const c_char,
        arrow: *const c_char,
        distance_text: *const c_char,
        accent_color: *const c_char,
        status_text: *const c_char,
        nav_seq: u64,
        heartbeat_seq: u64,
        asset_chunks: u64,
        asset_bytes: u64,
    ) -> bool;
    fn widget_request_quit(handle: *mut c_void);
    fn widget_run_qt(
        argc: c_int,
        argv: *mut *mut c_char,
        handle: *mut c_void,
        on_ready: extern "C" fn(*mut c_void),
        ready_ctx: *mut c_void,
    ) -> c_int;
    fn widget_model_destroy(handle: *mut c_void);
}

struct QtHandle(*mut c_void);
unsafe impl Send for QtHandle {}
unsafe impl Sync for QtHandle {}

#[derive(Default)]
struct WidgetState {
    title: String,
    subtitle: String,
    maneuver: String,
    arrow: String,
    distance_text: String,
    accent_color: String,
    status_text: String,
    nav_seq: u64,
    heartbeat_seq: u64,
    asset_chunks: u64,
    asset_bytes: u64,
}

impl Default for WidgetDisplay {
    fn default() -> Self {
        Self {
            state: WidgetState {
                title: "Starship Dash Widget".to_owned(),
                subtitle: "Zero-trust sandboxed ClusterWidget".to_owned(),
                maneuver: "Waiting for NavData...".to_owned(),
                arrow: "↑".to_owned(),
                distance_text: "—".to_owned(),
                accent_color: "#38bdf8".to_owned(),
                status_text: "Loaded".to_owned(),
                nav_seq: 0,
                heartbeat_seq: 0,
                asset_chunks: 0,
                asset_bytes: 0,
            },
        }
    }
}

struct WidgetDisplay {
    state: WidgetState,
}

#[derive(Deserialize)]
struct NavPayload {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    maneuver: Option<String>,
    #[serde(default)]
    distance_m: Option<u64>,
    #[serde(default)]
    heading_deg: Option<i32>,
    #[serde(default)]
    accent: Option<String>,
    #[serde(default)]
    seq: Option<u64>,
}

fn to_cstring(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new(s.replace('\0', "")).unwrap())
}

fn push_state(handle: &QtHandle, state: &WidgetState) {
    let title = to_cstring(&state.title);
    let subtitle = to_cstring(&state.subtitle);
    let maneuver = to_cstring(&state.maneuver);
    let arrow = to_cstring(&state.arrow);
    let distance = to_cstring(&state.distance_text);
    let accent = to_cstring(&state.accent_color);
    let status = to_cstring(&state.status_text);
    unsafe {
        widget_model_update(
            handle.0,
            title.as_ptr(),
            subtitle.as_ptr(),
            maneuver.as_ptr(),
            arrow.as_ptr(),
            distance.as_ptr(),
            accent.as_ptr(),
            status.as_ptr(),
            state.nav_seq,
            state.heartbeat_seq,
            state.asset_chunks,
            state.asset_bytes,
        );
    }
}

fn heading_to_arrow(deg: i32) -> &'static str {
    let norm = ((deg % 360) + 360) % 360;
    match norm {
        0..=22 | 338..=360 => "↑",
        23..=67 => "↗",
        68..=112 => "→",
        113..=157 => "↘",
        158..=202 => "↓",
        203..=247 => "↙",
        248..=292 => "←",
        293..=337 => "↖",
        _ => "↑",
    }
}

fn send_packet(chan_fd: RawFd, channel: DataChannel, payload: Vec<u8>) {
    let pkt = DataPacket {
        channel,
        flags: 0,
        payload,
    };
    if let Ok(wire) = pkt.encode() {
        unsafe {
            libc::send(
                chan_fd,
                wire.as_ptr() as *const libc::c_void,
                wire.len(),
                libc::MSG_NOSIGNAL,
            );
        }
    }
}

fn send_control(chan_fd: RawFd, msg: &WidgetControlMsg) {
    if let Ok(payload) = serde_json::to_vec(msg) {
        send_packet(chan_fd, DataChannel::Control, payload);
    }
}

struct ReadyCtx {
    chan_fd: RawFd,
    handle: Arc<QtHandle>,
    display: Arc<Mutex<WidgetDisplay>>,
}

extern "C" fn on_qt_ready(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let ready = unsafe { &*(ctx as *const ReadyCtx) };
    send_control(ready.chan_fd, &WidgetControlMsg::Ready);
    if let Ok(mut guard) = ready.display.lock() {
        guard.state.status_text = "Ready & Presenting".to_owned();
        push_state(&ready.handle, &guard.state);
    }
}

fn main() {
    let chan_raw: RawFd = env::var("STARSHIP_WIDGET_CHAN_FD")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4);
    let chan_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(chan_raw) });

    let raw_handle = unsafe { widget_model_create() };
    assert!(!raw_handle.is_null(), "widget_model_create returned null");
    let handle = Arc::new(QtHandle(raw_handle));
    let display = Arc::new(Mutex::new(WidgetDisplay::default()));

    if let Ok(guard) = display.lock() {
        push_state(&handle, &guard.state);
    }

    send_control(
        chan_fd.as_raw_fd(),
        &WidgetControlMsg::Loaded {
            abi_version: ABI_VERSION,
        },
    );

    let reader_fd = Arc::clone(&chan_fd);
    let reader_handle = Arc::clone(&handle);
    let reader_display = Arc::clone(&display);
    thread::spawn(move || {
        let mut buf = vec![0u8; DataPacketHeader::SIZE + MAX_DATA_PACKET_BYTES];
        loop {
            let n = unsafe {
                libc::recv(
                    reader_fd.as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    0,
                )
            };
            if n <= 0 {
                unsafe { widget_request_quit(reader_handle.0) };
                break;
            }
            let Ok(pkt) = DataPacket::decode(&buf[..n as usize]) else {
                continue;
            };
            match pkt.channel {
                DataChannel::Control => {
                    if let Ok(msg) = serde_json::from_slice::<WidgetControlMsg>(&pkt.payload) {
                        match msg {
                            WidgetControlMsg::Heartbeat { seq } => {
                                if let Ok(mut guard) = reader_display.lock() {
                                    guard.state.heartbeat_seq = seq;
                                    if guard.state.nav_seq == 0 {
                                        guard.state.status_text = format!("Heartbeat #{seq}");
                                    }
                                    push_state(&reader_handle, &guard.state);
                                }
                                send_control(
                                    reader_fd.as_raw_fd(),
                                    &WidgetControlMsg::Heartbeat { seq },
                                );
                            }
                            WidgetControlMsg::Shutdown => {
                                if let Ok(mut guard) = reader_display.lock() {
                                    guard.state.status_text = "Shutdown".to_owned();
                                    push_state(&reader_handle, &guard.state);
                                }
                                unsafe { widget_request_quit(reader_handle.0) };
                                break;
                            }
                            WidgetControlMsg::CachedAssets { hashes } => {
                                if let Ok(mut guard) = reader_display.lock() {
                                    guard.state.status_text =
                                        format!("{} cached assets", hashes.len());
                                    push_state(&reader_handle, &guard.state);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                DataChannel::NavData => {
                    if let Ok(nav) = serde_json::from_slice::<NavPayload>(&pkt.payload) {
                        if let Ok(mut guard) = reader_display.lock() {
                            if let Some(t) = nav.title {
                                guard.state.title = t;
                            }
                            if let Some(s) = nav.subtitle {
                                guard.state.subtitle = s;
                            }
                            if let Some(m) = nav.maneuver {
                                guard.state.maneuver = m;
                            }
                            if let Some(d) = nav.distance_m {
                                guard.state.distance_text = format!("{d} m");
                            }
                            if let Some(deg) = nav.heading_deg {
                                guard.state.arrow = heading_to_arrow(deg).to_owned();
                            }
                            if let Some(a) = nav.accent {
                                guard.state.accent_color = a;
                            }
                            guard.state.nav_seq = nav.seq.unwrap_or(guard.state.nav_seq + 1);
                            guard.state.status_text = "NavData Live".to_owned();
                            push_state(&reader_handle, &guard.state);
                        }
                    }
                }
                DataChannel::Asset => {
                    if let Ok(mut guard) = reader_display.lock() {
                        guard.state.asset_chunks += 1;
                        guard.state.asset_bytes += pkt.payload.len() as u64;
                        guard.state.status_text = format!(
                            "Asset #{} ({} B)",
                            guard.state.asset_chunks,
                            pkt.payload.len()
                        );
                        push_state(&reader_handle, &guard.state);
                    }
                }
            }
        }
    });

    let ready_ctx = Box::new(ReadyCtx {
        chan_fd: chan_fd.as_raw_fd(),
        handle: Arc::clone(&handle),
        display: Arc::clone(&display),
    });
    let ready_ptr = Box::into_raw(ready_ctx) as *mut c_void;

    let prog = CString::new("starship-example-widget").unwrap();
    let mut ptrs = [prog.as_ptr() as *mut c_char, std::ptr::null_mut()];
    let code = unsafe { widget_run_qt(1, ptrs.as_mut_ptr(), handle.0, on_qt_ready, ready_ptr) };

    unsafe {
        drop(Box::from_raw(ready_ptr as *mut ReadyCtx));
        widget_model_destroy(handle.0);
    }
    if code != 0 {
        process::exit(code);
    }
}
