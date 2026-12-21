use crate::{
    ipc::Endpoint, outbound::SessionQueue, protostar_source::ProtoStarSource,
    vhal_source::VhalSource,
};
use anyhow::{bail, Result};
use serde_json::Value;
use starship_protocol::{protostar::Manifest, vehicle_signals::PropertyKey};
use std::{env, future::Future, path::PathBuf, pin::Pin};
use tokio::sync::mpsc;

/// Normalized vehicle telemetry events emitted by any [`VehicleSource`] backend.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceEvent {
    /// A vehicle source connected and advertised its manifest of supported properties.
    Connected(Manifest),
    /// Source bus continuity changed (`ready = false` invalidates active readings).
    SourceStatus { ready: bool },
    /// A decoded property observation arrived.
    Observation {
        name: String,
        key: Option<PropertyKey>,
        value: Value,
        stale_after_ms: Option<u32>,
    },
    /// Clear a previously observed reading and its freshness timer (e.g. out-of-range
    /// canonical observation or VHAL `Unavailable`/`Error` property status).
    ClearObservation { name: String },
    /// The vehicle source disconnected or reset its session.
    Disconnected,
}

pub type SourceFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

/// Pluggable vehicle telemetry source implemented by `ProtoStarSource`, `VhalSource`,
/// and test sources.
pub trait VehicleSource: Send {
    fn name(&self) -> &'static str;

    fn run<'a>(
        &'a mut self,
        events: mpsc::Sender<SourceEvent>,
        commands: &'a mut SessionQueue,
    ) -> SourceFuture<'a>;
}

/// Construct the configured [`VehicleSource`] from `STARSHIP_VEHICLE_SOURCE`
/// (`"protostar"` by default, or `"vhal"`).
pub fn from_env(profile: Option<&str>) -> Result<Box<dyn VehicleSource>> {
    let kind = env::var("STARSHIP_VEHICLE_SOURCE").unwrap_or_else(|_| "protostar".to_owned());
    match kind.as_str() {
        "protostar" => {
            let endpoint = env::var_os("STARSHIP_PROTOSTAR_DEVICE").map(PathBuf::from);
            Ok(Box::new(ProtoStarSource::new(
                endpoint,
                profile.map(str::to_owned),
            )))
        }
        "vhal" => {
            let endpoint = env::var_os("STARSHIP_VHAL_ENDPOINT")
                .as_deref()
                .map(Endpoint::parse)
                .transpose()?;
            Ok(Box::new(VhalSource::new(
                endpoint,
                profile.map(str::to_owned),
            )))
        }
        other => bail!("unsupported STARSHIP_VEHICLE_SOURCE '{other}' (expected protostar or vhal)"),
    }
}
