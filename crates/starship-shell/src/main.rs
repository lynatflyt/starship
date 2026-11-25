use starship_protocol::{
    protostar::{Reading, WriteMode},
    vehicle_ipc::{checked_length, decode, encode, Request, Response, State, LOCAL_SOCKET},
    vehicle_signals::{ChassisSignal, EngineSignal, SecuritySignal, VehicleSignal, VehicleValue},
};
use std::{
    env,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

const FEED_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);

slint::slint! {
    import { VerticalBox } from "std-widgets.slint";

    export component Cluster inherits Window {
        in property <string> feed-status: "Waiting for vehicled";
        in property <string> adapter: "Adapter disconnected";
        in property <string> details;
        in property <string> capabilities;
        in property <string> speed: "—";
        in property <string> door: "Door status unavailable";
        in property <bool> door-open;
        in property <string> rpm: "Engine speed unavailable";
        in property <string> driver-lock: "Driver lock unavailable";

        title: "Cluster";
        no-frame: true;
        background: #111922;
        preferred-width: 800px;
        preferred-height: 420px;

        VerticalBox {
            padding: 24px;
            spacing: 12px;
            alignment: center;

            Text { text: root.feed-status; color: #a8b7c6; font-size: 15px; horizontal-alignment: center; }
            Text { text: root.adapter; color: #e7edf4; font-size: 26px; horizontal-alignment: center; }
            Text { text: root.details; color: #a8b7c6; font-size: 15px; horizontal-alignment: center; }
            Text { text: root.capabilities; color: #a8b7c6; font-size: 15px; horizontal-alignment: center; wrap: word-wrap; }
            Text { text: root.speed; color: #e7edf4; font-size: 56px; horizontal-alignment: center; }
            Text { text: root.door; color: root.door-open ? #ffb86e : #e7edf4; font-size: 23px; horizontal-alignment: center; }
            Text { text: root.rpm; color: #e7edf4; font-size: 23px; horizontal-alignment: center; }
            Text { text: root.driver-lock; color: #e7edf4; font-size: 23px; horizontal-alignment: center; }
        }
    }
}

fn render_snapshot(window: &Cluster, snapshot: Option<State>) {
    let status = match &snapshot {
        None => "Disconnected from vehicled",
        Some(state) if !state.cluster_connected => "Vehicle feed unavailable",
        Some(state) if state.source_ready => "Vehicle source ready",
        Some(_) => "Vehicle source unavailable",
    };
    window.set_feed_status(status.into());
    let snapshot = snapshot.unwrap_or_default();

    if let Some(manifest) = &snapshot.adapter {
        window.set_adapter(manifest.adapter.name.as_str().into());
        let mode = match manifest.write_mode {
            WriteMode::ListenOnly => "Listen-only",
            WriteMode::Enabled => "Adapter reports write support",
        };
        window.set_details(
            format!(
                "ProtoStar {} · {} · firmware {} · {mode}",
                manifest.protocol_version,
                manifest.adapter.profile,
                manifest.adapter.firmware_version,
            )
            .into(),
        );
    } else {
        window.set_adapter(if snapshot.adapter_connected {
            "Adapter connected".into()
        } else {
            "Adapter disconnected".into()
        });
        window.set_details("".into());
    }
    window.set_capabilities(
        snapshot
            .signals
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ")
            .into(),
    );

    let speed = match snapshot.reading(VehicleSignal::Chassis(ChassisSignal::Speed)) {
        Some(Reading::Current(VehicleValue::SpeedKmh(speed))) => Some(format!("{speed:.2} km/h")),
        Some(Reading::Stale) => Some("Speed stale".into()),
        _ => None,
    };
    window.set_speed(speed.as_deref().unwrap_or("—").into());

    let door = match snapshot.reading(VehicleSignal::Security(SecuritySignal::DriverDoorAjar)) {
        Some(Reading::Current(VehicleValue::DriverDoorAjar(ajar))) => Some(ajar),
        _ => None,
    };
    window.set_door_open(door == Some(true));
    window.set_door(
        match door {
            Some(true) => "Driver door open",
            Some(false) => "Driver door closed",
            None => "Door status unavailable",
        }
        .into(),
    );

    let rpm = match snapshot.reading(VehicleSignal::Engine(EngineSignal::Rpm)) {
        Some(Reading::Current(VehicleValue::EngineRpm(rpm))) => Some(format!("{rpm} rpm")),
        Some(Reading::Stale) => Some("Engine speed stale".into()),
        _ => None,
    };
    window.set_rpm(rpm.as_deref().unwrap_or("Engine speed unavailable").into());

    let locked = match snapshot.reading(VehicleSignal::Security(SecuritySignal::DriverDoorLocked)) {
        Some(Reading::Current(VehicleValue::DriverDoorLocked(locked))) => Some(locked),
        _ => None,
    };
    window.set_driver_lock(
        match locked {
            Some(true) => "Driver door locked",
            Some(false) => "Driver door unlocked",
            None => "Driver lock unavailable",
        }
        .into(),
    );
}

fn subscribe(path: &Path, mut on_state: impl FnMut(State) -> io::Result<()>) -> io::Result<()> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(FEED_TIMEOUT))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.write_all(&encode(&Request::Subscribe)?)?;
    let mut has_snapshot = false;
    loop {
        let mut length = [0; 4];
        stream.read_exact(&mut length)?;
        let mut payload = vec![0; checked_length(u32::from_be_bytes(length))?];
        stream.read_exact(&mut payload)?;
        match decode::<Response>(&payload)? {
            Response::State { state } => {
                on_state(state)?;
                has_snapshot = true;
            }
            Response::Heartbeat if has_snapshot => {}
            Response::Denied => return Err(io::ErrorKind::PermissionDenied.into()),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected vehicle response",
                ))
            }
        }
    }
}

fn follow_vehicle(path: &Path, window: slint::Weak<Cluster>, trace: bool) {
    let publish = |snapshot| {
        window.upgrade_in_event_loop(move |window| {
            render_snapshot(&window, snapshot);
            if trace {
                eprintln!(
                    "Cluster vehicle UI: {} | {} | {} | {} | {} | {} | {}",
                    window.get_adapter(),
                    window.get_details(),
                    window.get_speed(),
                    window.get_door(),
                    window.get_feed_status(),
                    window.get_rpm(),
                    window.get_driver_lock(),
                );
            }
        })
    };

    let mut disconnected = false;
    loop {
        let result = subscribe(path, |snapshot| {
            disconnected = false;
            publish(Some(snapshot)).map_err(io::Error::other)
        });
        if !disconnected {
            if let Err(error) = result {
                if trace {
                    eprintln!(
                        "Cluster vehicle subscription at {} ended: {error}",
                        path.display()
                    );
                }
            }
            if publish(None).is_err() {
                return;
            }
            disconnected = true;
        }
        thread::sleep(RETRY_INTERVAL);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let window = Cluster::new()?;
    let socket = env::var_os("STARSHIP_VEHICLE_LOCAL_SOCKET")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("XDG_RUNTIME_DIR").map(|runtime| PathBuf::from(runtime).join(LOCAL_SOCKET))
        });
    if let Some(path) = socket {
        let weak = window.as_weak();
        let trace = env::var_os("STARSHIP_TRACE_VEHICLE_UI").is_some();
        thread::spawn(move || follow_vehicle(&path, weak, trace));
    } else {
        window.set_feed_status("Vehicled socket unavailable".into());
    }
    window.run()?;
    Ok(())
}
