use anyhow::Result;
use starship_common::{DBUS_VEHICLE_NAME, DBUS_VEHICLE_PATH};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::{interval, Duration};
use tracing::{info, debug};
use tracing_subscriber::{fmt, prelude::*, EnvFilter};
use zbus::{connection::Builder as ConnectionBuilder, interface};

/// Vehicle data state
#[derive(Debug, Clone, Default)]
struct VehicleState {
    speed: f64,
    rpm: u32,
    fuel_level: f64,
    coolant_temp: f64,
    engine_load: f64,
    battery_voltage: f64,
}

/// D-Bus service implementation
struct VehicleService {
    state: Arc<RwLock<VehicleState>>,
}

#[interface(name = "com.starship.Vehicle1")]
impl VehicleService {
    /// Current vehicle speed in km/h
    #[zbus(property)]
    async fn speed(&self) -> f64 {
        self.state.read().await.speed
    }

    /// Engine RPM
    #[zbus(property)]
    async fn rpm(&self) -> u32 {
        self.state.read().await.rpm
    }

    /// Fuel level percentage (0.0 - 100.0)
    #[zbus(property)]
    async fn fuel_level(&self) -> f64 {
        self.state.read().await.fuel_level
    }

    /// Coolant temperature in Celsius
    #[zbus(property)]
    async fn coolant_temp(&self) -> f64 {
        self.state.read().await.coolant_temp
    }

    /// Engine load percentage (0.0 - 100.0)
    #[zbus(property)]
    async fn engine_load(&self) -> f64 {
        self.state.read().await.engine_load
    }

    /// Battery voltage
    #[zbus(property)]
    async fn battery_voltage(&self) -> f64 {
        self.state.read().await.battery_voltage
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize logging
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive("starship=debug".parse()?))
        .init();

    info!("Starting Starship Vehicle Daemon");

    // Create shared state
    let state = Arc::new(RwLock::new(VehicleState {
        speed: 0.0,
        rpm: 800,
        fuel_level: 75.0,
        coolant_temp: 85.0,
        engine_load: 0.0,
        battery_voltage: 12.6,
    }));

    // Create D-Bus service
    let service = VehicleService {
        state: state.clone(),
    };

    // Connect to session bus and register service
    let connection = ConnectionBuilder::session()?
        .name(DBUS_VEHICLE_NAME)?
        .serve_at(DBUS_VEHICLE_PATH, service)?
        .build()
        .await?;

    info!(
        name = DBUS_VEHICLE_NAME,
        path = DBUS_VEHICLE_PATH,
        "D-Bus service registered"
    );

    println!("\n========================================");
    println!("  Vehicle Data Daemon Running!");
    println!("========================================");
    println!("  Service: {}", DBUS_VEHICLE_NAME);
    println!("  Path: {}", DBUS_VEHICLE_PATH);
    println!();
    println!("  Test with:");
    println!("  busctl --user introspect {} {}", DBUS_VEHICLE_NAME, DBUS_VEHICLE_PATH);
    println!();
    println!("  Get property:");
    println!("  busctl --user get-property {} {} com.starship.Vehicle1 Speed", DBUS_VEHICLE_NAME, DBUS_VEHICLE_PATH);
    println!();
    println!("  Press Ctrl+C to exit");
    println!("========================================\n");

    // Spawn mock data generator
    let state_clone = state.clone();
    tokio::spawn(async move {
        generate_mock_data(state_clone).await;
    });

    // Keep the service running
    loop {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

/// Generate realistic mock vehicle data
async fn generate_mock_data(state: Arc<RwLock<VehicleState>>) {
    static TICK: AtomicU64 = AtomicU64::new(0);
    let mut interval = interval(Duration::from_millis(100));

    loop {
        interval.tick().await;

        let tick = TICK.fetch_add(1, Ordering::Relaxed);
        let t = tick as f64 * 0.1;

        // Simulate driving patterns
        let speed = simulate_speed(t);
        let rpm = simulate_rpm(speed, t);
        let fuel = simulate_fuel(tick);
        let coolant = simulate_coolant(tick, t);
        let load = (rpm as f64 / 7000.0 * 100.0).min(100.0);
        let battery = 12.4 + 0.4 * (t * 0.2).sin();

        // Update state
        {
            let mut state = state.write().await;
            state.speed = speed;
            state.rpm = rpm;
            state.fuel_level = fuel;
            state.coolant_temp = coolant;
            state.engine_load = load;
            state.battery_voltage = battery;
        }

        // Log every 5 seconds
        if tick % 50 == 0 {
            debug!(
                speed = format!("{:.1}", speed),
                rpm = rpm,
                fuel = format!("{:.1}", fuel),
                "Vehicle data update"
            );
        }
    }
}

fn simulate_speed(t: f64) -> f64 {
    // Simulate city driving with stops
    let base = 40.0 + 30.0 * (t * 0.05).sin();
    let variation = 15.0 * (t * 0.3).sin() + 5.0 * (t * 1.2).sin();

    // Occasionally stop (traffic lights)
    let stop_factor = if (t * 0.02).sin() > 0.8 { 0.1 } else { 1.0 };

    ((base + variation) * stop_factor).max(0.0).min(160.0)
}

fn simulate_rpm(speed: f64, t: f64) -> u32 {
    // RPM based on speed with gear simulation
    let base_rpm = if speed < 1.0 {
        800.0 // Idle
    } else if speed < 20.0 {
        800.0 + speed * 100.0 // First gear
    } else if speed < 40.0 {
        1200.0 + (speed - 20.0) * 80.0 // Second gear
    } else if speed < 60.0 {
        1400.0 + (speed - 40.0) * 60.0 // Third gear
    } else if speed < 80.0 {
        1600.0 + (speed - 60.0) * 50.0 // Fourth gear
    } else {
        1800.0 + (speed - 80.0) * 40.0 // Fifth gear
    };

    let variation = 200.0 * (t * 0.5).sin();

    (base_rpm + variation).max(800.0).min(7000.0) as u32
}

fn simulate_fuel(tick: u64) -> f64 {
    // Slow fuel consumption
    let consumed = tick as f64 * 0.001;
    (100.0 - (consumed % 80.0)).max(15.0)
}

fn simulate_coolant(tick: u64, t: f64) -> f64 {
    // Warm up then stabilize
    let warmup = 90.0 * (1.0 - (-(tick as f64) * 0.002).exp());
    let variation = 3.0 * (t * 0.1).sin();
    (warmup + variation).max(20.0).min(105.0)
}
