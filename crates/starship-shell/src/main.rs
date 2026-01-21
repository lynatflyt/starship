use anyhow::Result;
use slint::ComponentHandle;
use std::time::Duration;
use tracing::{debug, error, info, warn};
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

slint::include_modules!();

fn main() -> Result<()> {
    // Initialize logging
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive("starship=debug".parse()?))
        .init();

    info!("Starting Starship Shell");

    // Log the Wayland display we're connecting to
    if let Ok(wayland_display) = std::env::var("WAYLAND_DISPLAY") {
        info!("Connecting to Wayland display: {}", wayland_display);
    } else {
        warn!("WAYLAND_DISPLAY not set!");
    }

    // Create the main window
    info!("Creating main window...");
    let window = match MainWindow::new() {
        Ok(w) => {
            info!("Main window created successfully");
            w
        }
        Err(e) => {
            error!("Failed to create main window: {:?}", e);
            return Err(e.into());
        }
    };

    // Check for background color argument
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|arg| arg == "--bg-color") {
        if let Some(color_str) = args.get(pos + 1) {
            let hex = color_str.trim_start_matches('#');
            if let Ok(color_val) = u32::from_str_radix(hex, 16) {
                // Slint Color::from_argb_encoded expects ARGB
                // If it's 6 digits (RRGGBB), add alpha FF
                let argb = if hex.len() <= 6 {
                    0xFF000000 | color_val
                } else {
                    color_val
                };
                window.set_custom_background(slint::Color::from_argb_encoded(argb));
                window.set_use_custom_bg(true);
            }
        }
    }

    // Set initial values
    window.set_speed(0.0);
    window.set_rpm(800.0);
    window.set_fuel_level(75.0);
    window.set_coolant_temp(85.0);
    window.set_battery_voltage(12.6);
    update_time(&window);

    // Clone handle for the timer
    let window_weak = window.as_weak();

    // Simulated vehicle data update timer
    // In production, this would connect to D-Bus
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(100),
        move || {
            if let Some(window) = window_weak.upgrade() {
                simulate_vehicle_data(&window);
                update_time(&window);
            }
        },
    );

    info!("Shell UI initialized, running event loop");

    // Run the Slint event loop
    debug!("Calling window.run()...");
    match window.run() {
        Ok(()) => info!("Shell shutdown complete"),
        Err(e) => {
            error!("Shell event loop error: {:?}", e);
            return Err(e.into());
        }
    }
    Ok(())
}

/// Simulate vehicle data changes for demo purposes
fn simulate_vehicle_data(window: &MainWindow) {
    use std::sync::atomic::{AtomicU64, Ordering};

    static TICK: AtomicU64 = AtomicU64::new(0);
    let tick = TICK.fetch_add(1, Ordering::Relaxed);

    // Simulate speed changes (oscillating between 0-120 km/h)
    let t = tick as f64 * 0.05;
    let speed = 60.0 + 50.0 * (t * 0.3).sin() + 10.0 * (t * 1.7).sin();
    let speed = speed.max(0.0).min(180.0);

    // RPM correlates with speed (roughly)
    let rpm = 800.0 + speed * 40.0 + 500.0 * (t * 0.5).sin();
    let rpm = rpm.max(800.0).min(7000.0);

    // Fuel slowly decreases
    let fuel = 75.0 - (tick as f64 * 0.001) % 60.0;

    // Coolant temp slowly increases then stabilizes
    let coolant = 85.0 + 10.0 * (1.0 - (-(tick as f64) * 0.01).exp()) + 2.0 * (t * 0.1).sin();

    // Battery voltage slight variation
    let battery = 12.6 + 0.3 * (t * 0.2).sin();

    window.set_speed(speed as f32);
    window.set_rpm(rpm as f32);
    window.set_fuel_level(fuel as f32);
    window.set_coolant_temp(coolant as f32);
    window.set_battery_voltage(battery as f32);
}

/// Update the time display
fn update_time(window: &MainWindow) {
    use std::time::SystemTime;

    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    // Calculate hours and minutes (UTC, add offset for local time if needed)
    let hours = (now / 3600) % 24;
    let minutes = (now / 60) % 60;

    let time_str = format!("{:02}:{:02}", hours, minutes);
    window.set_current_time(time_str.into());
}
