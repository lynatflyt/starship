use anyhow::{bail, Context, Result};
use iphone_sim::{
    control::{AuthPolicy, SimCommand, SimReply},
    gui::run_qt_gui,
    run_simulator_with_qemu_mon, send_command, BenchEngine, SimPaths,
};
use starship_protocol::phone_ipc::NotificationCategory;
use std::{env, path::PathBuf};
use tokio::signal::unix::{signal, SignalKind};

fn print_usage() {
    println!(
        r#"iphone-sim — External iPhone + NMEA GNSS protocol simulator for Starship

Usage:
  iphone-sim [--dir DIR] [--qemu-mon SOCK] [gui]   Launch the Qt 6 iPhone Bench GUI (default)
  iphone-sim [--dir DIR] [--qemu-mon SOCK] serve   Run headlessly without a GUI window
  iphone-sim [--dir DIR] status
  iphone-sim [--dir DIR] plug
  iphone-sim [--dir DIR] unplug
  iphone-sim [--dir DIR] internet <on|off>
  iphone-sim [--dir DIR] battery <0..100> [--charging true|false]
  iphone-sim [--dir DIR] notify <title> <message> [--app <bundle_id>] [--category message|call|calendar|nav|other]
  iphone-sim [--dir DIR] send-map <lat> <lon> <label> [--url <url>]
  iphone-sim [--dir DIR] auth <approve|deny>
  iphone-sim [--dir DIR] media <play|pause|next|prev>
  iphone-sim [--dir DIR] gps <pause|resume|stale|live|detach|attach>
  iphone-sim [--dir DIR] gps jump <lat> <lon>

Defaults:
  --dir defaults to ./.iphone-sim (or $STARSHIP_IPHONE_SIM_DIR).
  --qemu-mon defaults to ./.protostar/qemu/infotainment/qemu-mon.sock (or $STARSHIP_QEMU_MON_SOCK).
  Running `gui` or `serve` exports:
    STARSHIP_GNSS_DEVICE=<dir>/gnss.tty
    USBMUXD_SOCKET_ADDRESS=UNIX:<dir>/usbmuxd.sock
    STARSHIP_BLUEZ_BUS=unix:path=<dir>/bluez.bus
"#
    );
}

fn parse_category(s: &str) -> Result<NotificationCategory> {
    match s {
        "message" | "msg" => Ok(NotificationCategory::Message),
        "call" => Ok(NotificationCategory::IncomingCall),
        "missed" => Ok(NotificationCategory::MissedCall),
        "calendar" | "cal" => Ok(NotificationCategory::Calendar),
        "nav" | "navigation" => Ok(NotificationCategory::Navigation),
        "social" => Ok(NotificationCategory::Social),
        "other" => Ok(NotificationCategory::Other),
        _ => bail!("unknown category '{s}'"),
    }
}

fn print_reply(reply: SimReply) -> Result<()> {
    match reply {
        SimReply::Ok { detail } => {
            println!("{detail}");
            Ok(())
        }
        SimReply::Status { status } => {
            println!("Device:        {}", status.device_name);
            println!("USB Plugged:   {}", status.plugged_in);
            println!("BLE Connected: {}", status.ble_connected);
            println!(
                "Internet:      enabled={} active={} ({})",
                status.internet_enabled, status.internet_active, status.internet_backend
            );
            println!(
                "Battery:       {}% (charging={})",
                status.battery_percent, status.battery_charging
            );
            println!("Auth Policy:   {:?}", status.auth_policy);
            println!("Notifications: {}", status.active_notifications);
            println!("Media:         {} ({})", status.media_status, status.media_track);
            println!(
                "GNSS:          ({:.5}, {:.5}) paused={} stale={} detached={}",
                status.gps_lat,
                status.gps_lon,
                status.gps_paused,
                status.gps_stale,
                status.gps_detached
            );
            println!("Endpoints:");
            println!("  STARSHIP_GNSS_DEVICE={}", status.gnss_tty);
            println!("  USBMUXD_SOCKET_ADDRESS=UNIX:{}", status.usbmuxd_sock);
            println!("  STARSHIP_BLUEZ_BUS={}", status.bluez_bus);
            Ok(())
        }
        SimReply::Err { message } => bail!("{message}"),
    }
}

fn resolve_abs_dir(dir: PathBuf) -> Result<PathBuf> {
    if dir.is_absolute() {
        Ok(dir)
    } else {
        Ok(env::current_dir()?.join(dir))
    }
}

fn main() -> Result<()> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        print_usage();
        return Ok(());
    }

    let mut dir = env::var_os("STARSHIP_IPHONE_SIM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".iphone-sim"));
    let mut qemu_mon: Option<PathBuf> = None;

    while let Some(flag) = args.first().map(String::as_str) {
        match flag {
            "--dir" => {
                if args.len() < 2 {
                    bail!("--dir requires a directory path");
                }
                dir = PathBuf::from(args[1].clone());
                args.drain(0..2);
            }
            "--qemu-mon" => {
                if args.len() < 2 {
                    bail!("--qemu-mon requires a socket path");
                }
                qemu_mon = Some(PathBuf::from(args[1].clone()));
                args.drain(0..2);
            }
            _ => break,
        }
    }

    if args
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        print_usage();
        return Ok(());
    }

    let subcmd = args.first().cloned().unwrap_or_else(|| "gui".to_owned());
    if subcmd == "gui" {
        let abs_dir = resolve_abs_dir(dir)?;
        let paths = SimPaths::from_dir(&abs_dir);
        println!("iPhone Bench (Qt 6) serving real iPhone + GNSS protocols:");
        println!("  STARSHIP_GNSS_DEVICE={}", paths.gnss_tty.display());
        println!(
            "  USBMUXD_SOCKET_ADDRESS=UNIX:{}",
            paths.usbmuxd_sock.display()
        );
        println!("  STARSHIP_BLUEZ_BUS={}", paths.bluez_bus_address());
        let engine = BenchEngine::start_with_qemu_mon(abs_dir, qemu_mon)?;
        let res = run_qt_gui(&engine);
        drop(engine);
        return res;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("build tokio runtime")?;

    rt.block_on(async move {
        match subcmd.as_str() {
            "serve" => {
                let abs_dir = resolve_abs_dir(dir)?;
                let paths = SimPaths::from_dir(&abs_dir);
                println!("iphone-sim serving real iPhone + GNSS protocols (headless):");
                println!("  export STARSHIP_GNSS_DEVICE={}", paths.gnss_tty.display());
                println!(
                    "  export USBMUXD_SOCKET_ADDRESS=UNIX:{}",
                    paths.usbmuxd_sock.display()
                );
                println!("  export STARSHIP_BLUEZ_BUS={}", paths.bluez_bus_address());
                println!(
                    "Control with: iphone-sim --dir {} <status|plug|unplug|internet|notify|send-map|battery|auth|media|gps>",
                    abs_dir.display()
                );
                let mut terminate = signal(SignalKind::terminate())?;
                run_simulator_with_qemu_mon(abs_dir, qemu_mon, async move {
                    tokio::select! {
                        _ = terminate.recv() => {}
                        _ = tokio::signal::ctrl_c() => {}
                    }
                })
                .await
            }
            "status" => print_reply(send_command(&dir, &SimCommand::Status).await?),
            "plug" => print_reply(send_command(&dir, &SimCommand::Plug).await?),
            "unplug" => print_reply(send_command(&dir, &SimCommand::Unplug).await?),
            "internet" => {
                let enabled = match args.get(1).map(String::as_str) {
                    Some("on" | "true" | "1" | "up") => true,
                    Some("off" | "false" | "0" | "down") => false,
                    _ => bail!("usage: iphone-sim internet <on|off>"),
                };
                print_reply(send_command(&dir, &SimCommand::SetInternet { enabled }).await?)
            }
            "battery" => {
                let pct: u8 = args
                    .get(1)
                    .context("usage: iphone-sim battery <0..100> [--charging true|false]")?
                    .parse()
                    .context("battery percent must be 0..100")?;
                let mut charging = None;
                if args.get(2).map(String::as_str) == Some("--charging") {
                    let raw = args.get(3).context("--charging requires true or false")?;
                    charging = Some(raw.parse::<bool>().context("--charging must be true|false")?);
                }
                print_reply(
                    send_command(&dir, &SimCommand::SetBattery { percent: pct, charging }).await?,
                )
            }
            "notify" => {
                let title = args
                    .get(1)
                    .context("usage: iphone-sim notify <title> <message> [--app BUNDLE] [--category CAT]")?
                    .clone();
                let message = args
                    .get(2)
                    .context("usage: iphone-sim notify <title> <message>")?
                    .clone();
                let mut app_id = "com.apple.MobileSMS".to_owned();
                let mut category = NotificationCategory::Message;
                let mut i = 3;
                while i < args.len() {
                    match args[i].as_str() {
                        "--app" => {
                            app_id = args.get(i + 1).context("--app requires bundle id")?.clone();
                            i += 2;
                        }
                        "--category" => {
                            category = parse_category(
                                args.get(i + 1).context("--category requires value")?,
                            )?;
                            i += 2;
                        }
                        other => bail!("unknown flag '{other}'"),
                    }
                }
                print_reply(
                    send_command(
                        &dir,
                        &SimCommand::Notify {
                            app_id,
                            title,
                            message,
                            category,
                            positive_label: Some("Accept".to_owned()),
                            negative_label: Some("Dismiss".to_owned()),
                        },
                    )
                    .await?,
                )
            }
            "send-map" => {
                let lat: f64 = args
                    .get(1)
                    .context("usage: iphone-sim send-map <lat> <lon> <label> [--url URL]")?
                    .parse()
                    .context("invalid lat")?;
                let lon: f64 = args.get(2).context("missing lon")?.parse().context("invalid lon")?;
                let label = args.get(3).context("missing label")?.clone();
                let raw_url = if args.get(4).map(String::as_str) == Some("--url") {
                    Some(args.get(5).context("--url requires value")?.clone())
                } else {
                    Some(format!("https://maps.apple.com/?ll={lat:.5},{lon:.5}"))
                };
                print_reply(
                    send_command(
                        &dir,
                        &SimCommand::SendMap {
                            lat,
                            lon,
                            label,
                            raw_url,
                        },
                    )
                    .await?,
                )
            }
            "auth" => {
                let policy = match args.get(1).map(String::as_str) {
                    Some("approve") => AuthPolicy::Approve,
                    Some("deny") => AuthPolicy::Deny,
                    _ => bail!("usage: iphone-sim auth <approve|deny>"),
                };
                print_reply(send_command(&dir, &SimCommand::SetAuthPolicy { policy }).await?)
            }
            "media" => {
                let action = args
                    .get(1)
                    .context("usage: iphone-sim media <play|pause|next|prev>")?
                    .clone();
                print_reply(send_command(&dir, &SimCommand::Media { action }).await?)
            }
            "gps" => {
                let cmd = match args.get(1).map(String::as_str) {
                    Some("pause") => SimCommand::GpsPause { paused: true },
                    Some("resume") => SimCommand::GpsPause { paused: false },
                    Some("stale") => SimCommand::GpsStale { stale: true },
                    Some("live") => SimCommand::GpsStale { stale: false },
                    Some("detach") => SimCommand::GpsDetach { detached: true },
                    Some("attach") => SimCommand::GpsDetach { detached: false },
                    Some("jump") => {
                        let lat: f64 = args
                            .get(2)
                            .context("usage: iphone-sim gps jump <lat> <lon>")?
                            .parse()
                            .context("invalid lat")?;
                        let lon: f64 = args
                            .get(3)
                            .context("missing lon")?
                            .parse()
                            .context("invalid lon")?;
                        SimCommand::GpsJump { lat, lon }
                    }
                    _ => bail!("usage: iphone-sim gps <pause|resume|stale|live|detach|attach|jump <lat> <lon>>"),
                };
                print_reply(send_command(&dir, &cmd).await?)
            }
            other => bail!("unknown subcommand '{other}' (run `iphone-sim --help`)"),
        }
    })
}
