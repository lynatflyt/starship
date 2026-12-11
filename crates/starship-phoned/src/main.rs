use anyhow::{bail, Context, Result};
use starship_phoned::{gnss, run_daemon, usbmux, DaemonConfig};
use starship_protocol::{
    location_ipc,
    phone_ipc::{self, DEFAULT_MAPS_APP_ID},
};
use std::{env, path::PathBuf};
use tokio::signal::unix::{signal, SignalKind};

fn parse_args() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        None => Ok(()),
        Some("-h" | "--help") if args.next().is_none() => {
            println!("usage: starship-phoned");
            println!();
            println!("Environment variables:");
            println!("  STARSHIP_PHONE_LOCAL_SOCKET     Unix socket path for phone IPC (default: $XDG_RUNTIME_DIR/phone.sock)");
            println!("  STARSHIP_LOCATION_LOCAL_SOCKET  Unix socket path for location IPC (default: $XDG_RUNTIME_DIR/location.sock)");
            println!("  STARSHIP_PHONE_LOCAL_GROUP_ONLY Set to 1 for 0660 socket permissions");
            println!("  STARSHIP_MAPS_APP_ID            Target app_id for companion map handoffs (default: org.starship.maps)");
            println!("  STARSHIP_GNSS_DEVICE            NMEA 0183 serial/PTY device (default: /dev/ttyACM0)");
            println!("  USBMUXD_SOCKET_ADDRESS          usbmuxd socket path or UNIX:/path (default: /var/run/usbmuxd)");
            println!("  STARSHIP_BLUEZ_BUS              Optional D-Bus address for org.bluez (default: system bus)");
            println!("  STARSHIP_TETHER_IFACE           Optional network interface name for USB tether detection");
            println!("  STARSHIP_TETHER_MAC             Optional MAC address for USB tether detection");
            std::process::exit(0);
        }
        _ => bail!("usage: starship-phoned (see --help for environment variables)"),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    parse_args()?;

    let runtime_dir = env::var_os("XDG_RUNTIME_DIR")
        .or_else(|| env::var_os("STARSHIP_RUNTIME_DIR"))
        .map(PathBuf::from);

    let phone_socket = env::var_os("STARSHIP_PHONE_LOCAL_SOCKET")
        .map(PathBuf::from)
        .or_else(|| runtime_dir.as_ref().map(|d| d.join(phone_ipc::LOCAL_SOCKET)))
        .context("STARSHIP_PHONE_LOCAL_SOCKET or XDG_RUNTIME_DIR is required")?;

    let location_socket = env::var_os("STARSHIP_LOCATION_LOCAL_SOCKET")
        .map(PathBuf::from)
        .or_else(|| {
            runtime_dir
                .as_ref()
                .map(|d| d.join(location_ipc::LOCAL_SOCKET))
        })
        .context("STARSHIP_LOCATION_LOCAL_SOCKET or XDG_RUNTIME_DIR is required")?;

    let maps_app_id = env::var("STARSHIP_MAPS_APP_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MAPS_APP_ID.to_owned());

    let gnss_device = env::var_os("STARSHIP_GNSS_DEVICE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(gnss::default_device_path);

    let usbmux_socket = env::var("USBMUXD_SOCKET_ADDRESS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| usbmux::parse_socket_address(&s))
        .unwrap_or_else(usbmux::default_socket_path);

    let bluez_bus = env::var("STARSHIP_BLUEZ_BUS")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let tether_iface = env::var("STARSHIP_TETHER_IFACE")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let tether_mac = env::var("STARSHIP_TETHER_MAC")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let group_only =
        env::var_os("STARSHIP_PHONE_LOCAL_GROUP_ONLY").as_deref() == Some("1".as_ref());
    let socket_mode = if group_only { 0o660 } else { 0o666 };

    let config = DaemonConfig {
        phone_socket,
        location_socket,
        socket_mode,
        maps_app_id,
        gnss_device,
        usbmux_socket,
        bluez_bus,
        tether_iface,
        tether_mac,
    };

    let mut terminate = signal(SignalKind::terminate())?;
    run_daemon(config, async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    })
    .await
}
