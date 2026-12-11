//! Simulated u-blox / NMEA 0183 GNSS device exposed on a real Linux PTY (`<dir>/gnss.tty`).

use crate::wire_log::WireLog;
use anyhow::{bail, Context, Result};
use starship_protocol::{
    ancs::CurrentTime,
    nmea::{encode_gga, encode_rmc},
};
use std::{
    ffi::CStr,
    fs::{self, File},
    io::Write,
    os::fd::{FromRawFd, RawFd},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TICK_INTERVAL: Duration = Duration::from_millis(500);
const ROUTE_WAYPOINTS: &[(f64, f64)] = &[
    (37.7955, -122.3937), // Ferry Building
    (37.8044, -122.4020), // Exploratorium / Pier 15
    (37.8087, -122.4098), // Pier 39
    (37.8065, -122.4324), // Marina Green
    (37.8030, -122.4480), // Crissy Field
    (37.7950, -122.4320), // Pacific Heights
    (37.7897, -122.4014), // Downtown Market St
];

#[derive(Clone, Debug)]
pub struct GnssSimState {
    pub paused: bool,
    pub stale: bool,
    pub detached: bool,
    pub lat: f64,
    pub lon: f64,
    pub heading_deg: f64,
    pub speed_mps: f64,
    pub step_index: usize,
    pub seg_progress: f64,
    pub manual_override: bool,
    pub log_immediate: bool,
}

impl Default for GnssSimState {
    fn default() -> Self {
        Self {
            paused: false,
            stale: false,
            detached: false,
            lat: ROUTE_WAYPOINTS[0].0,
            lon: ROUTE_WAYPOINTS[0].1,
            heading_deg: 315.0,
            speed_mps: 13.4,
            step_index: 0,
            seg_progress: 0.0,
            manual_override: false,
            log_immediate: true,
        }
    }
}

struct PtyPair {
    master: File,
    // Keep slave fd open so EOF isn't triggered when `starship-phoned` isn't attached yet.
    _slave: File,
    slave_path: PathBuf,
}

fn open_raw_pty() -> Result<PtyPair> {
    let mut master_fd: RawFd = -1;
    let mut slave_fd: RawFd = -1;
    let mut name_buf = [0 as libc::c_char; 256];
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            name_buf.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        bail!("openpty failed: {}", std::io::Error::last_os_error());
    }
    unsafe {
        let mut termios: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(slave_fd, &mut termios) == 0 {
            libc::cfmakeraw(&mut termios);
            let _ = libc::tcsetattr(slave_fd, libc::TCSANOW, &termios);
        }
        // Make master non-blocking so writes never stall if no reader is attached.
        let flags = libc::fcntl(master_fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(master_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    let slave_path = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let master = unsafe { File::from_raw_fd(master_fd) };
    let slave = unsafe { File::from_raw_fd(slave_fd) };
    Ok(PtyPair {
        master,
        _slave: slave,
        slave_path: PathBuf::from(slave_path),
    })
}

fn replace_symlink(link_path: &Path, target: &Path) -> Result<()> {
    let _ = fs::remove_file(link_path);
    symlink(target, link_path)
        .with_context(|| format!("symlink {} -> {}", link_path.display(), target.display()))
}

fn compute_bearing(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let dlat = lat2 - lat1;
    let dlon = (lon2 - lon1) * lat1.to_radians().cos();
    let angle = dlon.atan2(dlat).to_degrees();
    angle.rem_euclid(360.0)
}

fn utc_strings() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ct = CurrentTime::from_unix_secs(secs);
    let hhmmss = format!("{:02}{:02}{:02}.00", ct.hours, ct.minutes, ct.seconds);
    let ddmmyy = format!("{:02}{:02}{:02}", ct.day, ct.month, ct.year % 100);
    (hhmmss, ddmmyy)
}

/// Runs the simulated NMEA 0183 GNSS PTY emitter until cancelled.
pub async fn run(
    link_path: PathBuf,
    state: Arc<Mutex<GnssSimState>>,
    wire_log: WireLog,
) -> Result<()> {
    let mut pty: Option<PtyPair> = Some(open_raw_pty()?);
    if let Some(ref p) = pty {
        replace_symlink(&link_path, &p.slave_path)?;
        wire_log.push(
            "NMEA",
            "SIM -> CAR",
            format!("GNSS PTY ready ({})", p.slave_path.display()),
            format!("symlink: {} -> {}", link_path.display(), p.slave_path.display()),
            0,
        );
    }

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(link_path.clone());

    let mut ticker = tokio::time::interval(TICK_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut tick_count: u64 = 0;

    loop {
        ticker.tick().await;
        tick_count += 1;

        let (detached, stale, lat, lon, heading_deg, speed_mps, log_now) = {
            let mut g = state.lock().unwrap();
            if !g.paused && !g.manual_override {
                g.seg_progress += 0.04;
                if g.seg_progress >= 1.0 {
                    g.seg_progress -= 1.0;
                    g.step_index = (g.step_index + 1) % ROUTE_WAYPOINTS.len();
                }
                let (a_lat, a_lon) = ROUTE_WAYPOINTS[g.step_index];
                let (b_lat, b_lon) = ROUTE_WAYPOINTS[(g.step_index + 1) % ROUTE_WAYPOINTS.len()];
                g.lat = a_lat + (b_lat - a_lat) * g.seg_progress;
                g.lon = a_lon + (b_lon - a_lon) * g.seg_progress;
                g.heading_deg = compute_bearing(a_lat, a_lon, b_lat, b_lon);
                g.speed_mps = 13.4;
            } else if g.paused {
                g.speed_mps = 0.0;
            }
            let immediate = g.log_immediate;
            g.log_immediate = false;
            (
                g.detached,
                g.stale,
                g.lat,
                g.lon,
                g.heading_deg,
                g.speed_mps,
                immediate || tick_count % 4 == 0,
            )
        };

        if detached {
            if pty.is_some() {
                pty = None;
                let _ = fs::remove_file(&link_path);
                wire_log.push(
                    "NMEA",
                    "SIM -> CAR",
                    "GNSS PTY detached (device unplugged)",
                    "PTY master/slave closed and symlink removed",
                    0,
                );
            }
            continue;
        }

        if pty.is_none() {
            let new_pty = open_raw_pty()?;
            replace_symlink(&link_path, &new_pty.slave_path)?;
            wire_log.push(
                "NMEA",
                "SIM -> CAR",
                format!("GNSS PTY reattached ({})", new_pty.slave_path.display()),
                format!("symlink: {} -> {}", link_path.display(), new_pty.slave_path.display()),
                0,
            );
            pty = Some(new_pty);
        }

        if stale {
            continue;
        }

        let (hhmmss, ddmmyy) = utc_strings();
        let gga = encode_gga(&hhmmss, lat, lon, 1, 11, 1.3, 14.2);
        let rmc = encode_rmc(&hhmmss, &ddmmyy, true, lat, lon, speed_mps, heading_deg);

        if let Some(ref mut p) = pty {
            let _ = p.master.write_all(gga.as_bytes());
            let _ = p.master.write_all(rmc.as_bytes());
        }

        if log_now {
            let combined = format!("{}{}", gga.trim_end(), format!("\n{}", rmc.trim_end()));
            wire_log.push(
                "NMEA",
                "SIM -> CAR",
                format!(
                    "$GNGGA + $GNRMC ({lat:.4}°, {lon:.4}°, {:.1} km/h, {heading_deg:.0}°)",
                    speed_mps * 3.6
                ),
                combined,
                gga.len() + rmc.len(),
            );
        }
    }
}
