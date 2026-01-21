use starship_common::{DBUS_VEHICLE_NAME, DBUS_VEHICLE_PATH};
use zbus::proxy;

/// D-Bus proxy for the Vehicle service (client-side)
#[proxy(
    interface = "com.starship.Vehicle1",
    default_service = "com.starship.Vehicle1",
    default_path = "/com/starship/Vehicle1"
)]
pub trait Vehicle {
    /// Current vehicle speed in km/h
    #[zbus(property)]
    fn speed(&self) -> zbus::Result<f64>;

    /// Engine RPM
    #[zbus(property)]
    fn rpm(&self) -> zbus::Result<u32>;

    /// Fuel level percentage (0.0 - 100.0)
    #[zbus(property)]
    fn fuel_level(&self) -> zbus::Result<f64>;

    /// Coolant temperature in Celsius
    #[zbus(property)]
    fn coolant_temp(&self) -> zbus::Result<f64>;

    /// Engine load percentage (0.0 - 100.0)
    #[zbus(property)]
    fn engine_load(&self) -> zbus::Result<f64>;

    /// Battery voltage
    #[zbus(property)]
    fn battery_voltage(&self) -> zbus::Result<f64>;
}

/// Helper to get D-Bus service name
pub fn vehicle_service_name() -> &'static str {
    DBUS_VEHICLE_NAME
}

/// Helper to get D-Bus object path
pub fn vehicle_object_path() -> &'static str {
    DBUS_VEHICLE_PATH
}
