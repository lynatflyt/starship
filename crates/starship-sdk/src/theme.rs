use anyhow::Result;
use starship_protocol::SystemProxy;

#[derive(Debug, Clone, Copy)]
pub struct ThemeColors {
    pub background: u32,
    pub text: u32,
}

impl ThemeColors {
    pub const DARK: Self = Self {
        background: 0xFF1e1e1e, // Dark gray
        text: 0xFFffffff,       // White
    };

    pub const LIGHT: Self = Self {
        background: 0xFFf5f5f5, // Light gray
        text: 0xFF1e1e1e,       // Dark gray
    };

    pub fn from_name(name: &str) -> Self {
        match name {
            "light" => Self::LIGHT,
            "dark" | _ => Self::DARK,
        }
    }
}

pub struct ThemeController<'a> {
    proxy: &'a SystemProxy<'a>,
}

impl<'a> ThemeController<'a> {
    pub fn new(proxy: &'a SystemProxy<'a>) -> Self {
        Self { proxy }
    }

    /// Get the current system theme colors
    pub async fn current_colors(&self) -> Result<ThemeColors> {
        let name = self.proxy.theme().await?;
        Ok(ThemeColors::from_name(&name))
    }

    /// Get the raw theme name (e.g., "dark", "light")
    pub async fn current_name(&self) -> Result<String> {
        Ok(self.proxy.theme().await?)
    }
}
