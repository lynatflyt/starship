use anyhow::{Context, Result};
use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker,
            element::{
                solid::SolidColorRenderElement, surface::WaylandSurfaceRenderElement,
                AsRenderElements, Element, Kind, RenderElement,
            },
            gles::{GlesError, GlesFrame, GlesRenderer},
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::EventLoop,
    reexports::wayland_server::Resource,
    utils::{Physical, Point, Rectangle, Scale, Transform},
    wayland::{seat::WaylandFocus, socket::ListeningSocketSource},
};
use starship_common::FRAME_TIME_MS;
use std::{sync::Arc, time::Duration};
use tracing::{error, info, warn};

use crate::state::{ClientState, Starship, WindowSlot};

/// Render element enum that can hold either solid colors or wayland surfaces
pub enum CompositorRenderElement {
    Solid(SolidColorRenderElement),
    Surface(WaylandSurfaceRenderElement<GlesRenderer>),
}

impl Element for CompositorRenderElement {
    fn id(&self) -> &smithay::backend::renderer::element::Id {
        match self {
            CompositorRenderElement::Solid(e) => e.id(),
            CompositorRenderElement::Surface(e) => e.id(),
        }
    }

    fn current_commit(&self) -> smithay::backend::renderer::utils::CommitCounter {
        match self {
            CompositorRenderElement::Solid(e) => e.current_commit(),
            CompositorRenderElement::Surface(e) => e.current_commit(),
        }
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        match self {
            CompositorRenderElement::Solid(e) => e.geometry(scale),
            CompositorRenderElement::Surface(e) => e.geometry(scale),
        }
    }

    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        match self {
            CompositorRenderElement::Solid(e) => e.src(),
            CompositorRenderElement::Surface(e) => e.src(),
        }
    }

    fn transform(&self) -> Transform {
        match self {
            CompositorRenderElement::Solid(e) => e.transform(),
            CompositorRenderElement::Surface(e) => e.transform(),
        }
    }

    fn kind(&self) -> Kind {
        match self {
            CompositorRenderElement::Solid(e) => e.kind(),
            CompositorRenderElement::Surface(e) => e.kind(),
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
        CompositorRenderElement::Surface(e)
    }
}

/// Run the compositor with the winit backend
pub fn run() -> Result<()> {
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

    // Configure the window: maximized borderless
    let window = backend.window();
    window.set_maximized(true);
    window.set_decorations(false);

    info!("Winit backend initialized (maximized borderless)");

    // Create compositor state
    let loop_signal = event_loop.get_signal();
    let mut state = Starship::new(display_handle.clone(), loop_signal);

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

    // Pump events to get actual window size after maximize
    let initial_size = backend.window().inner_size();
    let mut final_w = initial_size.width as i32;
    let mut final_h = initial_size.height as i32;
    for _ in 0..10 {
        winit_event_loop.dispatch_new_events(|event| {
            if let WinitEvent::Resized { size, .. } = event {
                info!(w = size.w, h = size.h, "Initial window size detected");
                final_w = size.w;
                final_h = size.h;
            }
        });
        std::thread::sleep(Duration::from_millis(50));
    }

    // Now set the output mode with the final size after maximize
    let mode = Mode {
        size: (final_w, final_h).into(),
        refresh: 60_000,
    };
    output.change_current_state(Some(mode), None, None, None);
    output.set_preferred(mode);

    info!(w = final_w, h = final_h, "Using final screen dimensions");

    // Create damage tracker for efficient rendering
    let mut damage_tracker = OutputDamageTracker::from_output(&output);

    // Create the Wayland socket
    let socket = ListeningSocketSource::new_auto().context("Failed to create Wayland socket")?;
    let socket_name = socket.socket_name().to_string_lossy().into_owned();
    info!(socket = %socket_name, "Wayland socket created");

    // Add socket to event loop
    event_loop
        .handle()
        .insert_source(socket, move |client_stream, _, state| {
            if let Err(e) = state
                .display_handle
                .insert_client(client_stream, Arc::new(ClientState::default()))
            {
                warn!("Failed to add client: {}", e);
            } else {
                info!("Client connected to Wayland socket");
            }
        })
        .context("Failed to add socket source")?;

    // Print instructions
    println!("\n========================================");
    println!("  Starship Compositor Running!");
    println!("========================================");
    println!("  Socket: {}", socket_name);
    println!("  Resolution: {}x{}", mode.size.w, mode.size.h);
    println!();
    println!("  To run a client:");
    println!("  WAYLAND_DISPLAY={} <app>", socket_name);
    println!();
    println!("  Press Ctrl+C or close window to exit");
    println!("========================================\n");

    // Set environment variable for child processes
    std::env::set_var("WAYLAND_DISPLAY", &socket_name);

    // Use software renderer (femtovg has issues with our Wayland setup)
    std::env::set_var("SLINT_BACKEND", "winit-software");

    // Disable accessibility (atspi) to avoid zbus/Tokio runtime conflicts
    std::env::set_var("AT_SPI_BUS_ADDRESS", "");

    // Determine the base path for binaries relative to the current executable
    let bin_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("target/debug"));

    // Spawn order determines zone assignment:
    // 1. Status Bar (top, 80px) - first spawned
    // 2. QuickSettings (bottom, 80px) - second spawned
    // 3. Music (center, fills remaining) - third spawned
    let apps = [
        ("starship-statusbar", "StatusBar"),
        ("starship-quicksettings", "QuickSettings"),
        ("starship-music", "Music"),
    ];

    for (binary_name, zone_name) in apps.iter() {
        let app_path = bin_dir.join(binary_name);
        if app_path.exists() {
            match std::process::Command::new(&app_path).spawn() {
                Ok(_) => info!("Spawned '{}' for zone '{}'", binary_name, zone_name),
                Err(e) => error!(
                    "Failed to spawn '{}' for zone '{}': {}",
                    binary_name, zone_name, e
                ),
            }
        } else {
            warn!(
                "Could not find '{}' at {:?}, skipping.",
                binary_name, app_path
            );
        }
        // Delay ensures correct spawn order for zone assignment
        std::thread::sleep(Duration::from_millis(300));
    }

    // Main event loop
    let mut running = true;
    while running {
        // Dispatch winit events
        winit_event_loop.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                info!(w = size.w, h = size.h, "Window resized");
                // Update state dimensions so new windows (and re-configures) use correct size

                let mode = Mode {
                    size: (size.w as i32, size.h as i32).into(),
                    refresh: 60_000,
                };
                output.change_current_state(Some(mode), None, None, None);
                output.set_preferred(mode);

                // Reconfigure each window based on its slot
                let screen_w = size.w as i32;
                let screen_h = size.h as i32;

                // Layout constants (must match state.rs)
                let status_bar_height = 80;
                let quick_settings_height = 240;

                // Calculate main content height
                let top = status_bar_height;
                let bottom = quick_settings_height;
                let main_h = (screen_h - top - bottom).max(100);

                // Collect all windows first
                let all_windows: Vec<_> = state.space.elements().cloned().collect();

                info!(
                    "Resize: found {} windows in space, {} slots tracked",
                    all_windows.len(),
                    state.window_slots.len()
                );

                // Process each window
                for window in all_windows {
                    let slot = window.wl_surface().and_then(|s| {
                        let surface_key = format!("{:?}", s.id());
                        state.window_slots.get(&surface_key).copied()
                    });

                    if let Some(slot) = slot {
                        let (new_size, new_pos) = match slot {
                            WindowSlot::StatusBar => ((screen_w, status_bar_height), (0, 0)),
                            WindowSlot::QuickSettings => (
                                (screen_w, quick_settings_height),
                                (0, screen_h - quick_settings_height),
                            ),
                            WindowSlot::MainContent => ((screen_w, main_h), (0, top)),
                        };

                        if let Some(toplevel) = window.toplevel() {
                            toplevel.with_pending_state(|s| {
                                s.size = Some(new_size.into());
                            });
                            toplevel.send_configure();
                        }

                        state.space.map_element(window, Point::from(new_pos), false);
                        info!(
                            "Resize: {:?} -> size {:?}, pos {:?}",
                            slot, new_size, new_pos
                        );
                    } else {
                        warn!("Resize: window without slot found");
                    }
                }
            }
            WinitEvent::Input(_event) => {
                // Ignore input events in logs to reduce noise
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

        // Render frame
        if let Err(e) = render_frame(&mut backend, &mut state, &output, &mut damage_tracker) {
            error!("Render error: {:?}", e);
        }

        // Dispatch Wayland client events (process incoming requests from clients)
        if let Err(e) = display.dispatch_clients(&mut state) {
            error!("Failed to dispatch clients: {:?}", e);
        }

        // Flush outgoing events to clients
        if let Err(e) = display.flush_clients() {
            error!("Failed to flush clients: {:?}", e);
        }

        // Run calloop event loop iteration (handles new connections via socket source)
        if let Err(e) = event_loop.dispatch(Some(Duration::from_millis(FRAME_TIME_MS)), &mut state)
        {
            error!("Event loop error: {:?}", e);
            break;
        }
    }

    info!("Compositor shutdown complete");
    Ok(())
}

fn render_frame(
    backend: &mut WinitGraphicsBackend<GlesRenderer>,
    state: &mut Starship,
    _output: &Output,
    damage_tracker: &mut OutputDamageTracker,
) -> Result<()> {
    // Bind the backend for rendering - returns (renderer, target) tuple
    let (renderer, mut frame) = backend.bind().context("Failed to bind backend")?;

    let mut render_elements: Vec<CompositorRenderElement> = Vec::new();

    // Get dimensions from output mode
    let (total_w, total_h) = if let Some(mode) = _output.current_mode() {
        (mode.size.w, mode.size.h)
    } else {
        (1280, 800) // Fallback
    };
    let margin = 0;
    let half_w = total_w / 2;
    let half_h = total_h / 2;
    let start_y = 0;

    // Slots definitions (used for layout)
    let _slots: [((i32, i32), (i32, i32), [f32; 4]); 4] = [
        // Top-left (dark red)
        (
            (margin, start_y + margin),
            (half_w - 2 * margin, half_h - 2 * margin),
            [0.3, 0.1, 0.1, 1.0],
        ),
        // Top-right (dark green)
        (
            (half_w + margin, start_y + margin),
            (half_w - 2 * margin, half_h - 2 * margin),
            [0.1, 0.3, 0.1, 1.0],
        ),
        // Bottom-left (dark blue)
        (
            (margin, start_y + half_h + margin),
            (half_w - 2 * margin, half_h - 2 * margin),
            [0.1, 0.1, 0.3, 1.0],
        ),
        // Bottom-right (dark yellow)
        (
            (half_w + margin, start_y + half_h + margin),
            (half_w - 2 * margin, half_h - 2 * margin),
            [0.3, 0.3, 0.1, 1.0],
        ),
    ];

    // Count windows in space
    let _window_count = state.space.elements().count();

    // Collect render elements from all windows
    for window in state.space.elements() {
        let location = state.space.element_location(window).unwrap_or_default();

        let window_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
            window.render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(
                renderer,
                location.to_physical_precise_round(Scale::from(1.0)),
                Scale::from(1.0),
                1.0,
            );

        render_elements.extend(
            window_elements
                .into_iter()
                .map(CompositorRenderElement::from),
        );
    }

    // Render output with off-white background
    let render_result = damage_tracker.render_output(
        renderer,
        &mut frame,
        0,
        &render_elements,
        [0.95, 0.95, 0.93, 1.0], // Off-white background
    );

    if let Err(ref e) = render_result {
        error!("Render output failed: {:?}", e);
    }

    // Drop frame before submit
    drop(frame);

    // Submit frame
    backend.submit(None).context("Failed to submit frame")?;

    // Send frame callbacks to all windows so clients know to render the next frame
    let time = state.clock.now();
    for window in state.space.elements() {
        window.send_frame(
            &state.output.as_ref().unwrap(),
            time,
            Some(Duration::ZERO),
            |_, _| Some(state.output.clone().unwrap()),
        );
    }

    Ok(())
}
