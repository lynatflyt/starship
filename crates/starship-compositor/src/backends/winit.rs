use anyhow::{Context, Result};
use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker,
            element::{
                solid::SolidColorRenderElement, surface::WaylandSurfaceRenderElement,
                AsRenderElements, Element, Id, Kind, RenderElement,
            },
            gles::{GlesError, GlesFrame, GlesRenderer},
            utils::CommitCounter,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::EventLoop,
    reexports::wayland_server::Resource,
    utils::{Physical, Rectangle, Scale, Transform},
    wayland::socket::ListeningSocketSource,
};
use starship_common::launch::AppletRole;
use std::{collections::HashMap, env, fs, io, path::Path, sync::Arc, time::Duration};
use tracing::{error, info, warn};

use crate::state::{ClientState, Starship};

const FRAME_TIME_MS: u64 = 16;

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
    let runtime = env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is required")?;
    let runtime = Path::new(&runtime);
    let profile =
        env::var("STARSHIP_PROFILE").context("Start the compositor through starship-supervisor")?;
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
    let loop_signal = event_loop.get_signal();
    let mut state = Starship::new(
        display_handle.clone(),
        loop_signal,
        profile == "infotainment",
    );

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

    for role in AppletRole::ALL {
        let socket = ListeningSocketSource::with_name(role.name())
            .with_context(|| format!("listen for {} applets", role.name()))?;
        event_loop
            .handle()
            .insert_source(socket, move |stream, _, state| {
                let data = ClientState {
                    role,
                    compositor_state: Default::default(),
                };
                if let Err(error) = state.display_handle.insert_client(stream, Arc::new(data)) {
                    warn!(?role, %error, "Could not add Wayland client");
                }
            })
            .context("register applet listener")?;
    }

    let error_elements: HashMap<_, _> = AppletRole::ALL
        .into_iter()
        .map(|role| (role, Id::new()))
        .collect();
    let mut presented = HashMap::new();
    let mut failures = HashMap::new();

    // Main event loop
    let mut running = true;
    while running {
        // Dispatch winit events
        winit_event_loop.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                info!(w = size.w, h = size.h, "Window resized");
                let mode = Mode {
                    size,
                    refresh: 60_000,
                };
                output.change_current_state(Some(mode), None, None, None);
                output.set_preferred(mode);
                state.layout_windows();
            }
            WinitEvent::Input(_) => {}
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

        for role in AppletRole::ALL {
            if !failures.contains_key(&role) {
                match fs::read_to_string(role.failure(runtime)) {
                    Ok(message) if !message.is_empty() => {
                        error!(?role, %message, "Applet retries exhausted");
                        failures.insert(role, message);
                        let messages = AppletRole::ALL
                            .iter()
                            .filter_map(|role| failures.get(role))
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(" | ");
                        backend.window().set_title(&format!("{title} — {messages}"));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).context("read applet failure"),
                }
            }
        }

        let visible = render_frame(
            &mut backend,
            &mut state,
            &output,
            &mut damage_tracker,
            &failures,
            &error_elements,
        )
        .context("present compositor frame")?;
        for (role, pid) in &visible {
            if presented.get(role) != Some(pid) {
                fs::write(role.presented(runtime), pid.to_string())
                    .context("report presented applet")?;
            }
        }
        presented = visible;
        display.flush_clients().context("flush Wayland clients")?;
        event_loop
            .dispatch(Some(Duration::from_millis(FRAME_TIME_MS)), &mut state)
            .context("dispatch compositor event loop")?;
    }

    info!("Compositor shutdown complete");
    Ok(())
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
    let mut visible = HashMap::new();

    for role in failures.keys() {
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

    for window in state.space.elements().rev() {
        let Some(toplevel) = window.toplevel() else {
            continue;
        };
        let surface = toplevel.wl_surface();
        let Some(&role) = state.window_roles.get(&surface.id()) else {
            continue;
        };
        if failures.contains_key(&role) {
            continue;
        }
        let location = state.space.element_location(window).unwrap_or_default();
        let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = window.render_elements(
            renderer,
            location.to_physical_precise_round(1.0),
            Scale::from(1.0),
            1.0,
        );
        if !elements.is_empty() {
            if let Some(credentials) = surface
                .client()
                .and_then(|client| client.get_credentials(&state.display_handle).ok())
            {
                visible.entry(role).or_insert(credentials.pid);
            }
        }
        render_elements.extend(elements.into_iter().map(CompositorRenderElement::Surface));
    }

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
