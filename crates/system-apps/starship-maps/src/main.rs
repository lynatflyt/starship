use anyhow::Result;
use slint::ComponentHandle;
use starship_sdk::StarshipApp;

slint::include_modules!();

#[tokio::main]
async fn main() -> Result<()> {
    let app = StarshipApp::new("com.starship.maps").await?;
    let theme = app.theme_controller();
    let colors = theme.current_colors().await?;

    let window = Maps::new()?;
    window.set_bg_color(slint::Color::from_argb_encoded(colors.background));

    window.run()?;
    Ok(())
}
