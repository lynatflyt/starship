use crate::media::MediaController;
use crate::theme::ThemeController;
use anyhow::Result;
use starship_protocol::SystemProxy;
use zbus::Connection;

pub struct StarshipApp {
    app_id: String,
    conn: Connection,
    system_proxy: SystemProxy<'static>,
}

impl StarshipApp {
    /// Initialize the SDK with the given App ID
    pub async fn new(app_id: &str) -> Result<Self> {
        let conn = Connection::session().await?;
        let system_proxy = SystemProxy::new(&conn).await?;

        Ok(Self {
            app_id: app_id.to_string(),
            conn,
            system_proxy,
        })
    }

    /// Create a MediaController to interact with the media system
    pub async fn media_controller(&self) -> Result<MediaController> {
        MediaController::new(
            self.app_id.clone(),
            self.conn.clone(),
            self.system_proxy.clone(),
        )
        .await
    }

    /// Create a ThemeController to access system colors
    pub fn theme_controller(&self) -> ThemeController<'_> {
        ThemeController::new(&self.system_proxy)
    }

    /// Access the underlying system proxy
    pub fn system_proxy(&self) -> &SystemProxy<'static> {
        &self.system_proxy
    }

    // TODO: Add config controller here
}
