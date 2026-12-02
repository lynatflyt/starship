use anyhow::{bail, ensure, Result};
use protostar_types::signals::{DriverDoorAjar, DriverDoorLocked, EngineRpm, VehicleSpeed};
use std::{env, path::PathBuf};

#[derive(Clone, Debug)]
pub struct Options {
    pub directory: PathBuf,
    pub speed: VehicleSpeed,
    pub rpm: EngineRpm,
    pub door: DriverDoorAjar,
    pub locked: DriverDoorLocked,
    pub fragment_packets: bool,
    pub group: Option<u32>,
    pub connect_socket: Option<PathBuf>,
    pub cluster: bool,
    pub both: bool,
    pub vehicled: Option<PathBuf>,
    pub vehicle_socket: Option<PathBuf>,
    pub start_detached: bool,
}

const USAGE: &str = "Usage: protostar-bench [OPTIONS]
  --directory PATH         State/device directory (default: .protostar/visualizer)
  --door open|closed       Initial driver door state (default: open)
  --speed KM_H             Initial vehicle speed 0..=655.35 (default: 0)
  --rpm RPM                Initial engine RPM 0..=65535 (default: 0)
  --lock locked|unlocked   Initial driver lock state (default: unlocked)
  --fragment-packets       Chunk serial writes to 32-byte fragments
  --group GID              Restrict PTY group ownership
  --connect-socket PATH    Connect to a QEMU chardev Unix socket instead of creating a PTY
  --cluster                Launch managed starship-vehicled and starshipd cluster
  --both                   Launch managed starship-vehicled and starshipd cluster + infotainment
  --vehicled PATH          Override starship-vehicled binary path
  --vehicle-socket PATH    Subscribe to an external starship-vehicled IPC socket
  --start-detached         Start without initially attaching the PTY";

impl Options {
    pub fn parse() -> Result<Self> {
        Self::parse_from(env::args().skip(1))
    }

    pub fn parse_from<I, S>(iter: I) -> Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut opts = Self {
            directory: PathBuf::from(".protostar/visualizer"),
            speed: VehicleSpeed::from_kmh_x100(0),
            rpm: EngineRpm::new(0),
            door: DriverDoorAjar::OPEN,
            locked: DriverDoorLocked::UNLOCKED,
            fragment_packets: false,
            group: None,
            connect_socket: None,
            cluster: false,
            both: false,
            vehicled: None,
            vehicle_socket: None,
            start_detached: false,
        };

        let args: Vec<String> = iter.into_iter().map(|s| s.as_ref().to_owned()).collect();
        let mut i = 0;
        while i < args.len() {
            let arg = args[i].as_str();
            let next = |idx: &mut usize, flag: &str| -> Result<String> {
                *idx += 1;
                args.get(*idx)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("missing value for {flag}"))
            };
            match arg {
                "-h" | "--help" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                "--directory" => opts.directory = PathBuf::from(next(&mut i, arg)?),
                "--door" => {
                    let val = next(&mut i, arg)?;
                    opts.door = match val.as_str() {
                        "open" => DriverDoorAjar::OPEN,
                        "closed" => DriverDoorAjar::CLOSED,
                        _ => bail!("invalid --door value {val:?} (expected open or closed)"),
                    };
                }
                "--speed" => {
                    let val = next(&mut i, arg)?;
                    let parsed: f64 = val
                        .parse()
                        .map_err(|_| anyhow::anyhow!("invalid --speed {val:?}"))?;
                    ensure!(
                        parsed.is_finite() && (0.0..=655.35).contains(&parsed),
                        "speed must be between 0 and 655.35 km/h"
                    );
                    opts.speed = VehicleSpeed::try_from(parsed)?;
                }
                "--rpm" => {
                    let val = next(&mut i, arg)?;
                    let parsed: u16 = val
                        .parse()
                        .map_err(|_| anyhow::anyhow!("invalid --rpm {val:?}"))?;
                    opts.rpm = EngineRpm::from(parsed);
                }
                "--lock" => {
                    let val = next(&mut i, arg)?;
                    opts.locked = match val.as_str() {
                        "locked" => DriverDoorLocked::LOCKED,
                        "unlocked" => DriverDoorLocked::UNLOCKED,
                        _ => bail!("invalid --lock value {val:?} (expected locked or unlocked)"),
                    };
                }
                "--fragment-packets" => opts.fragment_packets = true,
                "--group" => {
                    let val = next(&mut i, arg)?;
                    opts.group = Some(
                        val.parse()
                            .map_err(|_| anyhow::anyhow!("invalid --group {val:?}"))?,
                    );
                }
                "--connect-socket" => opts.connect_socket = Some(PathBuf::from(next(&mut i, arg)?)),
                "--cluster" => opts.cluster = true,
                "--both" => opts.both = true,
                "--vehicled" => opts.vehicled = Some(PathBuf::from(next(&mut i, arg)?)),
                "--vehicle-socket" => opts.vehicle_socket = Some(PathBuf::from(next(&mut i, arg)?)),
                "--start-detached" => opts.start_detached = true,
                unknown => bail!("unknown argument: {unknown}\n{USAGE}"),
            }
            i += 1;
        }

        let host_targets = usize::from(opts.cluster)
            + usize::from(opts.both)
            + usize::from(opts.vehicled.is_some())
            + usize::from(opts.vehicle_socket.is_some());
        ensure!(
            host_targets <= 1,
            "--cluster, --both, --vehicled, and --vehicle-socket are mutually exclusive"
        );
        ensure!(
            !(opts.start_detached
                && (opts.vehicle_socket.is_some() || opts.connect_socket.is_some())),
            "--start-detached requires managed PTY mode"
        );
        ensure!(
            !(opts.connect_socket.is_some() && opts.group.is_some()),
            "--group applies only to local PTY mode"
        );
        ensure!(
            !(opts.connect_socket.is_some() && (opts.cluster || opts.both || opts.vehicled.is_some())),
            "--connect-socket cannot be combined with local managed processes"
        );
        Ok(opts)
    }
}
