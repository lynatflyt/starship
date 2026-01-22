mod process;
mod secrets;
mod service;
mod storage;

use anyhow::Result;
use process::ProcessManager;
use service::SystemService;
use starship_common::{DBUS_SYSTEM_NAME, DBUS_SYSTEM_PATH};
use storage::StorageManager;
use tracing::info;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};
use zbus::connection::Builder as ConnectionBuilder;

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize logging
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive("starship=debug".parse()?))
        .init();

    info!("Starting Starship System Daemon");

    // Initialize subsystems
    let storage = StorageManager::new()?;
    let process_manager = ProcessManager::new();

    // Check if CLI is enabled (Dev Mode)
    let args: Vec<String> = std::env::args().collect();
    let enable_cli = args.contains(&"--cli".to_string());

    // Parse args for services to spawn
    // Format: --service name=/path/to/binary
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--service" && i + 2 < args.len() {
            let name = args[i + 1].clone();
            let path = args[i + 2].clone();

            if enable_cli {
                info!(
                    "Registering service (waiting for start): {} -> {}",
                    name, path
                );
                process_manager.register_service(name, path);
            } else {
                info!("Configuring and starting service: {} -> {}", name, path);
                process_manager.start_service(name, path);
            }
            i += 3;
        } else {
            i += 1;
        }
    }

    let service = SystemService::new(storage, process_manager.clone());

    // Connect to session bus and register service
    let _connection = ConnectionBuilder::session()?
        .name(DBUS_SYSTEM_NAME)?
        .serve_at(DBUS_SYSTEM_PATH, service)?
        .build()
        .await?;

    info!(
        name = DBUS_SYSTEM_NAME,
        path = DBUS_SYSTEM_PATH,
        "D-Bus service registered"
    );

    if enable_cli {
        let pm_cli = process_manager.clone();
        let rt_handle = tokio::runtime::Handle::current();

        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut buffer = String::new();
            loop {
                buffer.clear();
                if stdin.read_line(&mut buffer).is_ok() {
                    let input = buffer.trim();
                    if input.is_empty() {
                        continue;
                    }

                    let parts: Vec<&str> = input.split_whitespace().collect();
                    match parts[0] {
                        "help" => {
                            println!("Available commands:");
                            println!("  start <name>        Start a registered service");
                            println!("  run <name> <path>   Register and start a new service");
                            println!("  kill <name>         Stop a running service");
                            println!("  list                List running services");
                            println!("  status              Show daemon status");
                        }
                        "list" => {
                            let running = pm_cli.list_services();
                            println!("Running services: {:?}", running);
                        }
                        "kill" => {
                            if let Some(name) = parts.get(1) {
                                // Enter runtime context to allow internal tokio usage if needed
                                let _guard = rt_handle.enter();
                                pm_cli.stop_service(name);
                            } else {
                                println!("Usage: kill <name>");
                            }
                        }
                        "start" => {
                            if let Some(name) = parts.get(1) {
                                let _guard = rt_handle.enter();
                                if pm_cli.start_registered_service(name) {
                                    println!("Service '{}' started.", name);
                                } else {
                                    println!("Service '{}' not found. Use 'run' to add it.", name);
                                }
                            } else {
                                println!("Usage: start <name>");
                            }
                        }
                        "run" => {
                            if parts.len() >= 3 {
                                let name = parts[1].to_string();
                                let path = parts[2].to_string();
                                let _guard = rt_handle.enter();
                                pm_cli.start_service(name, path);
                            } else {
                                println!("Usage: run <name> <path>");
                            }
                        }
                        "status" => {
                            println!("Starship System Daemon is active.");
                        }
                        _ => println!("Unknown command. Type 'help'."),
                    }
                }
            }
        });
    }

    println!("\n========================================");
    println!("  System State Daemon Running!");
    println!("========================================");
    println!("  Service: {}", DBUS_SYSTEM_NAME);
    println!("  Path: {}", DBUS_SYSTEM_PATH);
    if enable_cli {
        println!("  CLI: Type 'help' for commands");
    } else {
        println!("  CLI: Disabled (Run with --cli to enable)");
    }
    println!("========================================\n");

    // Keep running
    std::future::pending::<()>().await;

    Ok(())
}
