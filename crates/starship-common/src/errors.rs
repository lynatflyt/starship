use thiserror::Error;

#[derive(Error, Debug)]
pub enum StarshipError {
    #[error("Failed to initialize compositor: {0}")]
    CompositorInit(String),

    #[error("Backend error: {0}")]
    Backend(String),

    #[error("D-Bus communication error: {0}")]
    Dbus(String),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, StarshipError>;
