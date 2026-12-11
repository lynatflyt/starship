//! Lightweight Linux network state monitor detecting USB tethering (`ipheth`,
//! `cdc_ether`, `cdc_ncm`, `rndis_host`, or configured tether iface/MAC) and
//! active default-route WAN connectivity with live carrier checks from
//! `/sys/class/net` and `/proc/net/route`.

use crate::state::SharedPhoneState;
use std::{fs, path::Path, time::Duration};

const POLL_INTERVAL: Duration = Duration::from_secs(1);

const USB_TETHER_DRIVERS: &[&str] = &["ipheth", "cdc_ether", "cdc_ncm", "rndis_host"];

/// Returns `true` when the Linux network interface at `iface_dir` has an active link/carrier.
fn interface_has_link(iface_dir: &Path) -> bool {
    let operstate = fs::read_to_string(iface_dir.join("operstate"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if matches!(
        operstate.as_str(),
        "down" | "lowerlayerdown" | "notpresent" | "dormant"
    ) {
        return false;
    }
    if let Ok(carrier) = fs::read_to_string(iface_dir.join("carrier")) {
        if carrier.trim() == "0" {
            return false;
        }
    }
    true
}

fn is_usb_tether_driver(iface_dir: &Path) -> bool {
    if let Ok(driver) = fs::read_link(iface_dir.join("device/driver")) {
        if let Some(name) = driver.file_name().and_then(|n| n.to_str()) {
            if USB_TETHER_DRIVERS.contains(&name) {
                return true;
            }
        }
    }
    if let Ok(uevent) = fs::read_to_string(iface_dir.join("device/uevent")) {
        for line in uevent.lines() {
            if let Some(drv) = line.strip_prefix("DRIVER=") {
                if USB_TETHER_DRIVERS.contains(&drv) {
                    return true;
                }
            }
        }
    }
    false
}

fn detect_usb_tether(tether_iface: Option<&str>, tether_mac: Option<&str>) -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/net") else {
        return false;
    };
    let expected_mac = tether_mac.map(|m| m.trim().to_ascii_lowercase());
    for entry in entries.flatten() {
        let iface_dir = entry.path();
        if !interface_has_link(&iface_dir) {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if let Some(expected_iface) = tether_iface {
            if name_str == expected_iface {
                return true;
            }
        }
        if let Some(ref mac_target) = expected_mac {
            if let Ok(addr) = fs::read_to_string(iface_dir.join("address")) {
                if addr.trim().to_ascii_lowercase() == *mac_target {
                    return true;
                }
            }
        }
        if is_usb_tether_driver(&iface_dir) {
            return true;
        }
    }
    false
}

fn parse_default_route_ifaces(route_table: &str) -> Vec<String> {
    let mut ifaces = Vec::new();
    for line in route_table.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        let iface = cols[0];
        let dest = cols[1];
        let flags = u32::from_str_radix(cols[3], 16).unwrap_or(0);
        // RTF_UP (0x1) and Destination == 0.0.0.0 on a non-loopback interface.
        if iface != "lo" && dest == "00000000" && (flags & 0x1) != 0 {
            ifaces.push(iface.to_owned());
        }
    }
    ifaces
}

fn detect_default_route() -> bool {
    let Ok(contents) = fs::read_to_string("/proc/net/route") else {
        return false;
    };
    for iface in parse_default_route_ifaces(&contents) {
        let iface_dir = Path::new("/sys/class/net").join(&iface);
        if !iface_dir.exists() || interface_has_link(&iface_dir) {
            return true;
        }
    }
    false
}

pub async fn run(
    shared: SharedPhoneState,
    tether_iface: Option<String>,
    tether_mac: Option<String>,
) {
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        let usb_tether = detect_usb_tether(tether_iface.as_deref(), tether_mac.as_deref());
        let internet_online = detect_default_route();
        shared.update(|state| {
            state.transports.usb_tether = usb_tether;
            state.transports.internet_online = internet_online;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_non_loopback_default_routes_only() {
        let sample = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
eth1\t00002A0A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
tap0\t00000000\t0202000A\t0003\t0\t0\t0\t00000000\t0\t0\t0
lo\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0
eth2\t00000000\t0203000A\t0002\t0\t0\t0\t00000000\t0\t0\t0
";
        assert_eq!(parse_default_route_ifaces(sample), vec!["tap0".to_owned()]);
    }
}
