use anyhow::Result;
use futures_util::StreamExt;
// Re-export media types for SDK users
pub use starship_protocol::media::{
    MediaActionType, MediaCommand, MediaCommandType, MediaMetadata, PlaybackState, PlaybackStatus,
};
use starship_protocol::SystemProxy;
use tokio::sync::broadcast;
use zbus::Connection;

pub struct MediaController {
    app_id: String,
    system_proxy: SystemProxy<'static>,
    command_rx: broadcast::Receiver<MediaCommand>,
    // we keep the task handle to abort it on drop if necessary,
    // though strictly speaking in this architecture the app usually runs until exit.
    _listener_task: tokio::task::JoinHandle<()>,
}

impl MediaController {
    pub(crate) async fn new(
        app_id: String,
        _conn: Connection,
        system_proxy: SystemProxy<'static>,
    ) -> Result<Self> {
        // Register as a media player
        system_proxy.register_media_player(&app_id).await?;

        // Setup command listener
        let (tx, rx) = broadcast::channel(16);
        let app_id_clone = app_id.clone();
        let proxy_clone = system_proxy.clone();

        let task = tokio::spawn(async move {
            let mut stream = proxy_clone.receive_media_command().await.unwrap();

            while let Some(signal) = stream.next().await {
                // Check if the command is for us
                let args = signal.args();
                if let Ok(args) = args {
                    if args.target_app_id == app_id_clone {
                        let _ = tx.send(args.command);
                    }
                }
            }
        });

        Ok(Self {
            app_id,
            system_proxy,
            command_rx: rx,
            _listener_task: task,
        })
    }
    /// Update playback state and metadata
    pub async fn update_state(&self, state: PlaybackState, meta: MediaMetadata) -> Result<()> {
        self.system_proxy
            .update_media_state(&self.app_id, state, meta)
            .await?;
        Ok(())
    }

    /// Subscribe to media commands (Play, Pause, Next, etc.) from the system
    pub fn subscribe_commands(&self) -> broadcast::Receiver<MediaCommand> {
        self.command_rx.resubscribe()
    }
}
