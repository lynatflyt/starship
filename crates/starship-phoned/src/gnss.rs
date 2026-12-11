//! Real NMEA 0183 GNSS serial / PTY reader for `starship-phoned`.

use crate::state::now_unix_ms;
use starship_protocol::{
    location_ipc::{LocationFix, LocationState},
    nmea::{parse_sentence, NmeaAccumulator},
};
use std::{
    fs::OpenOptions,
    io::Read,
    os::fd::AsRawFd,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

const RETRY_INTERVAL: Duration = Duration::from_millis(250);
const STALE_AFTER: Duration = Duration::from_secs(3);

enum GnssEvent {
    Opened,
    Fix(LocationFix),
    Disconnected,
}

fn configure_raw_tty(fd: libc::c_int) {
    unsafe {
        if libc::isatty(fd) == 1 {
            let mut termios: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut termios) == 0 {
                libc::cfmakeraw(&mut termios);
                let _ = libc::tcsetattr(fd, libc::TCSANOW, &termios);
            }
        }
    }
}

fn read_device_blocking(path: PathBuf, stop: Arc<AtomicBool>, tx: mpsc::Sender<GnssEvent>) {
    while !stop.load(Ordering::Relaxed) {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(_) => {
                std::thread::sleep(RETRY_INTERVAL);
                continue;
            }
        };

        let fd = file.as_raw_fd();
        configure_raw_tty(fd);
        if tx.blocking_send(GnssEvent::Opened).is_err() {
            return;
        }

        let mut file = file;
        let mut acc = NmeaAccumulator::default();
        let mut line_buf = Vec::<u8>::with_capacity(256);
        let mut read_buf = [0u8; 512];

        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 250) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if rc == 0 {
                continue;
            }
            if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
                && (pfd.revents & libc::POLLIN) == 0
            {
                break;
            }
            match file.read(&mut read_buf) {
                Ok(0) => break,
                Ok(n) => {
                    for &b in &read_buf[..n] {
                        if b == b'\n' {
                            if let Ok(line) = std::str::from_utf8(&line_buf) {
                                if let Some(sentence) = parse_sentence(line) {
                                    if let Some(fix) = acc.apply(sentence, now_unix_ms()) {
                                        if tx.blocking_send(GnssEvent::Fix(fix)).is_err() {
                                            return;
                                        }
                                    }
                                }
                            }
                            line_buf.clear();
                        } else if b != b'\r' {
                            if line_buf.len() < 512 {
                                line_buf.push(b);
                            } else {
                                line_buf.clear();
                            }
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }

        if tx.blocking_send(GnssEvent::Disconnected).is_err() {
            return;
        }
        std::thread::sleep(RETRY_INTERVAL);
    }
}

/// Runs the real NMEA 0183 GNSS device reader, publishing `LocationState` updates
/// and marking the last fix stale if no valid fix arrives within 3 seconds.
pub async fn run(device_path: PathBuf, state_tx: watch::Sender<LocationState>) {
    let device_display = device_path.display().to_string();
    let (ev_tx, mut ev_rx) = mpsc::channel::<GnssEvent>(32);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_guard = Arc::clone(&stop);

    struct StopOnDrop(Arc<AtomicBool>);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let _drop_guard = StopOnDrop(stop_guard);

    let reader_path = device_path.clone();
    tokio::task::spawn_blocking(move || read_device_blocking(reader_path, stop, ev_tx));

    let mut state = LocationState {
        source_ready: false,
        stale: false,
        device: Some(device_display.clone()),
        fix: None,
    };
    let _ = state_tx.send(state.clone());

    let mut last_fix_at: Option<Instant> = None;
    let mut stale_tick = tokio::time::interval(Duration::from_millis(500));
    stale_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            maybe_ev = ev_rx.recv() => {
                let Some(ev) = maybe_ev else {
                    break;
                };
                match ev {
                    GnssEvent::Opened => {
                        state.device = Some(device_display.clone());
                        state.source_ready = true;
                        let _ = state_tx.send(state.clone());
                    }
                    GnssEvent::Fix(fix) => {
                        last_fix_at = Some(Instant::now());
                        state.source_ready = true;
                        state.stale = false;
                        state.fix = Some(fix);
                        let _ = state_tx.send(state.clone());
                    }
                    GnssEvent::Disconnected => {
                        state.source_ready = false;
                        state.stale = state.fix.is_some();
                        let _ = state_tx.send(state.clone());
                    }
                }
            }
            _ = stale_tick.tick() => {
                if let Some(at) = last_fix_at {
                    let is_stale = at.elapsed() > STALE_AFTER;
                    if is_stale && !state.stale {
                        state.stale = true;
                        let _ = state_tx.send(state.clone());
                    }
                }
            }
        }
    }
}

pub fn default_device_path() -> PathBuf {
    Path::new("/dev/ttyACM0").to_path_buf()
}
