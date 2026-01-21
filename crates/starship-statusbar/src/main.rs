use anyhow::Result;
use slint::ComponentHandle;
use tracing::info;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

slint::include_modules!();

fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive("starship=debug".parse()?))
        .init();

    info!("Starting StatusBar");

    let window = StatusBar::new()?;

    // Check for background color argument
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|arg| arg == "--bg-color") {
        if let Some(color_str) = args.get(pos + 1) {
            let hex = color_str.trim_start_matches('#');
            if let Ok(color_val) = u32::from_str_radix(hex, 16) {
                let argb = if hex.len() <= 6 {
                    0xFF000000 | color_val
                } else {
                    color_val
                };
                window.set_bg_color(slint::Color::from_argb_encoded(argb));
            }
        }
    }

    window.run()?;
    Ok(())
}
