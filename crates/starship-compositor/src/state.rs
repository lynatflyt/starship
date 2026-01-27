use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_data_device, delegate_output, delegate_seat, delegate_shm,
    delegate_xdg_decoration, delegate_xdg_shell,
    desktop::{Space, Window},
    input::{keyboard::XkbConfig, Seat, SeatHandler, SeatState},
    output::Output,
    reexports::{
        calloop::LoopSignal,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Client, DisplayHandle, Resource,
        },
    },
    utils::{Clock, Monotonic, Point, Size},
    wayland::seat::WaylandFocus,
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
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
use std::{collections::HashMap, sync::LazyLock};
use tracing::{debug, info};

// Lazy-initialized default compositor client state
static DEFAULT_CLIENT_STATE: LazyLock<CompositorClientState> =
    LazyLock::new(CompositorClientState::default);

/// Window layout slot assignment
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSlot {
    /// Top status bar
    StatusBar,
    /// Bottom quick settings bar
    QuickSettings,
    /// Main content area (fills remaining space)
    MainContent,
}

/// Main compositor state struct
pub struct Starship {
    /// Loop signal to stop the event loop
    pub loop_signal: LoopSignal,
    /// Monotonic clock for timing
    pub clock: Clock<Monotonic>,
    /// Display handle for Wayland
    pub display_handle: DisplayHandle,

    // Wayland state
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,

    /// Per-client compositor state
    pub client_state: HashMap<ClientId, CompositorClientState>,

    /// The seat (input devices)
    pub seat: Seat<Self>,
    /// Window management space
    pub space: Space<Window>,
    /// The output
    pub output: Option<Output>,
    /// Index for the next window slot
    pub next_window_slot: usize,
    /// Mapped windows with their slots for layout recalculation
    /// Key is the surface's object id as a string for uniqueness
    pub window_slots: HashMap<String, WindowSlot>,
}

impl Starship {
    pub fn new(display_handle: DisplayHandle, loop_signal: LoopSignal) -> Self {
        let clock = Clock::new();

        // Initialize Wayland globals
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);

        // Create the seat
        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        seat.add_keyboard(XkbConfig::default(), 200, 25)
            .expect("Failed to add keyboard");
        seat.add_pointer();

        // Create window space
        let space = Space::default();

        Self {
            loop_signal,
            clock,
            display_handle,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            shm_state,
            seat_state,
            data_device_state,
            client_state: HashMap::new(),
            seat,
            space,
            output: None,
            next_window_slot: 0,
            window_slots: HashMap::new(),
        }
    }

    pub fn set_output(&mut self, output: Output) {
        self.space.map_output(&output, (0, 0));
        self.output = Some(output);
    }

    /// Calculate the position for a window based on its slot and actual height
    pub fn calculate_window_position(
        &self,
        slot: WindowSlot,
        window_height: i32,
    ) -> Point<i32, smithay::utils::Logical> {
        let (_screen_w, screen_h) = if let Some(output) = &self.output {
            if let Some(mode) = output.current_mode() {
                (mode.size.w, mode.size.h)
            } else {
                (1280, 800)
            }
        } else {
            (1280, 800)
        };

        // Layout constants (must match new_toplevel)
        let status_bar_height = 80;

        match slot {
            WindowSlot::StatusBar => {
                // Status bar at top
                Point::from((0, 0))
            }
            WindowSlot::QuickSettings => {
                // QuickSettings at bottom
                Point::from((0, screen_h - window_height))
            }
            WindowSlot::MainContent => {
                // Main content below status bar
                Point::from((0, status_bar_height))
            }
        }
    }

    /// Get the height of a mapped window by its slot
    pub fn get_mapped_window_height(&self, target_slot: WindowSlot) -> i32 {
        for window in self.space.elements() {
            if let Some(wl_surf) = window.wl_surface() {
                let surface_key = format!("{:?}", wl_surf.id());
                if let Some(&slot) = self.window_slots.get(&surface_key) {
                    if slot == target_slot {
                        return window.geometry().size.h;
                    }
                }
            }
        }
        0
    }

    /// Reconfigure main content window to fill space between bars
    fn reconfigure_main_content(&mut self) {
        let (screen_w, screen_h) = if let Some(output) = &self.output {
            if let Some(mode) = output.current_mode() {
                (mode.size.w, mode.size.h)
            } else {
                return;
            }
        } else {
            return;
        };

        // Layout constants (must match new_toplevel)
        let status_bar_height = 80;
        let quick_settings_height = 240;

        let top = status_bar_height;
        let bottom = quick_settings_height;
        let main_height = (screen_h - top - bottom).max(100);
        let main_width = screen_w;

        // Collect windows to reconfigure (to avoid borrow conflict)
        let windows_to_update: Vec<_> = self
            .space
            .elements()
            .filter_map(|window| {
                let wl_surf = window.wl_surface()?;
                let surface_key = format!("{:?}", wl_surf.id());
                let &slot = self.window_slots.get(&surface_key)?;
                if slot == WindowSlot::MainContent {
                    Some(window.clone())
                } else {
                    None
                }
            })
            .collect();

        // Now reconfigure and reposition
        for window in windows_to_update {
            if let Some(toplevel) = window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.size = Some(Size::from((main_width, main_height)));
                });
                toplevel.send_configure();

                // Also update the window position
                let new_pos = Point::from((0, top));
                self.space.map_element(window, new_pos, false);

                debug!(
                    "Reconfigured mapped main content: {}x{} at y={}",
                    main_width, main_height, top
                );
            }
        }
    }
}

// Implement required Smithay handlers

impl CompositorHandler for Starship {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(state) = self.client_state.get(&client.id()) {
            // This is a workaround - in practice we need to store state differently
            // For now, return a reference that outlives the call
            unsafe { &*(state as *const CompositorClientState) }
        } else {
            &DEFAULT_CLIENT_STATE
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        use smithay::wayland::compositor;

        debug!("Commit received for surface {:?}", surface.id());

        // CRITICAL: Update renderer surface state for buffer handling
        // This enables WaylandSurfaceRenderElement to create render elements
        on_commit_buffer_handler::<Self>(surface);

        // Check if the surface has a buffer attached
        let has_buffer = compositor::with_states(surface, |states| {
            states
                .cached_state
                .get::<compositor::SurfaceAttributes>()
                .current()
                .buffer
                .is_some()
        });
        debug!("Surface {:?} has_buffer: {}", surface.id(), has_buffer);

        // Find the window for this surface and update it
        let window_info: Option<(Window, WindowSlot, bool)> =
            self.space.elements().find_map(|window| {
                let wl_surf = window.wl_surface()?;
                if &*wl_surf == surface {
                    let surface_key = format!("{:?}", wl_surf.id());
                    let slot = self.window_slots.get(&surface_key).copied();
                    Some((
                        window.clone(),
                        slot.unwrap_or(WindowSlot::MainContent),
                        has_buffer,
                    ))
                } else {
                    None
                }
            });

        if let Some((window, slot, has_buf)) = window_info {
            window.on_commit();

            // If this is a first commit with a buffer, reposition based on actual geometry
            if has_buf {
                let geometry = window.geometry();
                info!(
                    "Window commit with buffer: slot={:?}, geometry={}x{} at ({},{})",
                    slot, geometry.size.w, geometry.size.h, geometry.loc.x, geometry.loc.y
                );

                // Calculate correct position based on actual geometry
                let new_pos = self.calculate_window_position(slot, geometry.size.h);
                let current_pos = self.space.element_location(&window);

                // Reposition if needed
                if current_pos != Some(new_pos) {
                    self.space.map_element(window.clone(), new_pos, false);
                    debug!(
                        slot = ?slot,
                        x = new_pos.x,
                        y = new_pos.y,
                        h = geometry.size.h,
                        "Window repositioned with actual geometry"
                    );

                    // After repositioning a bar, reconfigure main content
                    if slot == WindowSlot::StatusBar || slot == WindowSlot::QuickSettings {
                        self.reconfigure_main_content();
                    }
                }
            }

            debug!("Surface committed for mapped window");
        } else {
            debug!("Commit for unmapped surface (possibly subsurface or cursor)");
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
        info!(
            "New toplevel window created - slot {}",
            self.next_window_slot
        );
        debug!("Toplevel surface: {:?}", surface.wl_surface().id());

        // Get screen size from output
        let (w, h) = if let Some(output) = &self.output {
            if let Some(mode) = output.current_mode() {
                (mode.size.w, mode.size.h)
            } else {
                (1280_i32, 800_i32)
            }
        } else {
            (1280_i32, 800_i32)
        };

        // Assign slot based on spawn order:
        // 0: Status Bar (Top)
        // 1: QuickSettings (Bottom)
        // 2+: Main App (Middle - fills rest)
        let slot = match self.next_window_slot {
            0 => WindowSlot::StatusBar,
            1 => WindowSlot::QuickSettings,
            _ => WindowSlot::MainContent,
        };
        self.next_window_slot += 1;

        // Calculate initial position and size based on slot
        // Layout constants
        let status_bar_height = 80;
        let quick_settings_height = 240; // 3x the status bar

        let (pos, size) = match slot {
            WindowSlot::StatusBar => {
                // Top bar
                ((0, 0), (w, status_bar_height))
            }
            WindowSlot::QuickSettings => {
                // Bottom bar
                ((0, h - quick_settings_height), (w, quick_settings_height))
            }
            WindowSlot::MainContent => {
                // Main content between bars
                let top = status_bar_height;
                let bottom = quick_settings_height;
                let main_h = (h - top - bottom).max(100);
                ((0, top), (w, main_h))
            }
        };

        surface.with_pending_state(|state| {
            state.size = Some(Size::from(size));
        });

        info!(
            "Sending configure: size={}x{}, pos=({},{}), slot={:?}",
            size.0, size.1, pos.0, pos.1, slot
        );
        surface.send_configure();

        // Create window and map immediately (like Anvil does)
        let window = Window::new_wayland_window(surface.clone());

        // Store slot for this window using full object id string for uniqueness
        let surface_key = format!("{:?}", surface.wl_surface().id());
        self.window_slots.insert(surface_key, slot);

        // Map the window
        self.space.map_element(window, pos, false);

        info!(slot = ?slot, x = pos.0, y = pos.1, w = size.0, h = size.1, "Window mapped");
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        info!("Toplevel destroyed");

        // Find and remove window
        let to_remove: Option<Window> = self
            .space
            .elements()
            .find(|w| {
                if let Some(wl_surf) = w.wl_surface() {
                    &*wl_surf == surface.wl_surface()
                } else {
                    false
                }
            })
            .cloned();

        if let Some(window) = to_remove {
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
delegate_seat!(Starship);
delegate_data_device!(Starship);
delegate_xdg_shell!(Starship);
delegate_xdg_decoration!(Starship);
delegate_output!(Starship);

/// Per-client state
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
