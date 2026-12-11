//! `starship-phoned`: Infotainment phone, Bluetooth, USB companion, and GNSS daemon.
//!
//! Speaks strictly real wire protocols:
//! - NMEA 0183 over serial / PTY (`STARSHIP_GNSS_DEVICE`)
//! - `usbmuxd` v1 binary/plist + Starship iOS Companion protocol (`USBMUXD_SOCKET_ADDRESS`)
//! - BlueZ D-Bus (`org.bluez` on system bus or `STARSHIP_BLUEZ_BUS`): Apple ANCS, BLE BAS, BLE CTS, AVRCP `MediaPlayer1`
//! - Linux `/sys/class/net` + `/proc/net/route` for USB tethering & WAN status

pub mod bluez;
pub mod gnss;
pub mod ipc;
pub mod netlink;
pub mod state;
pub mod usbmux;

use anyhow::Result;
use starship_protocol::{location_ipc::LocationState, phone_ipc::PhoneState};
use state::{LocationHandles, PhoneHandles, SharedPhoneState};
use std::path::PathBuf;
use tokio::sync::{broadcast, mpsc, watch};

#[derive(Clone, Debug)]
pub struct DaemonConfig {
    pub phone_socket: PathBuf,
    pub location_socket: PathBuf,
    pub socket_mode: u32,
    pub maps_app_id: String,
    pub gnss_device: PathBuf,
    pub usbmux_socket: PathBuf,
    pub bluez_bus: Option<String>,
    pub tether_iface: Option<String>,
    pub tether_mac: Option<String>,
}

/// Starts all real-protocol transports and serves `phone.sock` and `location.sock`
/// until one of the listeners fails or `shutdown` completes.
pub async fn run_daemon<F>(config: DaemonConfig, shutdown: F) -> Result<()>
where
    F: std::future::Future<Output = ()>,
{
    let phone_listener = ipc::SocketListener::bind(&config.phone_socket, config.socket_mode)?;
    let location_listener =
        ipc::SocketListener::bind(&config.location_socket, config.socket_mode)?;

    let (shared_phone, phone_state_rx) = SharedPhoneState::new(PhoneState::default());
    let (nav_handoff_tx, _) = broadcast::channel(16);
    let (bluez_cmd_tx, bluez_cmd_rx) = mpsc::channel(32);
    let (companion_cmd_tx, companion_cmd_rx) = mpsc::channel(32);

    let (loc_state_tx, loc_state_rx) = watch::channel(LocationState::default());

    let phone_handles = PhoneHandles {
        state_rx: phone_state_rx,
        nav_handoff_tx: nav_handoff_tx.clone(),
        bluez_cmd_tx,
        companion_cmd_tx,
    };
    let loc_handles = LocationHandles {
        state_rx: loc_state_rx,
    };

    tokio::select! {
        _ = gnss::run(config.gnss_device, loc_state_tx) => Ok(()),
        _ = usbmux::run(
            config.usbmux_socket,
            config.maps_app_id,
            shared_phone.clone(),
            nav_handoff_tx,
            companion_cmd_rx,
        ) => Ok(()),
        _ = bluez::run(config.bluez_bus, shared_phone.clone(), bluez_cmd_rx) => Ok(()),
        _ = netlink::run(shared_phone, config.tether_iface, config.tether_mac) => Ok(()),
        res = phone_listener.serve_phone(phone_handles) => res,
        res = location_listener.serve_location(loc_handles) => res,
        _ = shutdown => Ok(()),
    }
}
