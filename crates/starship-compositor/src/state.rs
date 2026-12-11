#[cfg(feature = "winit")]
use smithay::backend::{
    renderer::{gles::GlesRenderer, ImportDma},
    winit::WinitGraphicsBackend,
};
use smithay::{
    backend::{allocator::dmabuf::Dmabuf, renderer::utils::on_commit_buffer_handler},
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_output, delegate_seat,
    delegate_shm, delegate_xdg_decoration, delegate_xdg_shell,
    desktop::{Space, Window, WindowSurfaceType},
    input::{keyboard::XkbConfig, Seat, SeatHandler, SeatState},
    output::Output,
    reexports::wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason, ObjectId},
        protocol::wl_surface::WlSurface,
        Client, DisplayHandle, Resource,
    },
    utils::{Clock, Logical, Monotonic, Point, Rectangle, SERIAL_COUNTER},
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        output::OutputHandler,
        selection::{
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            SelectionHandler,
        },
        shell::xdg::{
            decoration::{XdgDecorationHandler, XdgDecorationState},
            ToplevelSurface, XdgShellHandler, XdgShellState,
        },
        shm::{ShmHandler, ShmState},
    },
};
use starship_common::{
    launch::AppletRole,
    widget_ctl::{CompositorCtlEvent, WidgetDropCause},
};
use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};
use tracing::{debug, info, warn};

static DEFAULT_CLIENT_STATE: LazyLock<CompositorClientState> =
    LazyLock::new(CompositorClientState::default);

const MAX_WIDGET_COMMITS_PER_SEC: u32 = 240;

/// Main compositor state struct
pub struct Starship {
    /// Monotonic clock for timing
    pub clock: Clock<Monotonic>,
    /// Display handle for Wayland
    pub display_handle: DisplayHandle,

    // Wayland state
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    // Keeps the zxdg_decoration_manager_v1 global state registered.
    #[allow(dead_code)]
    pub xdg_decoration_state: XdgDecorationState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    #[cfg(feature = "winit")]
    pub backend: Option<WinitGraphicsBackend<GlesRenderer>>,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,

    /// The seat handling pointer, touch, and keyboard input for applets
    pub seat: Seat<Self>,
    /// Window management space
    pub space: Space<Window>,
    /// The output
    pub output: Option<Output>,
    pub window_roles: HashMap<ObjectId, AppletRole>,
    pub window_app_ids: HashMap<ObjectId, String>,
    pub main_app_clients: HashMap<String, Client>,
    pub main_app_pids: HashMap<String, i32>,
    pub active_app_id: Option<String>,
    pub last_app_presented: Option<(String, i32)>,
    has_quick_settings: bool,

    /// Ephemeral ClusterWidget lifecycle & anti-flood state
    pub widget_client: Option<Client>,
    pub widget_attached: bool,
    pub widget_presented_pid: Option<i32>,
    widget_commit_window_start: Instant,
    widget_commits_in_window: u32,
    pub pending_widget_events: Vec<CompositorCtlEvent>,
}

impl Starship {
    pub fn new(display_handle: DisplayHandle, has_quick_settings: bool) -> Self {
        let clock = Clock::new();

        // Initialize Wayland globals
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let dmabuf_state = DmabufState::new();
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);

        // Create the seat
        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        seat.add_keyboard(XkbConfig::default(), 200, 25)
            .expect("Failed to add keyboard");
        seat.add_pointer();
        seat.add_touch();

        // Create window space
        let space = Space::default();

        Self {
            clock,
            display_handle,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            shm_state,
            dmabuf_state,
            dmabuf_global: None,
            #[cfg(feature = "winit")]
            backend: None,
            seat_state,
            data_device_state,
            seat,
            space,
            output: None,
            window_roles: HashMap::new(),
            window_app_ids: HashMap::new(),
            main_app_clients: HashMap::new(),
            main_app_pids: HashMap::new(),
            active_app_id: None,
            last_app_presented: None,
            has_quick_settings,
            widget_client: None,
            widget_attached: false,
            widget_presented_pid: None,
            widget_commit_window_start: Instant::now(),
            widget_commits_in_window: 0,
            pending_widget_events: Vec::new(),
        }
    }

    pub fn set_output(&mut self, output: Output) {
        self.space.map_output(&output, (0, 0));
        self.output = Some(output);
    }

    pub fn role_geometry(&self, role: AppletRole) -> Rectangle<i32, Logical> {
        let (width, height) = self
            .output
            .as_ref()
            .and_then(Output::current_mode)
            .map_or((1280, 800), |mode| (mode.size.w, mode.size.h));
        let status = 80.min(height / 4);
        let settings = if self.has_quick_settings {
            240.min(height / 3)
        } else {
            0
        };
        match role {
            AppletRole::StatusBar => Rectangle::new((0, 0).into(), (width, status).into()),
            AppletRole::QuickSettings => {
                Rectangle::new((0, height - settings).into(), (width, settings).into())
            }
            AppletRole::MainContent => Rectangle::new(
                (0, status).into(),
                (width, height - status - settings).into(),
            ),
            AppletRole::ClusterWidget => {
                // Allocate the right 50% of the display width in the main zone, rendered under everything.
                let main_h = (height - status - settings).max(1);
                let left_w = width / 2;
                let widget_w = (width - left_w).max(1);
                Rectangle::new((left_w, status).into(), (widget_w, main_h).into())
            }
        }
    }

    pub fn is_window_visible(&self, surface: &WlSurface, role: AppletRole) -> bool {
        if role != AppletRole::MainContent {
            return true;
        }
        match self.window_app_ids.get(&surface.id()) {
            Some(app_id) => self.active_app_id.as_ref() == Some(app_id),
            None => self.active_app_id.is_none(),
        }
    }

    pub fn set_active_app(&mut self, app_id: String) {
        if self.active_app_id.as_ref() == Some(&app_id) {
            return;
        }
        info!(%app_id, "Switching foreground MainContent app");
        self.active_app_id = Some(app_id);
        self.last_app_presented = None;
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
    }

    pub fn detach_app(&mut self, app_id: &str) {
        let app_windows: Vec<_> = self
            .space
            .elements()
            .filter(|window| {
                window
                    .toplevel()
                    .and_then(|t| self.window_app_ids.get(&t.wl_surface().id()))
                    .is_some_and(|id| id == app_id)
            })
            .cloned()
            .collect();
        for window in app_windows {
            if let Some(toplevel) = window.toplevel() {
                toplevel.send_close();
                self.window_roles.remove(&toplevel.wl_surface().id());
                self.window_app_ids.remove(&toplevel.wl_surface().id());
            }
            self.space.unmap_elem(&window);
        }
        self.main_app_pids.remove(app_id);
        if let Some(client) = self.main_app_clients.remove(app_id) {
            client.kill(
                &self.display_handle,
                smithay::reexports::wayland_server::backend::protocol::ProtocolError {
                    code: 0,
                    object_id: 0,
                    object_interface: "wl_display".to_owned(),
                    message: "app detached".to_owned(),
                },
            );
        }
        if self.active_app_id.as_deref() == Some(app_id) {
            self.active_app_id = None;
            self.last_app_presented = None;
        }
    }

    pub fn layout_windows(&mut self) {
        let windows: Vec<_> = self.space.elements().cloned().collect();
        for window in windows {
            let Some(toplevel) = window.toplevel() else {
                continue;
            };
            if let Some(&role) = self.window_roles.get(&toplevel.wl_surface().id()) {
                let geometry = self.role_geometry(role);
                toplevel.with_pending_state(|state| state.size = Some(geometry.size));
                toplevel.send_pending_configure();
                self.space.map_element(window, geometry.loc, false);
            }
        }
    }

    pub fn detach_widget(&mut self, emit_disconnected: bool) {
        let widget_windows: Vec<_> = self
            .space
            .elements()
            .filter(|window| {
                window
                    .toplevel()
                    .and_then(|t| self.window_roles.get(&t.wl_surface().id()))
                    .is_some_and(|role| role.is_widget())
            })
            .cloned()
            .collect();
        for window in widget_windows {
            if let Some(toplevel) = window.toplevel() {
                toplevel.send_close();
                self.window_roles.remove(&toplevel.wl_surface().id());
            }
            self.space.unmap_elem(&window);
        }
        if let Some(client) = self.widget_client.take() {
            client.kill(
                &self.display_handle,
                smithay::reexports::wayland_server::backend::protocol::ProtocolError {
                    code: 0,
                    object_id: 0,
                    object_interface: "wl_display".to_owned(),
                    message: "cluster widget detached".to_owned(),
                },
            );
        }
        if self.widget_attached && emit_disconnected {
            self.pending_widget_events
                .push(CompositorCtlEvent::Disconnected);
        }
        self.widget_attached = false;
        self.widget_presented_pid = None;
        self.widget_commits_in_window = 0;
    }

    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        // Never route pointer or touch input to ephemeral ClusterWidget or background app surfaces.
        for window in self.space.elements().rev() {
            let Some(toplevel) = window.toplevel() else {
                continue;
            };
            let surface = toplevel.wl_surface();
            let Some(&role) = self.window_roles.get(&surface.id()) else {
                continue;
            };
            if role.is_widget() || !self.is_window_visible(surface, role) {
                continue;
            }
            let Some(window_loc) = self.space.element_location(window) else {
                continue;
            };
            let local_pos = pos - window_loc.to_f64();
            if let Some((hit_surface, surface_loc)) =
                window.surface_under(local_pos, WindowSurfaceType::ALL)
            {
                return Some((hit_surface, (window_loc + surface_loc).to_f64()));
            }
        }
        None
    }
}

impl CompositorHandler for Starship {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        client
            .get_data::<ClientState>()
            .map_or(&DEFAULT_CLIENT_STATE, |state| &state.compositor_state)
    }

    fn commit(&mut self, surface: &WlSurface) {
        let is_widget = surface
            .client()
            .and_then(|client| {
                client
                    .get_data::<ClientState>()
                    .map(|data| data.role.is_widget())
            })
            .unwrap_or(false);

        if is_widget {
            let now = Instant::now();
            if now.duration_since(self.widget_commit_window_start) >= Duration::from_secs(1) {
                self.widget_commit_window_start = now;
                self.widget_commits_in_window = 0;
            }
            self.widget_commits_in_window += 1;
            if self.widget_commits_in_window > MAX_WIDGET_COMMITS_PER_SEC {
                warn!("ClusterWidget exceeded commit rate ceiling; dropping client");
                self.pending_widget_events
                    .push(CompositorCtlEvent::Dropped(WidgetDropCause::CommitFlood));
                self.detach_widget(false);
                return;
            }
        }

        on_commit_buffer_handler::<Self>(surface);
        for window in self.space.elements() {
            if window
                .toplevel()
                .is_some_and(|toplevel| toplevel.wl_surface() == surface)
            {
                window.on_commit();
                break;
            }
        }
    }
}

impl BufferHandler for Starship {
    fn buffer_destroyed(
        &mut self,
        _buffer: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    ) {
    }
}

impl ShmHandler for Starship {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for Starship {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        #[cfg(feature = "winit")]
        if let Some(backend) = self.backend.as_mut() {
            if let Err(err) = backend.renderer().import_dmabuf(&dmabuf, None) {
                warn!(%err, "Failed to import client dmabuf");
                notifier.failed();
                return;
            }
            if let Err(err) = notifier.successful::<Self>() {
                warn!(%err, "Failed to confirm dmabuf import");
            }
            return;
        }
        let _ = dmabuf;
        notifier.failed();
    }
}

impl SeatHandler for Starship {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, _focused: Option<&WlSurface>) {}

    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        _image: smithay::input::pointer::CursorImageStatus,
    ) {
    }
}

impl SelectionHandler for Starship {
    type SelectionUserData = ();
}

impl DataDeviceHandler for Starship {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for Starship {}
impl ServerDndGrabHandler for Starship {}

impl OutputHandler for Starship {}

impl XdgShellHandler for Starship {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let Some((role, app_id)) = surface.wl_surface().client().and_then(|client| {
            client
                .get_data::<ClientState>()
                .map(|data| (data.role, data.app_id.clone()))
        }) else {
            return;
        };
        if role.is_widget() {
            // Only allow one widget toplevel at a time; ignore additional toplevels from the widget.
            let already_has_widget = self
                .window_roles
                .values()
                .any(|existing| existing.is_widget());
            if already_has_widget {
                warn!("ClusterWidget attempted to open a second toplevel; closing extra surface");
                surface.send_close();
                return;
            }
            self.widget_client = surface.wl_surface().client();
        }
        let geometry = self.role_geometry(role);
        surface.with_pending_state(|state| state.size = Some(geometry.size));
        surface.send_configure();
        let obj_id = surface.wl_surface().id();
        self.window_roles.insert(obj_id.clone(), role);
        if let Some(id) = app_id.as_ref() {
            self.window_app_ids.insert(obj_id, id.clone());
        }
        self.space
            .map_element(Window::new_wayland_window(surface), geometry.loc, false);
        debug!(
            ?role,
            ?app_id,
            ?geometry,
            "Mapped applet to its assigned zone"
        );
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let obj_id = surface.wl_surface().id();
        let removed_role = self.window_roles.remove(&obj_id);
        let removed_app = self.window_app_ids.remove(&obj_id);
        let window = self
            .space
            .elements()
            .find(|window| {
                window
                    .toplevel()
                    .is_some_and(|t| t.wl_surface() == surface.wl_surface())
            })
            .cloned();
        if let Some(window) = window {
            self.space.unmap_elem(&window);
        }
        if removed_role.is_some_and(|role| role.is_widget()) && self.widget_attached {
            self.widget_attached = false;
            self.widget_presented_pid = None;
            self.widget_client = None;
            self.pending_widget_events
                .push(CompositorCtlEvent::Disconnected);
        }
        if let Some(app_id) = removed_app {
            if self.active_app_id.as_ref() == Some(&app_id) {
                self.last_app_presented = None;
            }
        }
    }

    fn new_popup(
        &mut self,
        _surface: smithay::wayland::shell::xdg::PopupSurface,
        _positioner: smithay::wayland::shell::xdg::PositionerState,
    ) {
    }

    fn grab(
        &mut self,
        _surface: smithay::wayland::shell::xdg::PopupSurface,
        _seat: smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
        _serial: smithay::utils::Serial,
    ) {
    }

    fn reposition_request(
        &mut self,
        _surface: smithay::wayland::shell::xdg::PopupSurface,
        _positioner: smithay::wayland::shell::xdg::PositionerState,
        _token: u32,
    ) {
    }
}

impl XdgDecorationHandler for Starship {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });
        toplevel.send_configure();
        info!("Decoration configured: server-side (no title bars)");
    }

    fn request_mode(
        &mut self,
        toplevel: ToplevelSurface,
        _mode: smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    ) {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });
        toplevel.send_configure();
    }
}

// Delegate macros
delegate_compositor!(Starship);
delegate_shm!(Starship);
delegate_dmabuf!(Starship);
delegate_seat!(Starship);
delegate_data_device!(Starship);
delegate_xdg_shell!(Starship);
delegate_xdg_decoration!(Starship);
delegate_output!(Starship);

/// Per-client state
pub struct ClientState {
    pub role: AppletRole,
    pub app_id: Option<String>,
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
