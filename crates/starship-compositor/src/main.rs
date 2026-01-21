mod backends;
mod state;

use anyhow::Result;
use tracing::info;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

fn main() -> Result<()> {
    // Initialize logging
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive("starship=debug".parse()?))
        .init();

    info!("Starting Starship compositor");

    #[cfg(feature = "winit")]
    {
        info!("Using winit backend (nested mode)");
        backends::winit::run()?;
    }

    #[cfg(not(feature = "winit"))]
    {
        anyhow::bail!("No backend enabled. Enable the 'winit' feature for development.");
    }

    Ok(())
}
