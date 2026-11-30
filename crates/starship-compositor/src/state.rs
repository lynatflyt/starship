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
    utils::{Clock, Logical, Monotonic, Point, Rectangle},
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
use starship_common::launch::AppletRole;
use std::{collections::HashMap, sync::LazyLock};
use tracing::{debug, info, warn};

static DEFAULT_CLIENT_STATE: LazyLock<CompositorClientState> =
    LazyLock::new(CompositorClientState::default);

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
    has_quick_settings: bool,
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
            has_quick_settings,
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
        let (y, height) = match role {
            AppletRole::StatusBar => (0, status),
            AppletRole::QuickSettings => (height - settings, settings),
            AppletRole::MainContent => (status, height - status - settings),
        };
        Rectangle::new((0, y).into(), (width, height).into())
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

    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (window, window_loc) = self.space.element_under(pos)?;
        let (surface, surface_loc) =
            window.surface_under(pos - window_loc.to_f64(), WindowSurfaceType::ALL)?;
        Some((surface, (window_loc + surface_loc).to_f64()))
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
        let Some(role) = surface
            .wl_surface()
            .client()
            .and_then(|client| client.get_data::<ClientState>().map(|data| data.role))
        else {
            return;
        };
        let geometry = self.role_geometry(role);
        surface.with_pending_state(|state| state.size = Some(geometry.size));
        surface.send_configure();
        self.window_roles.insert(surface.wl_surface().id(), role);
        self.space
            .map_element(Window::new_wayland_window(surface), geometry.loc, false);
        debug!(?role, ?geometry, "Mapped applet to its assigned zone");
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.window_roles.remove(&surface.wl_surface().id());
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
        // Request server-side decorations (no client-side title bars)
        // Since we don't draw any decorations either, windows will be completely undecorated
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
        // Always force server-side decorations regardless of client request
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        // Default to server-side decorations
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
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
