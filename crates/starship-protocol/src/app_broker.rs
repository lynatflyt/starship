//! Wire protocol for Starship's App Capability Broker over `STARSHIP_BROKER_FD` (`SOCK_SEQPACKET`).

use crate::app_manifest::{AudioRole, CapabilityGrant};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io;

pub const VERSION: u32 = 1;
pub const BROKER_FD_ENV: &str = "STARSHIP_BROKER_FD";
pub const BROKER_SOCKET_NAME: &str = "broker.sock";
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
pub const DEFAULT_REVOKE_DEADLINE_MS: u32 = 500;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    Foreground,
    Background,
    Suspending,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevokeReason {
    AudioFocusLost,
    BackgroundPolicy,
    Preempted,
    AppReleased,
    Shutdown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    NotDeclaredInManifest,
    PolicyDenied,
    Unavailable,
    Unsupported,
    LeaseConflict,
    InternalError,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrokerCapability {
    Vehicle,
    ClusterWidget,
    AudioPlayback { role: AudioRole },
    MediaCdm { system: String },
    Location,
    Phone,
    CompanionAuth,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrokerRequest {
    RequestCapability {
        request_id: u64,
        capability: BrokerCapability,
    },
    ReleaseCapability {
        lease_id: u64,
    },
    AckRevoke {
        lease_id: u64,
    },
    Ping {
        seq: u64,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrokerEvent {
    Welcome {
        app_id: String,
        app_name: String,
        sandbox_mode: String,
        lifecycle: LifecycleState,
        approved_capabilities: Vec<CapabilityGrant>,
    },
    /// Delivered alongside `fd_count` `SCM_RIGHTS` file descriptors in the same `SOCK_SEQPACKET` datagram.
    CapabilityGranted {
        request_id: u64,
        capability: BrokerCapability,
        lease_id: u64,
        fd_count: u8,
    },
    CapabilityDenied {
        request_id: u64,
        capability: BrokerCapability,
        reason: DenyReason,
        detail: String,
    },
    FocusRevoking {
        lease_id: u64,
        capability: BrokerCapability,
        reason: RevokeReason,
        requested_by: String,
        deadline_ms: u32,
    },
    CapabilityRevoked {
        lease_id: u64,
        capability: BrokerCapability,
        reason: RevokeReason,
    },
    LifecycleChanged {
        state: LifecycleState,
    },
    Pong {
        seq: u64,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    version: u32,
    message: T,
}

pub fn encode_datagram<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&Envelope {
        version: VERSION,
        message,
    })?;
    if bytes.is_empty() || bytes.len() > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "broker message size out of bounds",
        ));
    }
    Ok(bytes)
}

pub fn decode_datagram<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    if payload.is_empty() || payload.len() > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "broker message size out of bounds",
        ));
    }
    let env: Envelope<T> = serde_json::from_slice(payload)?;
    if env.version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported broker message version",
        ));
    }
    Ok(env.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_manifest::Capability;

    #[test]
    fn broker_request_and_event_roundtrip() {
        let req = BrokerRequest::RequestCapability {
            request_id: 42,
            capability: BrokerCapability::AudioPlayback {
                role: AudioRole::Media,
            },
        };
        let wire = encode_datagram(&req).unwrap();
        let decoded: BrokerRequest = decode_datagram(&wire).unwrap();
        assert_eq!(decoded, req);

        let loc_req = BrokerRequest::RequestCapability {
            request_id: 43,
            capability: BrokerCapability::Location,
        };
        let loc_decoded: BrokerRequest =
            decode_datagram(&encode_datagram(&loc_req).unwrap()).unwrap();
        assert_eq!(loc_decoded, loc_req);

        let ev = BrokerEvent::Welcome {
            app_id: "org.starship.examples".to_owned(),
            app_name: "Starship API Examples".to_owned(),
            sandbox_mode: "libcontainer".to_owned(),
            lifecycle: LifecycleState::Foreground,
            approved_capabilities: vec![CapabilityGrant {
                capability: Capability::UiMain,
                reason: "Primary UI showcase".to_owned(),
            }],
        };
        let ev_wire = encode_datagram(&ev).unwrap();
        let ev_decoded: BrokerEvent = decode_datagram(&ev_wire).unwrap();
        assert_eq!(ev_decoded, ev);
    }

    #[test]
    fn wrong_version_rejected() {
        let bad = br#"{"version":99,"message":{"kind":"ping","seq":1}}"#;
        assert!(decode_datagram::<BrokerRequest>(bad).is_err());
    }
}
