pub mod app;
pub mod media;
pub mod theme;

// Re-export common types so developers only need the SDK
pub use starship_common::constants;
pub use starship_common::errors;
pub use starship_common::types;

pub use app::StarshipApp;
pub use media::MediaController;
pub use starship_protocol;
pub use theme::{ThemeColors, ThemeController};
