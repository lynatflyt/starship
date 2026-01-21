use serde::{Deserialize, Serialize};

/// Vehicle telemetry data from OBD-II/CAN bus
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VehicleData {
    /// Speed in km/h
    pub speed: f64,
    /// Engine RPM
    pub rpm: u32,
    /// Fuel level percentage (0.0 - 100.0)
    pub fuel_level: f64,
    /// Coolant temperature in Celsius
    pub coolant_temp: f64,
    /// Engine load percentage (0.0 - 100.0)
    pub engine_load: f64,
    /// Battery voltage
    pub battery_voltage: f64,
}

/// Media playback information
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaInfo {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: u64,
    pub position_secs: u64,
    pub is_playing: bool,
}

/// System status information
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SystemStatus {
    pub cpu_usage: f64,
    pub memory_usage: f64,
    pub temperature: f64,
}

/// Layout zone identifier
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ZoneId {
    StatusBar,
    Main,
    Controller,
}

/// Rectangle geometry for layout calculations
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vehicle_data_defaults() {
        let data = VehicleData::default();
        assert_eq!(data.speed, 0.0);
        assert_eq!(data.rpm, 0);
        assert_eq!(data.fuel_level, 0.0);
    }

    #[test]
    fn rect_construction() {
        let rect = Rect::new(10, 20, 100, 50);
        assert_eq!(rect.x, 10);
        assert_eq!(rect.y, 20);
        assert_eq!(rect.width, 100);
        assert_eq!(rect.height, 50);
    }
}
