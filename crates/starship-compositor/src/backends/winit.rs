use anyhow::{Context, Result};
use smithay::{
    backend::{
        egl::EGLDevice,
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputEvent,
            KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, TouchEvent,
        },
        renderer::{
            damage::OutputDamageTracker,
            element::{
                solid::SolidColorRenderElement,
                surface::WaylandSurfaceRenderElement,
                utils::CropRenderElement,
                AsRenderElements, Element, Id, Kind, RenderElement,
            },
            gles::{GlesError, GlesFrame, GlesRenderer},
            utils::CommitCounter,
            ImportDma,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend, WinitInput},
    },
    input::{
        keyboard::FilterResult,
        pointer::{AxisFrame, ButtonEvent, MotionEvent as PointerMotionEvent},
        touch::{DownEvent, MotionEvent as TouchMotionEvent, UpEvent},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::EventLoop,
    reexports::wayland_server::Resource,
    utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform, SERIAL_COUNTER},
    wayland::{dmabuf::DmabufFeedbackBuilder, socket::ListeningSocketSource},
};
use starship_common::{
    launch::{AppletRole, WIDGET_CTL_SOCKET},
    widget_ctl::{
        drain_ctl_commands, recv_with_fds, CompositorCtlEvent, DecodedCtlCmd,
    },
};
use std::{
    collections::{hash_map::Entry, HashMap, VecDeque},
    env, fs,
    io::{self, Write},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::{
        fs::MetadataExt,
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::Arc,
    time::Duration,
};
use tracing::{error, info, warn};

use crate::state::{ClientState, Starship};

const FRAME_TIME_MS: u64 = 16;

/// Render element enum that can hold solid colors, wayland surfaces, or cropped widget surfaces
pub enum CompositorRenderElement {
    Solid(SolidColorRenderElement),
    Surface(Box<WaylandSurfaceRenderElement<GlesRenderer>>),
    CroppedSurface(Box<CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>),
}

impl Element for CompositorRenderElement {
    fn id(&self) -> &smithay::backend::renderer::element::Id {
        match self {
            CompositorRenderElement::Solid(e) => e.id(),
            CompositorRenderElement::Surface(e) => e.id(),
            CompositorRenderElement::CroppedSurface(e) => e.id(),
        }
    }

    fn current_commit(&self) -> smithay::backend::renderer::utils::CommitCounter {
        match self {
            CompositorRenderElement::Solid(e) => e.current_commit(),
            CompositorRenderElement::Surface(e) => e.current_commit(),
            CompositorRenderElement::CroppedSurface(e) => e.current_commit(),
        }
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        match self {
            CompositorRenderElement::Solid(e) => e.geometry(scale),
            CompositorRenderElement::Surface(e) => e.geometry(scale),
            CompositorRenderElement::CroppedSurface(e) => e.geometry(scale),
        }
    }

    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        match self {
            CompositorRenderElement::Solid(e) => e.src(),
            CompositorRenderElement::Surface(e) => e.src(),
            CompositorRenderElement::CroppedSurface(e) => e.src(),
        }
    }

    fn transform(&self) -> Transform {
        match self {
            CompositorRenderElement::Solid(e) => e.transform(),
            CompositorRenderElement::Surface(e) => e.transform(),
            CompositorRenderElement::CroppedSurface(e) => e.transform(),
        }
    }

    fn kind(&self) -> Kind {
        match self {
            CompositorRenderElement::Solid(e) => e.kind(),
            CompositorRenderElement::Surface(e) => e.kind(),
            CompositorRenderElement::CroppedSurface(e) => e.kind(),
        }
    }
}

impl RenderElement<GlesRenderer> for CompositorRenderElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        match self {
            CompositorRenderElement::Solid(e) => <SolidColorRenderElement as RenderElement<
                GlesRenderer,
            >>::draw(
                e, frame, src, dst, damage, opaque_regions
            ),
            CompositorRenderElement::Surface(e) => {
                <WaylandSurfaceRenderElement<GlesRenderer> as RenderElement<GlesRenderer>>::draw(
                    e,
                    frame,
                    src,
                    dst,
                    damage,
                    opaque_regions,
                )
            }
            CompositorRenderElement::CroppedSurface(e) => <CropRenderElement<
                WaylandSurfaceRenderElement<GlesRenderer>,
            > as RenderElement<GlesRenderer>>::draw(
                e,
                frame,
                src,
                dst,
                damage,
                opaque_regions,
            ),
        }
    }
}

impl From<SolidColorRenderElement> for CompositorRenderElement {
    fn from(e: SolidColorRenderElement) -> Self {
        CompositorRenderElement::Solid(e)
    }
}

impl From<WaylandSurfaceRenderElement<GlesRenderer>> for CompositorRenderElement {
    fn from(e: WaylandSurfaceRenderElement<GlesRenderer>) -> Self {
        CompositorRenderElement::Surface(Box::new(e))
    }
}

impl From<CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>
    for CompositorRenderElement
{
    fn from(e: CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>) -> Self {
        CompositorRenderElement::CroppedSurface(Box::new(e))
    }
}

fn bind_widget_ctl(runtime: &Path) -> Result<UnixListener> {
    let ctl_path = runtime.join(WIDGET_CTL_SOCKET);
    match fs::remove_file(&ctl_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        res => res.context("remove stale widget-ctl socket")?,
    }
    let listener = UnixListener::bind(&ctl_path).context("bind widget-ctl socket")?;
    fs::set_permissions(&ctl_path, fs::Permissions::from_mode(0o600))
        .context("restrict widget-ctl socket permissions")?;
    listener
        .set_nonblocking(true)
        .context("set widget-ctl listener nonblocking")?;
    Ok(listener)
}

struct CtlState {
    stream: Option<UnixStream>,
    rx_buf: Vec<u8>,
    rx_fds: VecDeque<OwnedFd>,
    decoded: VecDeque<DecodedCtlCmd>,
}

impl Default for CtlState {
    fn default() -> Self {
        Self {
            stream: None,
            rx_buf: Vec::new(),
            rx_fds: VecDeque::new(),
            decoded: VecDeque::new(),
        }
    }
}

fn poll_widget_ctl(
    listener: &UnixListener,
    ctl: &mut CtlState,
    state: &mut Starship,
) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(err) = stream.set_nonblocking(true) {
                    warn!(%err, "Failed to set widget-ctl client nonblocking");
                } else {
                    ctl.stream = Some(stream);
                    ctl.rx_buf.clear();
                    ctl.rx_fds.clear();
                    ctl.decoded.clear();
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
            Err(err) => {
                warn!(%err, "widget-ctl accept failed");
                break;
            }
        }
    }

    let mut drop_stream = false;
    if let Some(stream) = ctl.stream.as_mut() {
        let mut buf = [0u8; 512];
        loop {
            match recv_with_fds(stream.as_raw_fd(), &mut buf) {
                Ok((0, _)) => {
                    drop_stream = true;
                    break;
                }
                Ok((n, fds)) => {
                    ctl.rx_buf.extend_from_slice(&buf[..n]);
                    ctl.rx_fds.extend(fds);
                    if let Err(err) = drain_ctl_commands(&mut ctl.rx_buf, &mut ctl.decoded) {
                        warn!(%err, "Invalid widget-ctl command framing");
                        drop_stream = true;
                        break;
                    }
                    while let Some(cmd) = ctl.decoded.pop_front() {
                        match cmd {
                            DecodedCtlCmd::AttachWidget => {
                                if let Some(fd) = ctl.rx_fds.pop_front() {
                                    state.detach_widget(false);
                                    let widget_stream = UnixStream::from(fd);
                                    let data = ClientState {
                                        role: AppletRole::ClusterWidget,
                                        app_id: None,
                                        compositor_state: Default::default(),
                                    };
                                    match state
                                        .display_handle
                                        .insert_client(widget_stream, Arc::new(data))
                                    {
                                        Ok(client) => {
                                            state.widget_client = Some(client);
                                            state.widget_attached = true;
                                            state.widget_presented_pid = None;
                                            info!("Attached ephemeral ClusterWidget client");
                                        }
                                        Err(err) => {
                                            warn!(%err, "Failed to insert ClusterWidget client");
                                            state
                                                .pending_widget_events
                                                .push(CompositorCtlEvent::Disconnected);
                                        }
                                    }
                                } else {
                                    warn!("AttachWidget missing socket FD");
                                }
                            }
                            DecodedCtlCmd::DetachWidget => {
                                state.detach_widget(false);
                            }
                            DecodedCtlCmd::AttachApp { app_id } => {
                                if let Some(fd) = ctl.rx_fds.pop_front() {
                                    state.detach_app(&app_id);
                                    let app_stream = UnixStream::from(fd);
                                    let data = ClientState {
                                        role: AppletRole::MainContent,
                                        app_id: Some(app_id.clone()),
                                        compositor_state: Default::default(),
                                    };
                                    match state
                                        .display_handle
                                        .insert_client(app_stream, Arc::new(data))
                                    {
                                        Ok(client) => {
                                            state.main_app_clients.insert(app_id.clone(), client);
                                            if state.active_app_id.is_none() {
                                                state.set_active_app(app_id.clone());
                                            }
                                            info!(%app_id, "Attached MainContent app Wayland socket");
                                        }
                                        Err(err) => {
                                            warn!(%app_id, %err, "Failed to insert MainContent app client");
                                        }
                                    }
                                } else {
                                    warn!(%app_id, "AttachApp missing socket FD");
                                }
                            }
                            DecodedCtlCmd::SetActiveApp { app_id } => {
                                state.set_active_app(app_id);
                            }
                            DecodedCtlCmd::DetachApp { app_id } => {
                                state.detach_app(&app_id);
                            }
                            DecodedCtlCmd::SetAppPid { app_id, pid } => {
                                if pid > 0 {
                                    state.main_app_pids.insert(app_id, pid as i32);
                                }
                            }
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => {
                    warn!(%err, "widget-ctl read failed");
                    drop_stream = true;
                    break;
                }
            }
        }
    }
    if drop_stream {
        ctl.stream = None;
        ctl.rx_buf.clear();
        ctl.rx_fds.clear();
        ctl.decoded.clear();
    }
}

fn flush_widget_ctl_events(ctl_stream: &mut Option<UnixStream>, state: &mut Starship) {
    if state.pending_widget_events.is_empty() {
        return;
    }
    let Some(stream) = ctl_stream.as_mut() else {
        state.pending_widget_events.clear();
        return;
    };
    let events: Vec<_> = state.pending_widget_events.drain(..).collect();
    for event in events {
        if let Err(err) = stream.write_all(&event.encode()) {
            warn!(%err, "Failed to write widget-ctl event");
            *ctl_stream = None;
            break;
        }
    }
}

/// Run the compositor with the winit backend
pub fn run() -> Result<()> {
    let runtime = env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is required")?;
    let runtime = Path::new(&runtime);
    let profile = env::var("STARSHIP_PROFILE").context("Start the compositor through starshipd")?;
    let title = format!("Starship {profile}");
    // Create the event loop
    let mut event_loop: EventLoop<Starship> =
        EventLoop::try_new().context("Failed to create event loop")?;

    // Create the Wayland display
    let mut display = smithay::reexports::wayland_server::Display::<Starship>::new()
        .context("Failed to create Wayland display")?;
    let display_handle = display.handle();

    // Create winit backend
    let (mut backend, mut winit_event_loop) = winit::init::<GlesRenderer>()
        .map_err(|e| anyhow::anyhow!("Failed to initialize winit backend: {:?}", e))?;

    let window = backend.window();
    window.set_title(&title);
    let windowed = env::var_os("STARSHIP_WINDOWED").as_deref() == Some("1".as_ref());
    window.set_maximized(!windowed);
    window.set_decorations(windowed);

    info!(windowed, "Winit backend initialized");

    // Create compositor state
    let mut state = Starship::new(display_handle.clone(), profile == "infotainment");

    let software = env::var_os("LIBGL_ALWAYS_SOFTWARE").as_deref() == Some("1".as_ref());
    if !software {
        let egl_display = backend.renderer().egl_context().display();
        let render_dev = EGLDevice::device_for_display(egl_display)
            .ok()
            .and_then(|dev| {
                dev.render_device_path()
                    .or_else(|_| dev.drm_device_path())
                    .ok()
            })
            .and_then(|path| fs::metadata(&path).ok().map(|meta| (path, meta.rdev())));
        let formats = backend.renderer().dmabuf_formats();
        if formats.iter().next().is_some() {
            if let Some((path, rdev)) = render_dev {
                match DmabufFeedbackBuilder::new(rdev as _, formats).build() {
                    Ok(feedback) => {
                        let global = state
                            .dmabuf_state
                            .create_global_with_default_feedback::<Starship>(
                                &display_handle,
                                &feedback,
                            );
                        state.dmabuf_global = Some(global);
                        info!(device = %path.display(), "Initialized linux-dmabuf with feedback");
                    }
                    Err(err) => warn!(%err, "Failed to build dmabuf feedback"),
                }
            } else {
                let global = state
                    .dmabuf_state
                    .create_global::<Starship>(&display_handle, formats);
                state.dmabuf_global = Some(global);
                info!("Initialized linux-dmabuf (v3)");
            }
        }
    }

    // Create the output (represents the display)
    let output = Output::new(
        "winit".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Starship".into(),
            model: "Winit".into(),
        },
    );

    // Set initial transform (Flipped180 for OpenGL's bottom-left origin)
    output.change_current_state(None, Some(Transform::Flipped180), None, None);

    // Create the wl_output global so clients can see output info
    let _output_global = output.create_global::<Starship>(&display_handle);

    state.set_output(output.clone());

    // Read any immediately available size; later maximize/resize events are handled in the loop.
    let initial_size = backend.window().inner_size();
    let mut final_w = initial_size.width as i32;
    let mut final_h = initial_size.height as i32;
    winit_event_loop.dispatch_new_events(|event| {
        if let WinitEvent::Resized { size, .. } = event {
            info!(w = size.w, h = size.h, "Initial window size detected");
            final_w = size.w;
            final_h = size.h;
        }
    });
    if final_w <= 0 || final_h <= 0 {
        final_w = 1280;
        final_h = 800;
    }

    // Set the initial output mode; WinitEvent::Resized updates it if the WM resizes/maximizes.
    let mut output_size: Size<i32, Logical> = (final_w, final_h).into();
    let mode = Mode {
        size: (final_w, final_h).into(),
        refresh: 60_000,
    };
    output.change_current_state(Some(mode), None, None, None);
    output.set_preferred(mode);

    info!(w = final_w, h = final_h, "Using initial screen dimensions");

    // Create damage tracker for efficient rendering
    let mut damage_tracker = OutputDamageTracker::from_output(&output);

    for role in AppletRole::ALL {
        let socket = ListeningSocketSource::with_name(role.name())
            .with_context(|| format!("listen for {} applets", role.name()))?;
        event_loop
            .handle()
            .insert_source(socket, move |stream, _, state| {
                let data = ClientState {
                    role,
                    app_id: None,
                    compositor_state: Default::default(),
                };
                if let Err(error) = state.display_handle.insert_client(stream, Arc::new(data)) {
                    warn!(?role, %error, "Could not add Wayland client");
                }
            })
            .context("register applet listener")?;
    }

    let widget_ctl_listener = bind_widget_ctl(runtime)?;
    let mut widget_ctl_state = CtlState::default();

    state.backend = Some(backend);

    let error_elements: HashMap<_, _> = AppletRole::ALL
        .into_iter()
        .map(|role| (role, Id::new()))
        .collect();
    let mut presented = HashMap::new();
    let mut failures = HashMap::new();

    // Main event loop
    let mut running = true;
    while running {
        poll_widget_ctl(&widget_ctl_listener, &mut widget_ctl_state, &mut state);

        // Dispatch winit events
        winit_event_loop.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                info!(w = size.w, h = size.h, "Window resized");
                output_size = (size.w, size.h).into();
                let mode = Mode {
                    size,
                    refresh: 60_000,
                };
                output.change_current_state(Some(mode), None, None, None);
                output.set_preferred(mode);
                state.layout_windows();
            }
            WinitEvent::Input(event) => {
                handle_input_event(&mut state, event, output_size);
            }
            WinitEvent::Focus(_) => {}
            WinitEvent::Redraw => {
                // Request redraw - handled in render_frame below
            }
            WinitEvent::CloseRequested => {
                info!("Close requested");
                running = false;
            }
        });

        if !running {
            break;
        }

        display
            .dispatch_clients(&mut state)
            .context("dispatch Wayland clients")?;

        let mut title_changed = false;
        for role in AppletRole::ALL {
            match failures.entry(role) {
                Entry::Vacant(entry) => match fs::read_to_string(role.failure(runtime)) {
                    Ok(message) if !message.is_empty() => {
                        error!(?role, %message, "Applet retries exhausted");
                        entry.insert(message);
                        title_changed = true;
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).context("read applet failure"),
                },
                Entry::Occupied(entry) => {
                    if !role.failure(runtime).exists() {
                        entry.remove();
                        title_changed = true;
                    }
                }
            }
        }
        if title_changed {
            let messages = AppletRole::ALL
                .iter()
                .filter_map(|role| failures.get(role))
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" | ");
            let window = state
                .backend
                .as_ref()
                .expect("winit backend initialized")
                .window();
            if messages.is_empty() {
                window.set_title(&title);
            } else {
                window.set_title(&format!("{title} — {messages}"));
            }
        }

        let mut backend = state.backend.take().expect("winit backend initialized");
        let visible = render_frame(
            &mut backend,
            &mut state,
            &output,
            &mut damage_tracker,
            &failures,
            &error_elements,
        );
        state.backend = Some(backend);
        let visible = visible.context("present compositor frame")?;
        for role in AppletRole::ALL {
            if let Some(pid) = visible.get(&role) {
                if presented.get(&role) != Some(pid) {
                    fs::write(role.presented(runtime), pid.to_string())
                        .context("report presented applet")?;
                }
            }
        }
        if let Some(&pid) = visible.get(&AppletRole::ClusterWidget) {
            if state.widget_presented_pid != Some(pid) && pid > 0 {
                state.widget_presented_pid = Some(pid);
                state
                    .pending_widget_events
                    .push(CompositorCtlEvent::Presented(pid as u32));
            }
        }
        if let (Some(active_id), Some(&pid)) = (
            state.active_app_id.as_ref(),
            visible.get(&AppletRole::MainContent),
        ) {
            let entry = (active_id.clone(), pid);
            if pid > 0 && state.last_app_presented.as_ref() != Some(&entry) {
                state.last_app_presented = Some(entry);
                state
                    .pending_widget_events
                    .push(CompositorCtlEvent::AppPresented(pid as u32));
            }
        }
        flush_widget_ctl_events(&mut widget_ctl_state.stream, &mut state);
        presented = visible;
        display.flush_clients().context("flush Wayland clients")?;
        event_loop
            .dispatch(Some(Duration::from_millis(FRAME_TIME_MS)), &mut state)
            .context("dispatch compositor event loop")?;
    }

    info!("Compositor shutdown complete");
    Ok(())
}

fn handle_input_event(
    state: &mut Starship,
    event: InputEvent<WinitInput>,
    output_size: Size<i32, Logical>,
) {
    match event {
        InputEvent::Keyboard { event } => {
            if let Some(keyboard) = state.seat.get_keyboard() {
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.input::<(), _>(
                    state,
                    event.key_code(),
                    event.state(),
                    serial,
                    event.time_msec(),
                    |_, _, _| FilterResult::Forward,
                );
            }
        }
        InputEvent::PointerMotionAbsolute { event } => {
            if let Some(pointer) = state.seat.get_pointer() {
                let pos = event.position_transformed(output_size);
                let under = state.surface_under(pos);
                let serial = SERIAL_COUNTER.next_serial();
                pointer.motion(
                    state,
                    under,
                    &PointerMotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(state);
            }
        }
        InputEvent::PointerButton { event } => {
            let serial = SERIAL_COUNTER.next_serial();
            if let Some(pointer) = state.seat.get_pointer() {
                let pos = pointer.current_location();
                let under = state.surface_under(pos);
                if event.state() == ButtonState::Pressed {
                    let surface = under.as_ref().map(|(surface, _)| surface.clone());
                    if let Some(keyboard) = state.seat.get_keyboard() {
                        keyboard.set_focus(state, surface, serial);
                    }
                }
                if pointer.current_focus().is_none() {
                    pointer.motion(
                        state,
                        under,
                        &PointerMotionEvent {
                            location: pos,
                            serial,
                            time: event.time_msec(),
                        },
                    );
                }
                pointer.button(
                    state,
                    &ButtonEvent {
                        button: event.button_code(),
                        state: event.state(),
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(state);
            }
        }
        InputEvent::PointerAxis { event } => {
            if let Some(pointer) = state.seat.get_pointer() {
                let source = event.source();
                let horizontal_amount = event.amount(Axis::Horizontal).unwrap_or_else(|| {
                    event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.0
                });
                let vertical_amount = event.amount(Axis::Vertical).unwrap_or_else(|| {
                    event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.0
                });
                let horizontal_v120 = event.amount_v120(Axis::Horizontal);
                let vertical_v120 = event.amount_v120(Axis::Vertical);

                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                if horizontal_amount != 0.0 {
                    frame = frame.value(Axis::Horizontal, horizontal_amount);
                    if let Some(v120) = horizontal_v120 {
                        frame = frame.v120(Axis::Horizontal, v120 as i32);
                    }
                } else if source == AxisSource::Finger {
                    frame = frame.stop(Axis::Horizontal);
                }
                if vertical_amount != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical_amount);
                    if let Some(v120) = vertical_v120 {
                        frame = frame.v120(Axis::Vertical, v120 as i32);
                    }
                } else if source == AxisSource::Finger {
                    frame = frame.stop(Axis::Vertical);
                }
                pointer.axis(state, frame);
                pointer.frame(state);
            }
        }
        InputEvent::TouchDown { event } => {
            // Smithay's winit TouchEvent normalizes position.y by width; global_position gives exact window pixels.
            let location: Point<f64, Logical> = (
                event.x().clamp(0.0, output_size.w.max(0) as f64),
                event.y().clamp(0.0, output_size.h.max(0) as f64),
            )
                .into();
            let under = state.surface_under(location);
            let serial = SERIAL_COUNTER.next_serial();
            let focus_surface = under.as_ref().map(|(surface, _)| surface.clone());
            if let Some(keyboard) = state.seat.get_keyboard() {
                keyboard.set_focus(state, focus_surface, serial);
            }
            if let Some(touch) = state.seat.get_touch() {
                touch.down(
                    state,
                    under,
                    &DownEvent {
                        slot: event.slot(),
                        location,
                        serial,
                        time: event.time_msec(),
                    },
                );
                touch.frame(state);
            }
        }
        InputEvent::TouchMotion { event } => {
            let location: Point<f64, Logical> = (
                event.x().clamp(0.0, output_size.w.max(0) as f64),
                event.y().clamp(0.0, output_size.h.max(0) as f64),
            )
                .into();
            let under = state.surface_under(location);
            if let Some(touch) = state.seat.get_touch() {
                touch.motion(
                    state,
                    under,
                    &TouchMotionEvent {
                        slot: event.slot(),
                        location,
                        time: event.time_msec(),
                    },
                );
                touch.frame(state);
            }
        }
        InputEvent::TouchUp { event } => {
            if let Some(touch) = state.seat.get_touch() {
                touch.up(
                    state,
                    &UpEvent {
                        slot: event.slot(),
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                    },
                );
                touch.frame(state);
            }
        }
        InputEvent::TouchCancel { .. } => {
            if let Some(touch) = state.seat.get_touch() {
                touch.cancel(state);
            }
        }
        _ => {}
    }
}

fn render_frame(
    backend: &mut WinitGraphicsBackend<GlesRenderer>,
    state: &mut Starship,
    output: &Output,
    damage_tracker: &mut OutputDamageTracker,
    failures: &HashMap<AppletRole, String>,
    error_elements: &HashMap<AppletRole, Id>,
) -> Result<HashMap<AppletRole, i32>> {
    let (renderer, mut frame) = backend.bind().context("bind renderer")?;
    let mut render_elements = Vec::new();
    let mut widget_elements = Vec::new();
    let mut visible = HashMap::new();

    for role in failures.keys() {
        if role.is_widget() {
            continue;
        }
        let geometry = state.role_geometry(*role).to_physical_precise_round(1.0);
        render_elements.push(CompositorRenderElement::Solid(
            SolidColorRenderElement::new(
                error_elements[role].clone(),
                geometry,
                CommitCounter::default(),
                [0.64, 0.04, 0.08, 1.0],
                Kind::Unspecified,
            ),
        ));
    }

    let widget_clip = state
        .role_geometry(AppletRole::ClusterWidget)
        .to_physical_precise_round(1.0);

    for window in state.space.elements().rev() {
        let Some(toplevel) = window.toplevel() else {
            continue;
        };
        let surface = toplevel.wl_surface();
        let Some(&role) = state.window_roles.get(&surface.id()) else {
            continue;
        };
        if !role.is_widget() && failures.contains_key(&role) {
            continue;
        }
        if !state.is_window_visible(surface, role) {
            continue;
        }
        let location = state.space.element_location(window).unwrap_or_default();
        let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = window.render_elements(
            renderer,
            location.to_physical_precise_round(1.0),
            Scale::from(1.0),
            1.0,
        );
        if role.is_widget() {
            let cropped: Vec<_> = elements
                .into_iter()
                .filter_map(|elem| CropRenderElement::from_element(elem, Scale::from(1.0), widget_clip))
                .collect();
            if !cropped.is_empty() {
                if let Some(credentials) = surface
                    .client()
                    .and_then(|client| client.get_credentials(&state.display_handle).ok())
                {
                    visible.entry(role).or_insert(credentials.pid);
                }
            }
            widget_elements.extend(cropped.into_iter().map(CompositorRenderElement::from));
        } else {
            if !elements.is_empty() {
                let reported_pid = state
                    .window_app_ids
                    .get(&surface.id())
                    .and_then(|app_id| state.main_app_pids.get(app_id).copied())
                    .or_else(|| {
                        surface
                            .client()
                            .and_then(|client| client.get_credentials(&state.display_handle).ok())
                            .map(|credentials| credentials.pid)
                    });
                if let Some(pid) = reported_pid {
                    visible.entry(role).or_insert(pid);
                }
            }
            render_elements.extend(elements.into_iter().map(CompositorRenderElement::from));
        }
    }

    // Ephemeral widgets always render underneath all trusted system surfaces.
    render_elements.extend(widget_elements);

    damage_tracker.render_output(
        renderer,
        &mut frame,
        0,
        &render_elements,
        [0.05, 0.07, 0.09, 1.0],
    )?;
    drop(frame);
    backend.submit(None).context("submit frame")?;

    let time = state.clock.now();
    for window in state.space.elements() {
        window.send_frame(output, time, Some(Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    }
    Ok(visible)
}
