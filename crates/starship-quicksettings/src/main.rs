use anyhow::Result;
use slint::ComponentHandle;
use tracing::{info, warn};
use tracing_subscriber::{fmt, prelude::*, EnvFilter};
use zbus::proxy;

slint::include_modules!();

/// D-Bus proxy for the Starship System1 service
#[proxy(
    interface = "com.starship.System1",
    default_service = "com.starship.System1",
    default_path = "/com/starship/System1"
)]
trait System1 {
    /// Get the current system theme
    #[zbus(property)]
    fn theme(&self) -> zbus::Result<String>;
}

/// Theme colors for light and dark modes
struct ThemeColors {
    background: u32,
    text: u32,
}

impl ThemeColors {
    fn dark() -> Self {
        Self {
            background: 0xFF1e1e1e, // Dark gray
            text: 0xFFffffff,       // White
        }
    }

    fn light() -> Self {
        Self {
            background: 0xFFf5f5f5, // Light gray
            text: 0xFF1e1e1e,       // Dark gray
        }
    }

    fn from_theme_name(name: &str) -> Self {
        match name {
            "light" => Self::light(),
            "dark" | _ => Self::dark(), // Default to dark
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive("starship=debug".parse()?))
        .init();

    info!("Starting QuickSettings");

    let window = QuickSettings::new()?;

    // Try to fetch theme from D-Bus System1 service
    let theme_colors = match fetch_theme_from_dbus() {
        Ok(theme_name) => {
            info!("Fetched theme from System1 service: {}", theme_name);
            ThemeColors::from_theme_name(&theme_name)
        }
        Err(e) => {
            warn!(
                "Failed to fetch theme from D-Bus, using default dark theme: {}",
                e
            );
            ThemeColors::dark()
        }
    };

    // Check for background color argument (overrides D-Bus theme)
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
                info!("Applied background color from CLI argument");
            }
        }
    } else {
        // Apply theme colors from D-Bus
        window.set_bg_color(slint::Color::from_argb_encoded(theme_colors.background));
        window.set_text_color(slint::Color::from_argb_encoded(theme_colors.text));
    }

    window.run()?;
    Ok(())
}

/// Fetch the current theme from the D-Bus System1 service
fn fetch_theme_from_dbus() -> Result<String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    rt.block_on(async {
        let connection = zbus::Connection::session().await?;
        let proxy = System1Proxy::new(&connection).await?;
        let theme = proxy.theme().await?;
        Ok(theme)
    })
}
