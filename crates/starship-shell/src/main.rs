use starship_protocol::{
    protostar::{Reading, WriteMode},
    vehicle_ipc::{checked_length, decode, encode, Request, Response, State, LOCAL_SOCKET},
    vehicle_signals::{ChassisSignal, EngineSignal, SecuritySignal, VehicleSignal, VehicleValue},
    widget_ipc::{
        checked_presentation_length, decode_presentation_body, encode_shell_report, CardPayload,
        ClusterPresentation, FramePayload, ShellReport, SlotGeometry,
    },
};
use std::{
    env,
    ffi::{c_char, c_int, c_void, CString},
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

const FEED_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
const WIDGET_STATE_SOCKET_ENV: &str = "STARSHIP_CLUSTER_WIDGET_STATE_SOCKET";
const CLUSTER_QML_BYTES: &[u8] = include_bytes!("../qml/cluster.qml");
const ALLO_FONT_BYTES: &[u8] = include_bytes!("../assets/Allo_Variable.ttf");

#[repr(C)]
struct ClusterModelHandle {
    _private: [u8; 0],
}

type ClusterSlotGeometryFn =
    extern "C" fn(ctx: *mut c_void, logical_width: u32, logical_height: u32, scale_x100: u16);

extern "C" {
    fn cluster_model_create() -> *mut ClusterModelHandle;
    fn cluster_model_set_geometry_callback(
        handle: *mut ClusterModelHandle,
        cb: ClusterSlotGeometryFn,
        ctx: *mut c_void,
    );
    fn cluster_model_update(
        handle: *mut ClusterModelHandle,
        feed_status: *const c_char,
        adapter: *const c_char,
        details: *const c_char,
        capabilities: *const c_char,
        speed: *const c_char,
        speed_kmh: f64,
        speed_valid: bool,
        speed_stale: bool,
        door: *const c_char,
        door_open: bool,
        rpm: *const c_char,
        driver_lock: *const c_char,
    ) -> bool;
    fn cluster_model_set_widget_idle(handle: *mut ClusterModelHandle) -> bool;
    fn cluster_model_set_widget_card(
        handle: *mut ClusterModelHandle,
        widget_id: *const c_char,
        card_kind: *const c_char,
        card_json: *const c_char,
    ) -> bool;
    fn cluster_model_set_widget_frame(
        handle: *mut ClusterModelHandle,
        widget_id: *const c_char,
        width: u32,
        height: u32,
        format: u8,
        data: *const u8,
        data_len: usize,
    ) -> bool;
    fn cluster_run_qt(
        argc: c_int,
        argv: *mut *mut c_char,
        handle: *mut ClusterModelHandle,
        qml_data: *const u8,
        qml_len: usize,
        font_data: *const u8,
        font_len: usize,
    ) -> c_int;
    fn cluster_model_destroy(handle: *mut ClusterModelHandle);
}

struct ModelBridge {
    ptr: *mut ClusterModelHandle,
}

unsafe impl Send for ModelBridge {}
unsafe impl Sync for ModelBridge {}

impl ModelBridge {
    fn new() -> Self {
        let ptr = unsafe { cluster_model_create() };
        assert!(!ptr.is_null(), "cluster_model_create returned null");
        Self { ptr }
    }

    fn update(&self, view: &ClusterView) -> bool {
        let c_feed = to_cstring(&view.feed_status);
        let c_adapter = to_cstring(&view.adapter);
        let c_details = to_cstring(&view.details);
        let c_caps = to_cstring(&view.capabilities);
        let c_speed = to_cstring(&view.speed);
        let c_door = to_cstring(&view.door);
        let c_rpm = to_cstring(&view.rpm);
        let c_lock = to_cstring(&view.driver_lock);

        unsafe {
            cluster_model_update(
                self.ptr,
                c_feed.as_ptr(),
                c_adapter.as_ptr(),
                c_details.as_ptr(),
                c_caps.as_ptr(),
                c_speed.as_ptr(),
                view.speed_kmh,
                view.speed_valid,
                view.speed_stale,
                c_door.as_ptr(),
                view.door_open,
                c_rpm.as_ptr(),
                c_lock.as_ptr(),
            )
        }
    }

    fn set_widget_idle(&self) -> bool {
        unsafe { cluster_model_set_widget_idle(self.ptr) }
    }

    fn set_widget_card(&self, widget_id: &str, card: &CardPayload) -> bool {
        let Ok(json) = card.to_json_string() else {
            return true;
        };
        let c_id = to_cstring(widget_id);
        let c_kind = to_cstring(card.kind_name());
        let c_json = to_cstring(&json);
        unsafe {
            cluster_model_set_widget_card(
                self.ptr,
                c_id.as_ptr(),
                c_kind.as_ptr(),
                c_json.as_ptr(),
            )
        }
    }

    fn set_widget_frame(&self, widget_id: &str, frame: &FramePayload) -> bool {
        let c_id = to_cstring(widget_id);
        unsafe {
            cluster_model_set_widget_frame(
                self.ptr,
                c_id.as_ptr(),
                frame.width,
                frame.height,
                frame.format.to_u8(),
                frame.data.as_ptr(),
                frame.data.len(),
            )
        }
    }

    fn run_qt(&self) -> i32 {
        let c_args: Vec<CString> = env::args().map(|arg| to_cstring(&arg)).collect();
        let mut ptrs: Vec<*mut c_char> = c_args
            .iter()
            .map(|arg| arg.as_ptr() as *mut c_char)
            .collect();
        unsafe {
            cluster_run_qt(
                ptrs.len() as c_int,
                ptrs.as_mut_ptr(),
                self.ptr,
                CLUSTER_QML_BYTES.as_ptr(),
                CLUSTER_QML_BYTES.len(),
                ALLO_FONT_BYTES.as_ptr(),
                ALLO_FONT_BYTES.len(),
            )
        }
    }
}

impl Drop for ModelBridge {
    fn drop(&mut self) {
        unsafe { cluster_model_destroy(self.ptr) };
    }
}

fn to_cstring(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new(s.replace('\0', "")).unwrap())
}

struct ClusterView {
    feed_status: String,
    adapter: String,
    details: String,
    capabilities: String,
    speed: String,
    speed_kmh: f64,
    speed_valid: bool,
    speed_stale: bool,
    door: String,
    door_open: bool,
    rpm: String,
    driver_lock: String,
}

fn format_snapshot(snapshot: Option<State>) -> ClusterView {
    let feed_status = match &snapshot {
        None => "Disconnected from vehicled",
        Some(state) if !state.cluster_connected => "Vehicle feed unavailable",
        Some(state) if state.source_ready => "Vehicle source ready",
        Some(_) => "Vehicle source unavailable",
    }
    .to_owned();
    let snapshot = snapshot.unwrap_or_default();

    let (adapter, details) = if let Some(manifest) = &snapshot.adapter {
        let mode = match manifest.write_mode {
            WriteMode::ListenOnly => "Listen-only",
            WriteMode::Enabled => "Adapter reports write support",
        };
        (
            manifest.adapter.name.clone(),
            format!(
                "ProtoStar {} · {} · firmware {} · {mode}",
                manifest.protocol_version,
                manifest.adapter.profile,
                manifest.adapter.firmware_version,
            ),
        )
    } else {
        (
            if snapshot.adapter_connected {
                "Adapter connected"
            } else {
                "Adapter disconnected"
            }
            .to_owned(),
            String::new(),
        )
    };

    let capabilities = snapshot
        .signals
        .keys()
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ");

    let (speed, speed_kmh, speed_valid, speed_stale) =
        match snapshot.reading(VehicleSignal::Chassis(ChassisSignal::Speed)) {
            Some(Reading::Current(VehicleValue::SpeedKmh(s))) => {
                (format!("{s:.2} km/h"), s, true, false)
            }
            Some(Reading::Stale) => ("Speed stale".to_owned(), 0.0, false, true),
            _ => ("—".to_owned(), 0.0, false, false),
        };

    let door_val = match snapshot.reading(VehicleSignal::Security(SecuritySignal::DriverDoorAjar)) {
        Some(Reading::Current(VehicleValue::DriverDoorAjar(ajar))) => Some(ajar),
        _ => None,
    };
    let door_open = door_val == Some(true);
    let door = match door_val {
        Some(true) => "Driver door open",
        Some(false) => "Driver door closed",
        None => "Door status unavailable",
    }
    .to_owned();

    let rpm = match snapshot.reading(VehicleSignal::Engine(EngineSignal::Rpm)) {
        Some(Reading::Current(VehicleValue::EngineRpm(rpm))) => format!("{rpm} rpm"),
        Some(Reading::Stale) => "Engine speed stale".to_owned(),
        _ => "Engine speed unavailable".to_owned(),
    };

    let locked = match snapshot.reading(VehicleSignal::Security(SecuritySignal::DriverDoorLocked)) {
        Some(Reading::Current(VehicleValue::DriverDoorLocked(locked))) => Some(locked),
        _ => None,
    };
    let driver_lock = match locked {
        Some(true) => "Driver door locked",
        Some(false) => "Driver door unlocked",
        None => "Driver lock unavailable",
    }
    .to_owned();

    ClusterView {
        feed_status,
        adapter,
        details,
        capabilities,
        speed,
        speed_kmh,
        speed_valid,
        speed_stale,
        door,
        door_open,
        rpm,
        driver_lock,
    }
}

fn subscribe(path: &Path, mut on_state: impl FnMut(State) -> io::Result<()>) -> io::Result<()> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(FEED_TIMEOUT))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.write_all(&encode(&Request::Subscribe)?)?;
    let mut has_snapshot = false;
    loop {
        let mut length = [0; 4];
        stream.read_exact(&mut length)?;
        let mut payload = vec![0; checked_length(u32::from_be_bytes(length))?];
        stream.read_exact(&mut payload)?;
        match decode::<Response>(&payload)? {
            Response::State { state } => {
                on_state(state)?;
                has_snapshot = true;
            }
            Response::Heartbeat if has_snapshot => {}
            Response::Denied => return Err(io::ErrorKind::PermissionDenied.into()),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected vehicle response",
                ))
            }
        }
    }
}

fn follow_vehicle(path: &Path, bridge: Arc<ModelBridge>, trace: bool) {
    let publish = |snapshot: Option<State>| {
        let view = format_snapshot(snapshot);
        if trace {
            eprintln!(
                "Cluster vehicle UI: {} | {} | {} | {} | {} | {} | {}",
                view.adapter,
                view.details,
                view.speed,
                view.door,
                view.feed_status,
                view.rpm,
                view.driver_lock,
            );
        }
        bridge.update(&view)
    };

    let mut disconnected = false;
    loop {
        let result = subscribe(path, |snapshot| {
            disconnected = false;
            if publish(Some(snapshot)) {
                Ok(())
            } else {
                Err(io::Error::other("window closed"))
            }
        });
        if !disconnected {
            if let Err(error) = result {
                if trace {
                    eprintln!(
                        "Cluster vehicle subscription at {} ended: {error}",
                        path.display()
                    );
                }
            }
            if !publish(None) {
                return;
            }
            disconnected = true;
        }
        thread::sleep(RETRY_INTERVAL);
    }
}

struct WidgetReportSink {
    latest_geometry: Mutex<Option<SlotGeometry>>,
    writer: Mutex<Option<UnixStream>>,
}

impl WidgetReportSink {
    fn new() -> Self {
        Self {
            latest_geometry: Mutex::new(None),
            writer: Mutex::new(None),
        }
    }

    fn set_writer(&self, writer: Option<UnixStream>) {
        let mut wr_guard = self.writer.lock().expect("widget report writer mutex");
        *wr_guard = writer;
        if let Some(stream) = wr_guard.as_mut() {
            if let Ok(wire) = encode_shell_report(&ShellReport::FramePresented { seq: 0 }) {
                let _ = stream.write_all(&wire);
            }
            if let Some(geom) = self
                .latest_geometry
                .lock()
                .expect("widget geometry mutex")
                .clone()
            {
                if let Ok(wire) = encode_shell_report(&ShellReport::SlotGeometry { geometry: geom })
                {
                    let _ = stream.write_all(&wire);
                }
            }
        }
    }

    fn report_geometry(&self, logical_width: u32, logical_height: u32, scale_x100: u16) {
        let geom = SlotGeometry::from_logical_and_scale(logical_width, logical_height, scale_x100);
        {
            let mut g = self.latest_geometry.lock().expect("widget geometry mutex");
            if g.as_ref() == Some(&geom) {
                return;
            }
            *g = Some(geom.clone());
        }
        if let Ok(wire) = encode_shell_report(&ShellReport::SlotGeometry { geometry: geom }) {
            let mut wr_guard = self.writer.lock().expect("widget report writer mutex");
            if let Some(stream) = wr_guard.as_mut() {
                if stream.write_all(&wire).is_err() {
                    *wr_guard = None;
                }
            }
        }
    }

    fn report_frame_presented(&self, seq: u64) {
        if let Ok(wire) = encode_shell_report(&ShellReport::FramePresented { seq }) {
            let mut wr_guard = self.writer.lock().expect("widget report writer mutex");
            if let Some(stream) = wr_guard.as_mut() {
                if stream.write_all(&wire).is_err() {
                    *wr_guard = None;
                }
            }
        }
    }
}

extern "C" fn on_slot_geometry(
    ctx: *mut c_void,
    logical_width: u32,
    logical_height: u32,
    scale_x100: u16,
) {
    if ctx.is_null() {
        return;
    }
    let sink = unsafe { &*(ctx as *const WidgetReportSink) };
    sink.report_geometry(logical_width, logical_height, scale_x100);
}

fn read_presentation_update(stream: &mut UnixStream) -> io::Result<ClusterPresentation> {
    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr)?;
    let len = checked_presentation_length(u32::from_be_bytes(hdr))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    decode_presentation_body(&body)
}

fn follow_widget_presentation(
    path: &Path,
    bridge: Arc<ModelBridge>,
    report_sink: Arc<WidgetReportSink>,
) {
    let mut active = false;
    loop {
        if let Ok(mut stream) = UnixStream::connect(path) {
            if let Ok(wr) = stream.try_clone() {
                let _ = wr.set_write_timeout(Some(Duration::from_secs(1)));
                report_sink.set_writer(Some(wr));
            }
            loop {
                match read_presentation_update(&mut stream) {
                    Ok(ClusterPresentation::Idle) => {
                        active = false;
                        if !bridge.set_widget_idle() {
                            report_sink.set_writer(None);
                            return;
                        }
                    }
                    Ok(ClusterPresentation::Card { widget_id, card }) => {
                        active = true;
                        if !bridge.set_widget_card(&widget_id, &card) {
                            report_sink.set_writer(None);
                            return;
                        }
                    }
                    Ok(ClusterPresentation::Frame { widget_id, frame }) => {
                        active = true;
                        let seq = frame.seq;
                        if !bridge.set_widget_frame(&widget_id, &frame) {
                            report_sink.set_writer(None);
                            return;
                        }
                        report_sink.report_frame_presented(seq);
                    }
                    Err(_) => break,
                }
            }
            report_sink.set_writer(None);
        }
        if active {
            active = false;
            if !bridge.set_widget_idle() {
                return;
            }
        }
        thread::sleep(RETRY_INTERVAL);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bridge = Arc::new(ModelBridge::new());
    let report_sink = Arc::new(WidgetReportSink::new());
    unsafe {
        cluster_model_set_geometry_callback(
            bridge.ptr,
            on_slot_geometry,
            Arc::as_ptr(&report_sink) as *mut c_void,
        );
    }
    let socket = env::var_os("STARSHIP_VEHICLE_LOCAL_SOCKET")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("XDG_RUNTIME_DIR").map(|runtime| PathBuf::from(runtime).join(LOCAL_SOCKET))
        });
    if let Some(path) = socket {
        let trace = env::var_os("STARSHIP_TRACE_VEHICLE_UI").is_some();
        let thread_bridge = Arc::clone(&bridge);
        thread::spawn(move || follow_vehicle(&path, thread_bridge, trace));
    } else {
        let mut view = format_snapshot(None);
        view.feed_status = "Vehicled socket unavailable".to_owned();
        bridge.update(&view);
    }
    if let Some(widget_state_socket) = env::var_os(WIDGET_STATE_SOCKET_ENV).map(PathBuf::from) {
        let thread_bridge = Arc::clone(&bridge);
        let thread_sink = Arc::clone(&report_sink);
        thread::spawn(move || {
            follow_widget_presentation(&widget_state_socket, thread_bridge, thread_sink)
        });
    }
    let code = bridge.run_qt();
    unsafe {
        cluster_model_set_geometry_callback(bridge.ptr, on_slot_geometry, std::ptr::null_mut());
    }
    if code != 0 {
        process::exit(code);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use starship_protocol::widget_ipc::FrameFormat;

    extern "C" {
        fn cluster_validate_encoded_frame_header(
            width: u32,
            height: u32,
            format: u8,
            data: *const u8,
            data_len: usize,
        ) -> bool;
    }

    fn make_png_ihdr(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(33);
        out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        out
    }

    fn make_jpeg_sof(marker: u8, width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00];
        // DHT segment must be skipped, not confused with SOF.
        out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x04, 0x00, 0x00]);
        out.extend_from_slice(&[0xff, 0xff, marker, 0x00, 0x0b, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xff, 0xd9]);
        out
    }

    #[test]
    fn cpp_pre_decode_guard_validates_png_and_jpeg_dimensions() {
        let ok_png = make_png_ihdr(128, 64);
        assert!(unsafe {
            cluster_validate_encoded_frame_header(
                128,
                64,
                FrameFormat::Png.to_u8(),
                ok_png.as_ptr(),
                ok_png.len(),
            )
        });

        // Decompression bomb: declares 1x1, actual PNG IHDR is 8192x8192.
        let bomb_png = make_png_ihdr(8192, 8192);
        assert!(!unsafe {
            cluster_validate_encoded_frame_header(
                1,
                1,
                FrameFormat::Png.to_u8(),
                bomb_png.as_ptr(),
                bomb_png.len(),
            )
        });

        // Mismatch within global cap: declares 32x32, actual PNG IHDR is 512x512.
        let mismatch_png = make_png_ihdr(512, 512);
        assert!(!unsafe {
            cluster_validate_encoded_frame_header(
                32,
                32,
                FrameFormat::Png.to_u8(),
                mismatch_png.as_ptr(),
                mismatch_png.len(),
            )
        });

        let ok_jpeg = make_jpeg_sof(0xc0, 320, 240);
        assert!(unsafe {
            cluster_validate_encoded_frame_header(
                320,
                240,
                FrameFormat::Jpeg.to_u8(),
                ok_jpeg.as_ptr(),
                ok_jpeg.len(),
            )
        });

        // Decompression bomb: declares 1x1, actual JPEG SOF is 4096x4096.
        let bomb_jpeg = make_jpeg_sof(0xc2, 4096, 4096);
        assert!(!unsafe {
            cluster_validate_encoded_frame_header(
                1,
                1,
                FrameFormat::Jpeg.to_u8(),
                bomb_jpeg.as_ptr(),
                bomb_jpeg.len(),
            )
        });

        // Mismatch within global cap: declares 64x64, actual JPEG SOF is 256x256.
        let mismatch_jpeg = make_jpeg_sof(0xc0, 256, 256);
        assert!(!unsafe {
            cluster_validate_encoded_frame_header(
                64,
                64,
                FrameFormat::Jpeg.to_u8(),
                mismatch_jpeg.as_ptr(),
                mismatch_jpeg.len(),
            )
        });
    }

    #[test]
    fn widget_pane_qml_uses_plain_text_on_all_text_elements() {
        let qml = std::str::from_utf8(CLUSTER_QML_BYTES).unwrap();
        let (_, widget_pane) = qml
            .split_once("id: widgetPane")
            .expect("cluster.qml must contain widgetPane");
        let text_blocks = widget_pane.matches("Text {").count();
        let plain_text_decls = widget_pane.matches("textFormat: Text.PlainText").count();
        assert!(text_blocks > 0);
        assert_eq!(
            text_blocks, plain_text_decls,
            "every Text element inside widgetPane must explicitly set textFormat: Text.PlainText"
        );
    }
}
