mod secrets;
mod service;
mod storage;

use anyhow::Result;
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
    let service = SystemService::new(storage);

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

    println!("\n========================================");
    println!("  System State Daemon Running!");
    println!("========================================");
    println!("  Service: {}", DBUS_SYSTEM_NAME);
    println!("  Path: {}", DBUS_SYSTEM_PATH);
    println!("========================================\n");

    // Keep running
    std::future::pending::<()>().await;

    Ok(())
}
