//! Shared runtime state and internal command channels for `starship-phoned`.

use starship_protocol::{
    location_ipc::LocationState,
    phone_ipc::{
        AuthHandoffResult, MediaCommand, NavigationHandoff, NotificationAction, PhoneState,
    },
};
use std::{
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct SharedPhoneState {
    inner: Arc<Mutex<PhoneState>>,
    tx: watch::Sender<PhoneState>,
}

impl SharedPhoneState {
    pub fn new(initial: PhoneState) -> (Self, watch::Receiver<PhoneState>) {
        let (tx, rx) = watch::channel(initial.clone());
        (
            Self {
                inner: Arc::new(Mutex::new(initial)),
                tx,
            },
            rx,
        )
    }

    pub fn snapshot(&self) -> PhoneState {
        self.inner.lock().unwrap().clone()
    }

    /// Mutates the shared `PhoneState` and notifies subscribers if the value changed.
    pub fn update<F>(&self, f: F)
    where
        F: FnOnce(&mut PhoneState),
    {
        let mut guard = self.inner.lock().unwrap();
        let before = guard.clone();
        f(&mut guard);
        if *guard != before {
            let _ = self.tx.send(guard.clone());
        }
    }
}

pub enum BluezCommand {
    MediaControl {
        command: MediaCommand,
        reply: oneshot::Sender<(bool, String)>,
    },
    ActOnNotification {
        uid: u32,
        action: NotificationAction,
        reply: oneshot::Sender<(bool, String)>,
    },
}

pub enum CompanionCommand {
    RequestAuthHandoff {
        request_id: u64,
        app_id: String,
        provider: String,
        scopes: Vec<String>,
        auth_url: String,
        reply: oneshot::Sender<AuthHandoffResult>,
    },
}

#[derive(Clone)]
pub struct PhoneHandles {
    pub state_rx: watch::Receiver<PhoneState>,
    pub nav_handoff_tx: broadcast::Sender<NavigationHandoff>,
    pub bluez_cmd_tx: mpsc::Sender<BluezCommand>,
    pub companion_cmd_tx: mpsc::Sender<CompanionCommand>,
}

#[derive(Clone)]
pub struct LocationHandles {
    pub state_rx: watch::Receiver<LocationState>,
}
