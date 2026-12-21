use crate::{
    spawner::SpawnerClient,
    widget::{self, BoardEndpoint},
};
use anyhow::Result;
use starship_common::widget_ctl::{send_with_fds, socketpair_seqpacket, socketpair_stream};
use starship_protocol::{
    app_broker::{
        decode_datagram, encode_datagram, BrokerCapability, BrokerEvent, BrokerRequest, DenyReason,
        LifecycleState, RevokeReason, DEFAULT_REVOKE_DEADLINE_MS, MAX_MESSAGE_BYTES,
    },
    app_manifest::{AppManifest, AudioRole, Capability},
    location_ipc::{
        checked_length as checked_location_length, decode as decode_location,
        encode as encode_location, Request as LocationRequest, Response as LocationResponse,
    },
    phone_ipc::{
        checked_length as checked_phone_length, decode as decode_phone, encode as encode_phone,
        AuthHandoffResult, AuthHandoffStatus, Request as PhoneRequest, Response as PhoneResponse,
    },
    vehicle_ipc::{
        checked_length, decode as decode_vehicle, encode as encode_vehicle, Action, CommandStatus,
        Request as VehicleRequest, Response as VehicleResponse,
    },
};
use std::{
    collections::HashMap,
    io,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{unix::AsyncFd, AsyncReadExt, AsyncWriteExt, Interest},
    net::UnixStream,
    sync::{mpsc, oneshot, Mutex as AsyncMutex},
};

#[derive(Clone, Debug)]
pub struct BrokerConfig {
    pub sandbox_mode: String,
    pub vehicle_socket: PathBuf,
    pub phone_socket: PathBuf,
    pub location_socket: PathBuf,
    pub widget_board_endpoint: Option<BoardEndpoint>,
}

struct OutboundMsg {
    event: BrokerEvent,
    fds: Vec<OwnedFd>,
}

struct RegisteredApp {
    conn_id: u64,
    manifest: AppManifest,
    lifecycle: LifecycleState,
    container_id: Option<String>,
    spawner: Option<SpawnerClient>,
    tx: mpsc::UnboundedSender<OutboundMsg>,
}

struct ActiveAudioLease {
    lease_id: u64,
    holder_app_id: String,
    holder_conn_id: u64,
    role: AudioRole,
    _server_fd: OwnedFd,
    revoking: bool,
    revoke_ack_tx: Option<oneshot::Sender<()>>,
}

struct BrokerState {
    apps: HashMap<String, RegisteredApp>,
    active_audio: Option<ActiveAudioLease>,
    revoke_deadline: Duration,
}

#[derive(Clone)]
pub struct AppBroker {
    config: BrokerConfig,
    state: Arc<Mutex<BrokerState>>,
    audio_lock: Arc<AsyncMutex<()>>,
    next_id: Arc<AtomicU64>,
}

impl AppBroker {
    pub fn new(config: BrokerConfig) -> Self {
        Self::with_revoke_deadline(
            config,
            Duration::from_millis(u64::from(DEFAULT_REVOKE_DEADLINE_MS)),
        )
    }

    pub fn with_revoke_deadline(config: BrokerConfig, revoke_deadline: Duration) -> Self {
        Self {
            config,
            state: Arc::new(Mutex::new(BrokerState {
                apps: HashMap::new(),
                active_audio: None,
                revoke_deadline,
            })),
            audio_lock: Arc::new(AsyncMutex::new(())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn attach_app(
        &self,
        manifest: AppManifest,
        initial_lifecycle: LifecycleState,
        broker_fd: OwnedFd,
        container_ref: Option<(String, SpawnerClient)>,
    ) -> Result<u64> {
        let conn_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let app_id = manifest.app_id.clone();
        let app_name = manifest.name.clone();
        let approved = manifest.capabilities.clone();
        let (tx, rx) = mpsc::unbounded_channel();

        let (container_id, spawner) = match container_ref {
            Some((id, sp)) => (Some(id), Some(sp)),
            None => (None, None),
        };

        {
            let mut guard = self.state.lock().expect("broker state mutex");
            guard.apps.insert(
                app_id.clone(),
                RegisteredApp {
                    conn_id,
                    manifest,
                    lifecycle: initial_lifecycle,
                    container_id,
                    spawner,
                    tx: tx.clone(),
                },
            );
        }

        let _ = tx.send(OutboundMsg {
            event: BrokerEvent::Welcome {
                app_id: app_id.clone(),
                app_name,
                sandbox_mode: self.config.sandbox_mode.clone(),
                lifecycle: initial_lifecycle,
                approved_capabilities: approved,
            },
            fds: Vec::new(),
        });

        let broker = self.clone();
        let cleanup_broker = broker.clone();
        tokio::spawn(async move {
            if let Err(err) = broker
                .serve_connection(app_id.clone(), conn_id, broker_fd, rx)
                .await
            {
                eprintln!("AppBroker connection ended for {app_id}: {err:#}");
            }
            cleanup_broker.cleanup_connection(&app_id, conn_id);
        });

        Ok(conn_id)
    }

    #[allow(dead_code)]
    pub fn set_lifecycle(&self, app_id: &str, new_state: LifecycleState) {
        let mut guard = self.state.lock().expect("broker state mutex");
        let Some(app) = guard.apps.get_mut(app_id) else {
            return;
        };
        if app.lifecycle == new_state {
            return;
        }
        app.lifecycle = new_state;
        let weight = match new_state {
            LifecycleState::Foreground => app.manifest.resources.cpu_weight_fg,
            LifecycleState::Background | LifecycleState::Suspending => {
                app.manifest.resources.cpu_weight_bg
            }
        };
        if let (Some(cid), Some(spawner)) = (&app.container_id, &app.spawner) {
            let _ = spawner.update_cpu_weight(cid, weight);
        }
        let _ = app.tx.send(OutboundMsg {
            event: BrokerEvent::LifecycleChanged { state: new_state },
            fds: Vec::new(),
        });
    }

    pub fn detach_app(&self, app_id: &str) {
        let mut guard = self.state.lock().expect("broker state mutex");
        guard.apps.remove(app_id);
        if guard
            .active_audio
            .as_ref()
            .is_some_and(|l| l.holder_app_id == app_id)
        {
            drop(guard.active_audio.take());
        }
    }

    fn cleanup_connection(&self, app_id: &str, conn_id: u64) {
        let mut guard = self.state.lock().expect("broker state mutex");
        if guard
            .apps
            .get(app_id)
            .is_some_and(|app| app.conn_id == conn_id)
        {
            guard.apps.remove(app_id);
        }
        if guard
            .active_audio
            .as_ref()
            .is_some_and(|l| l.holder_conn_id == conn_id)
        {
            if let Some(mut lease) = guard.active_audio.take() {
                if let Some(ack) = lease.revoke_ack_tx.take() {
                    let _ = ack.send(());
                }
                drop(lease);
            }
        }
    }

    async fn serve_connection(
        self,
        app_id: String,
        conn_id: u64,
        broker_fd: OwnedFd,
        mut outbound_rx: mpsc::UnboundedReceiver<OutboundMsg>,
    ) -> Result<()> {
        set_nonblocking(broker_fd.as_raw_fd())?;
        let sock = Arc::new(AsyncFd::with_interest(
            broker_fd,
            Interest::READABLE | Interest::WRITABLE,
        )?);

        let write_sock = Arc::clone(&sock);
        let writer_task = tokio::spawn(async move {
            while let Some(msg) = outbound_rx.recv().await {
                if send_broker_msg(&write_sock, &msg.event, &msg.fds)
                    .await
                    .is_err()
                {
                    break;
                }
                drop(msg);
            }
        });

        let read_res = loop {
            let Some(datagram) = recv_seqpacket(&sock).await? else {
                break Ok(());
            };
            let req: BrokerRequest = match decode_datagram(&datagram) {
                Ok(req) => req,
                Err(err) => {
                    eprintln!("AppBroker malformed request from {app_id}: {err}");
                    continue;
                }
            };
            self.dispatch_request(&app_id, conn_id, req);
        };

        writer_task.abort();
        read_res
    }

    fn dispatch_request(&self, app_id: &str, conn_id: u64, req: BrokerRequest) {
        match req {
            BrokerRequest::Ping { seq } => {
                self.send_event(app_id, conn_id, BrokerEvent::Pong { seq }, Vec::new());
            }
            BrokerRequest::AckRevoke { lease_id } => {
                let mut guard = self.state.lock().expect("broker state mutex");
                if let Some(lease) = guard.active_audio.as_mut() {
                    if lease.lease_id == lease_id
                        && lease.holder_conn_id == conn_id
                        && lease.revoking
                    {
                        if let Some(ack_tx) = lease.revoke_ack_tx.take() {
                            let _ = ack_tx.send(());
                        }
                    }
                }
            }
            BrokerRequest::ReleaseCapability { lease_id } => {
                let mut guard = self.state.lock().expect("broker state mutex");
                if guard
                    .active_audio
                    .as_ref()
                    .is_some_and(|l| l.lease_id == lease_id && l.holder_conn_id == conn_id)
                {
                    if let Some(mut lease) = guard.active_audio.take() {
                        if let Some(ack_tx) = lease.revoke_ack_tx.take() {
                            let _ = ack_tx.send(());
                        }
                        let cap = BrokerCapability::AudioPlayback { role: lease.role };
                        drop(lease);
                        if let Some(app) = guard.apps.get(app_id).filter(|a| a.conn_id == conn_id) {
                            let _ = app.tx.send(OutboundMsg {
                                event: BrokerEvent::CapabilityRevoked {
                                    lease_id,
                                    capability: cap,
                                    reason: RevokeReason::AppReleased,
                                },
                                fds: Vec::new(),
                            });
                        }
                    }
                }
            }
            BrokerRequest::RequestCapability {
                request_id,
                capability,
            } => match capability {
                BrokerCapability::Vehicle => {
                    self.handle_vehicle_request(app_id, conn_id, request_id);
                }
                BrokerCapability::ClusterWidget => {
                    self.handle_cluster_widget_request(app_id, conn_id, request_id);
                }
                BrokerCapability::AudioPlayback { role } => {
                    let broker = self.clone();
                    let app_id_owned = app_id.to_owned();
                    tokio::spawn(async move {
                        broker
                            .handle_audio_request(&app_id_owned, conn_id, request_id, role)
                            .await;
                    });
                }
                BrokerCapability::MediaCdm { system } => {
                    self.handle_media_cdm_request(app_id, conn_id, request_id, system);
                }
                BrokerCapability::Location => {
                    self.handle_location_request(app_id, conn_id, request_id);
                }
                BrokerCapability::Phone => {
                    self.handle_phone_request(app_id, conn_id, request_id, PhoneStreamMode::Full);
                }
                BrokerCapability::CompanionAuth => {
                    self.handle_phone_request(
                        app_id,
                        conn_id,
                        request_id,
                        PhoneStreamMode::AuthOnly,
                    );
                }
            },
        }
    }

    fn lookup_manifest(&self, app_id: &str, conn_id: u64) -> Option<AppManifest> {
        let guard = self.state.lock().expect("broker state mutex");
        guard
            .apps
            .get(app_id)
            .filter(|a| a.conn_id == conn_id)
            .map(|a| a.manifest.clone())
    }

    fn send_event(&self, app_id: &str, conn_id: u64, event: BrokerEvent, fds: Vec<OwnedFd>) {
        let guard = self.state.lock().expect("broker state mutex");
        if let Some(app) = guard.apps.get(app_id).filter(|a| a.conn_id == conn_id) {
            let _ = app.tx.send(OutboundMsg { event, fds });
        }
    }

    fn send_denied(
        &self,
        app_id: &str,
        conn_id: u64,
        request_id: u64,
        capability: BrokerCapability,
        reason: DenyReason,
        detail: impl Into<String>,
    ) {
        self.send_event(
            app_id,
            conn_id,
            BrokerEvent::CapabilityDenied {
                request_id,
                capability,
                reason,
                detail: detail.into(),
            },
            Vec::new(),
        );
    }

    fn handle_vehicle_request(&self, app_id: &str, conn_id: u64, request_id: u64) {
        let Some(manifest) = self.lookup_manifest(app_id, conn_id) else {
            return;
        };
        if !manifest.allows_vehicle_any() {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::Vehicle,
                DenyReason::NotDeclaredInManifest,
                "App manifest does not declare any vehicle.read or vehicle.command capability.",
            );
            return;
        }
        let Ok((broker_end, app_end)) = socketpair_stream() else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::Vehicle,
                DenyReason::InternalError,
                "Failed to allocate vehicle proxy socketpair.",
            );
            return;
        };
        if set_nonblocking(broker_end.as_raw_fd()).is_err() {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::Vehicle,
                DenyReason::InternalError,
                "Failed to configure vehicle proxy socketpair.",
            );
            return;
        }
        let std_stream = std::os::unix::net::UnixStream::from(broker_end);
        let Ok(tokio_stream) = UnixStream::from_std(std_stream) else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::Vehicle,
                DenyReason::InternalError,
                "Failed to register vehicle proxy socketpair with Tokio.",
            );
            return;
        };

        let lease_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let vehicle_socket = self.config.vehicle_socket.clone();
        tokio::spawn(async move {
            let _ = relay_vehicle_stream(tokio_stream, vehicle_socket, manifest).await;
        });

        self.send_event(
            app_id,
            conn_id,
            BrokerEvent::CapabilityGranted {
                request_id,
                capability: BrokerCapability::Vehicle,
                lease_id,
                fd_count: 1,
            },
            vec![app_end],
        );
    }

    fn handle_cluster_widget_request(&self, app_id: &str, conn_id: u64, request_id: u64) {
        let Some(manifest) = self.lookup_manifest(app_id, conn_id) else {
            return;
        };
        if !manifest.allows_cluster_widget() {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::ClusterWidget,
                DenyReason::NotDeclaredInManifest,
                "App manifest does not declare cluster.widget capability.",
            );
            return;
        }
        let Ok((broker_end, app_end)) = socketpair_stream() else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::ClusterWidget,
                DenyReason::InternalError,
                "Failed to allocate cluster widget socketpair.",
            );
            return;
        };
        if set_nonblocking(broker_end.as_raw_fd()).is_err() {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::ClusterWidget,
                DenyReason::InternalError,
                "Failed to configure cluster widget socketpair.",
            );
            return;
        }
        let std_stream = std::os::unix::net::UnixStream::from(broker_end);
        let Ok(tokio_stream) = UnixStream::from_std(std_stream) else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::ClusterWidget,
                DenyReason::InternalError,
                "Failed to register cluster widget socketpair with Tokio.",
            );
            return;
        };

        let lease_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let board_ep = self.config.widget_board_endpoint.clone();
        let scoped_app_id = app_id.to_owned();
        tokio::spawn(async move {
            if let Err(err) = widget::handle_infotainment_app(
                tokio_stream,
                board_ep,
                lease_id,
                Some(scoped_app_id),
            )
            .await
            {
                eprintln!("Broker ClusterWidget session #{lease_id} ended: {err:#}");
            }
        });

        self.send_event(
            app_id,
            conn_id,
            BrokerEvent::CapabilityGranted {
                request_id,
                capability: BrokerCapability::ClusterWidget,
                lease_id,
                fd_count: 1,
            },
            vec![app_end],
        );
    }

    fn handle_media_cdm_request(
        &self,
        app_id: &str,
        conn_id: u64,
        request_id: u64,
        system: String,
    ) {
        let Some(manifest) = self.lookup_manifest(app_id, conn_id) else {
            return;
        };
        let cap = BrokerCapability::MediaCdm {
            system: system.clone(),
        };
        if !manifest.has_capability(&Capability::DrmWidevine) {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                cap,
                DenyReason::NotDeclaredInManifest,
                "App manifest does not declare drm.widevine capability.",
            );
            return;
        }
        self.send_denied(
            app_id,
            conn_id,
            request_id,
            cap,
            DenyReason::Unavailable,
            "Isolated Widevine CDM helper sandbox is reserved for the media pipeline milestone.",
        );
    }

    fn handle_location_request(&self, app_id: &str, conn_id: u64, request_id: u64) {
        let Some(manifest) = self.lookup_manifest(app_id, conn_id) else {
            return;
        };
        if !manifest.allows_location() {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::Location,
                DenyReason::NotDeclaredInManifest,
                "App manifest does not declare location.read capability.",
            );
            return;
        }
        let Ok((broker_end, app_end)) = socketpair_stream() else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::Location,
                DenyReason::InternalError,
                "Failed to allocate location proxy socketpair.",
            );
            return;
        };
        if set_nonblocking(broker_end.as_raw_fd()).is_err() {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::Location,
                DenyReason::InternalError,
                "Failed to configure location proxy socketpair.",
            );
            return;
        }
        let std_stream = std::os::unix::net::UnixStream::from(broker_end);
        let Ok(tokio_stream) = UnixStream::from_std(std_stream) else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                BrokerCapability::Location,
                DenyReason::InternalError,
                "Failed to register location proxy socketpair with Tokio.",
            );
            return;
        };

        let lease_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let location_socket = self.config.location_socket.clone();
        tokio::spawn(async move {
            let _ = relay_location_stream(tokio_stream, location_socket).await;
        });

        self.send_event(
            app_id,
            conn_id,
            BrokerEvent::CapabilityGranted {
                request_id,
                capability: BrokerCapability::Location,
                lease_id,
                fd_count: 1,
            },
            vec![app_end],
        );
    }

    fn handle_phone_request(
        &self,
        app_id: &str,
        conn_id: u64,
        request_id: u64,
        mode: PhoneStreamMode,
    ) {
        let Some(manifest) = self.lookup_manifest(app_id, conn_id) else {
            return;
        };
        let (cap, allowed, deny_detail) = match mode {
            PhoneStreamMode::Full => (
                BrokerCapability::Phone,
                manifest.allows_phone_state() || manifest.allows_navigation_handoff(),
                "App manifest does not declare phone.state or navigation.handoff capability.",
            ),
            PhoneStreamMode::AuthOnly => (
                BrokerCapability::CompanionAuth,
                manifest.allows_companion_auth(),
                "App manifest does not declare companion.auth capability.",
            ),
        };
        if !allowed {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                cap,
                DenyReason::NotDeclaredInManifest,
                deny_detail,
            );
            return;
        }
        let Ok((broker_end, app_end)) = socketpair_stream() else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                cap,
                DenyReason::InternalError,
                "Failed to allocate phone proxy socketpair.",
            );
            return;
        };
        if set_nonblocking(broker_end.as_raw_fd()).is_err() {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                cap,
                DenyReason::InternalError,
                "Failed to configure phone proxy socketpair.",
            );
            return;
        }
        let std_stream = std::os::unix::net::UnixStream::from(broker_end);
        let Ok(tokio_stream) = UnixStream::from_std(std_stream) else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                cap,
                DenyReason::InternalError,
                "Failed to register phone proxy socketpair with Tokio.",
            );
            return;
        };

        let lease_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let phone_socket = self.config.phone_socket.clone();
        tokio::spawn(async move {
            let _ = relay_phone_stream(tokio_stream, phone_socket, manifest, mode).await;
        });

        self.send_event(
            app_id,
            conn_id,
            BrokerEvent::CapabilityGranted {
                request_id,
                capability: cap,
                lease_id,
                fd_count: 1,
            },
            vec![app_end],
        );
    }

    async fn handle_audio_request(
        &self,
        app_id: &str,
        conn_id: u64,
        request_id: u64,
        role: AudioRole,
    ) {
        let cap = BrokerCapability::AudioPlayback { role };
        let Some(manifest) = self.lookup_manifest(app_id, conn_id) else {
            return;
        };
        if !manifest.allows_audio_role(role) {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                cap,
                DenyReason::NotDeclaredInManifest,
                format!(
                    "App manifest does not declare {} capability.",
                    Capability::AudioPlayback(role).as_id()
                ),
            );
            return;
        }

        let _handoff_guard = self.audio_lock.lock().await;

        // If an active audio lease exists for another app or another role, run the coordinated
        // FocusRevoking -> AckRevoke (bounded by deadline) -> hard FD close handoff.
        let revoke_wait = {
            let mut guard = self.state.lock().expect("broker state mutex");
            let deadline = guard.revoke_deadline;
            let need_revoke = guard
                .active_audio
                .as_ref()
                .is_some_and(|l| !(l.holder_conn_id == conn_id && l.role == role));

            if need_revoke {
                let Some(prev) = guard.active_audio.as_mut() else {
                    unreachable!();
                };
                let prev_lease_id = prev.lease_id;
                let prev_app_id = prev.holder_app_id.clone();
                let prev_conn_id = prev.holder_conn_id;
                let prev_role = prev.role;
                let reason = if prev_app_id == app_id {
                    RevokeReason::Preempted
                } else {
                    RevokeReason::AudioFocusLost
                };
                let (ack_tx, ack_rx) = oneshot::channel();
                prev.revoking = true;
                prev.revoke_ack_tx = Some(ack_tx);

                let mut boost_info = None;
                if let Some(holder) = guard
                    .apps
                    .get(&prev_app_id)
                    .filter(|a| a.conn_id == prev_conn_id)
                {
                    if holder.lifecycle != LifecycleState::Foreground {
                        if let (Some(cid), Some(sp)) = (&holder.container_id, &holder.spawner) {
                            let _ =
                                sp.update_cpu_weight(cid, holder.manifest.resources.cpu_weight_fg);
                            boost_info = Some((
                                cid.clone(),
                                sp.clone(),
                                holder.manifest.resources.cpu_weight_bg,
                            ));
                        }
                    }
                    let _ = holder.tx.send(OutboundMsg {
                        event: BrokerEvent::FocusRevoking {
                            lease_id: prev_lease_id,
                            capability: BrokerCapability::AudioPlayback { role: prev_role },
                            reason,
                            requested_by: app_id.to_owned(),
                            deadline_ms: deadline.as_millis() as u32,
                        },
                        fds: Vec::new(),
                    });
                }
                Some((
                    prev_lease_id,
                    prev_app_id,
                    prev_conn_id,
                    prev_role,
                    reason,
                    deadline,
                    ack_rx,
                    boost_info,
                ))
            } else {
                None
            }
        };

        if let Some((
            prev_lease_id,
            prev_app_id,
            prev_conn_id,
            prev_role,
            reason,
            deadline,
            ack_rx,
            boost_info,
        )) = revoke_wait
        {
            let _ = tokio::time::timeout(deadline, ack_rx).await;

            let mut guard = self.state.lock().expect("broker state mutex");
            if guard
                .active_audio
                .as_ref()
                .is_some_and(|l| l.lease_id == prev_lease_id)
            {
                // Close server-side audio FD before granting new app's stream.
                drop(guard.active_audio.take());
            }
            if let Some((cid, sp, bg_weight)) = boost_info {
                if guard.apps.get(&prev_app_id).is_some_and(|a| {
                    a.conn_id == prev_conn_id && a.lifecycle != LifecycleState::Foreground
                }) {
                    let _ = sp.update_cpu_weight(&cid, bg_weight);
                }
            }
            if let Some(holder) = guard
                .apps
                .get(&prev_app_id)
                .filter(|a| a.conn_id == prev_conn_id)
            {
                let _ = holder.tx.send(OutboundMsg {
                    event: BrokerEvent::CapabilityRevoked {
                        lease_id: prev_lease_id,
                        capability: BrokerCapability::AudioPlayback { role: prev_role },
                        reason,
                    },
                    fds: Vec::new(),
                });
            }
        }

        // If the same connection already holds the identical role, replace cleanly as well.
        {
            let mut guard = self.state.lock().expect("broker state mutex");
            if guard
                .active_audio
                .as_ref()
                .is_some_and(|l| l.holder_conn_id == conn_id && l.role == role)
            {
                drop(guard.active_audio.take());
            }
            let still_connected = guard.apps.get(app_id).is_some_and(|a| a.conn_id == conn_id);
            if !still_connected {
                return;
            }
        }

        let Ok((broker_audio_fd, app_audio_fd)) = socketpair_seqpacket() else {
            self.send_denied(
                app_id,
                conn_id,
                request_id,
                cap,
                DenyReason::InternalError,
                "Failed to allocate audio stream socketpair.",
            );
            return;
        };
        let lease_id = self.next_id.fetch_add(1, Ordering::Relaxed);

        {
            let mut guard = self.state.lock().expect("broker state mutex");
            if !guard.apps.get(app_id).is_some_and(|a| a.conn_id == conn_id) {
                return;
            }
            guard.active_audio = Some(ActiveAudioLease {
                lease_id,
                holder_app_id: app_id.to_owned(),
                holder_conn_id: conn_id,
                role,
                _server_fd: broker_audio_fd,
                revoking: false,
                revoke_ack_tx: None,
            });
            if let Some(app) = guard.apps.get(app_id) {
                let _ = app.tx.send(OutboundMsg {
                    event: BrokerEvent::CapabilityGranted {
                        request_id,
                        capability: cap,
                        lease_id,
                        fd_count: 1,
                    },
                    fds: vec![app_audio_fd],
                });
            }
        }
    }
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

async fn recv_seqpacket(sock: &AsyncFd<OwnedFd>) -> io::Result<Option<Vec<u8>>> {
    let mut buf = vec![0u8; MAX_MESSAGE_BYTES];
    loop {
        let mut guard = sock.readable().await?;
        match guard.try_io(|inner| {
            let n = unsafe {
                libc::recv(
                    inner.as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        }) {
            Ok(Ok(0)) => return Ok(None),
            Ok(Ok(n)) => {
                buf.truncate(n);
                return Ok(Some(buf));
            }
            Ok(Err(err)) => return Err(err),
            Err(_would_block) => continue,
        }
    }
}

async fn send_broker_msg(
    sock: &AsyncFd<OwnedFd>,
    event: &BrokerEvent,
    fds: &[OwnedFd],
) -> io::Result<()> {
    let payload = encode_datagram(event)?;
    let raw_fds: Vec<RawFd> = fds.iter().map(AsRawFd::as_raw_fd).collect();
    loop {
        let mut guard = sock.writable().await?;
        match guard.try_io(|inner| send_with_fds(inner.as_raw_fd(), &payload, &raw_fds)) {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(err)) => return Err(err),
            Err(_would_block) => continue,
        }
    }
}

async fn read_vehicle_frame<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    decode_fn: fn(&[u8]) -> io::Result<T>,
) -> io::Result<Option<T>> {
    let mut hdr = [0u8; 4];
    match stream.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = checked_length(u32::from_be_bytes(hdr))?;
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    decode_fn(&payload).map(Some)
}

fn filter_vehicle_response(resp: VehicleResponse, manifest: &AppManifest) -> VehicleResponse {
    match resp {
        VehicleResponse::State { mut state } => {
            state
                .signals
                .retain(|name, _| manifest.allows_vehicle_signal(name));
            state
                .properties
                .retain(|name, _| manifest.allows_vehicle_signal(name));
            VehicleResponse::State { state }
        }
        other => other,
    }
}

fn action_capability_name(action: &Action) -> &'static str {
    match action {
        Action::SetCabinTemperature { .. } => "set_cabin_temperature",
    }
}

async fn relay_vehicle_stream(
    mut app_stream: UnixStream,
    vehicle_socket: PathBuf,
    manifest: AppManifest,
) -> io::Result<()> {
    loop {
        let Some(req) = read_vehicle_frame(&mut app_stream, decode_vehicle).await? else {
            return Ok(());
        };
        match req {
            VehicleRequest::GetState => {
                if !manifest
                    .capabilities
                    .iter()
                    .any(|g| matches!(g.capability, Capability::VehicleRead(_)))
                {
                    app_stream
                        .write_all(&encode_vehicle(&VehicleResponse::Denied)?)
                        .await?;
                    continue;
                }
                let Ok(mut upstream) = UnixStream::connect(&vehicle_socket).await else {
                    return Ok(());
                };
                upstream
                    .write_all(&encode_vehicle(&VehicleRequest::GetState)?)
                    .await?;
                let resp = match read_vehicle_frame(&mut upstream, decode_vehicle).await {
                    Ok(Some(r)) => filter_vehicle_response(r, &manifest),
                    Ok(None) => VehicleResponse::Denied,
                    Err(_) => return Ok(()),
                };
                app_stream.write_all(&encode_vehicle(&resp)?).await?;
            }
            VehicleRequest::Command { id, action } => {
                let action_name = action_capability_name(&action);
                if !manifest.allows_vehicle_command(action_name) {
                    let denied = VehicleResponse::CommandResult {
                        id,
                        status: CommandStatus::Denied,
                    };
                    app_stream.write_all(&encode_vehicle(&denied)?).await?;
                    continue;
                }
                let Ok(mut upstream) = UnixStream::connect(&vehicle_socket).await else {
                    return Ok(());
                };
                upstream
                    .write_all(&encode_vehicle(&VehicleRequest::Command { id, action })?)
                    .await?;
                let resp = match read_vehicle_frame(&mut upstream, decode_vehicle).await {
                    Ok(Some(r)) => r,
                    Ok(None) => VehicleResponse::CommandResult {
                        id,
                        status: CommandStatus::Denied,
                    },
                    Err(_) => return Ok(()),
                };
                app_stream.write_all(&encode_vehicle(&resp)?).await?;
            }
            VehicleRequest::Subscribe => {
                if !manifest
                    .capabilities
                    .iter()
                    .any(|g| matches!(g.capability, Capability::VehicleRead(_)))
                {
                    app_stream
                        .write_all(&encode_vehicle(&VehicleResponse::Denied)?)
                        .await?;
                    return Ok(());
                }
                let Ok(mut upstream) = UnixStream::connect(&vehicle_socket).await else {
                    return Ok(());
                };
                upstream
                    .write_all(&encode_vehicle(&VehicleRequest::Subscribe)?)
                    .await?;
                while let Some(resp) = read_vehicle_frame(&mut upstream, decode_vehicle).await? {
                    let filtered = filter_vehicle_response(resp, &manifest);
                    app_stream.write_all(&encode_vehicle(&filtered)?).await?;
                }
                return Ok(());
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PhoneStreamMode {
    Full,
    AuthOnly,
}

async fn read_location_frame<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    decode_fn: fn(&[u8]) -> io::Result<T>,
) -> io::Result<Option<T>> {
    let mut hdr = [0u8; 4];
    match stream.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = checked_location_length(u32::from_be_bytes(hdr))?;
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    decode_fn(&payload).map(Some)
}

async fn relay_location_stream(
    mut app_stream: UnixStream,
    location_socket: PathBuf,
) -> io::Result<()> {
    loop {
        let Some(req) = read_location_frame(&mut app_stream, decode_location).await? else {
            return Ok(());
        };
        match req {
            LocationRequest::Subscribe => {
                let Ok(mut upstream) = UnixStream::connect(&location_socket).await else {
                    return Ok(());
                };
                upstream
                    .write_all(&encode_location(&LocationRequest::Subscribe)?)
                    .await?;
                loop {
                    tokio::select! {
                        resp = read_location_frame::<LocationResponse>(&mut upstream, decode_location) => {
                            let Some(resp) = resp? else {
                                return Ok(());
                            };
                            app_stream.write_all(&encode_location(&resp)?).await?;
                        }
                        sub_req = read_location_frame::<LocationRequest>(&mut app_stream, decode_location) => {
                            let Some(sub_req) = sub_req? else {
                                return Ok(());
                            };
                            upstream.write_all(&encode_location(&sub_req)?).await?;
                        }
                    }
                }
            }
            other => {
                let Ok(mut upstream) = UnixStream::connect(&location_socket).await else {
                    return Ok(());
                };
                upstream.write_all(&encode_location(&other)?).await?;
                let resp = match read_location_frame::<LocationResponse>(&mut upstream, decode_location).await {
                    Ok(Some(r)) => r,
                    Ok(None) => LocationResponse::Denied,
                    Err(_) => return Ok(()),
                };
                app_stream.write_all(&encode_location(&resp)?).await?;
            }
        }
    }
}

async fn read_phone_frame<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    decode_fn: fn(&[u8]) -> io::Result<T>,
) -> io::Result<Option<T>> {
    let mut hdr = [0u8; 4];
    match stream.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = checked_phone_length(u32::from_be_bytes(hdr))?;
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    decode_fn(&payload).map(Some)
}

fn scope_phone_request(
    req: PhoneRequest,
    manifest: &AppManifest,
    mode: PhoneStreamMode,
) -> Result<PhoneRequest, PhoneResponse> {
    match req {
        PhoneRequest::RequestAuthHandoff {
            request_id,
            app_id: _,
            provider,
            scopes,
            auth_url,
        } => {
            if !manifest.allows_companion_auth() {
                return Err(PhoneResponse::AuthHandoff {
                    result: AuthHandoffResult {
                        request_id,
                        app_id: manifest.app_id.clone(),
                        provider,
                        status: AuthHandoffStatus::Denied,
                        access_token: None,
                        expires_in_secs: None,
                        detail: "App manifest does not declare companion.auth capability."
                            .to_owned(),
                    },
                });
            }
            // Enforce server-side app_id binding so an app cannot spoof another app's token request.
            Ok(PhoneRequest::RequestAuthHandoff {
                request_id,
                app_id: manifest.app_id.clone(),
                provider,
                scopes,
                auth_url,
            })
        }
        PhoneRequest::Subscribe => {
            if mode == PhoneStreamMode::Full
                && (manifest.allows_phone_state() || manifest.allows_navigation_handoff())
            {
                Ok(PhoneRequest::Subscribe)
            } else {
                Err(PhoneResponse::Denied)
            }
        }
        other => {
            if mode == PhoneStreamMode::Full && manifest.allows_phone_state() {
                Ok(other)
            } else {
                Err(PhoneResponse::Denied)
            }
        }
    }
}

fn filter_phone_event(resp: PhoneResponse, manifest: &AppManifest) -> Option<PhoneResponse> {
    match resp {
        PhoneResponse::State { state } => {
            if manifest.allows_phone_state() {
                Some(PhoneResponse::State { state })
            } else {
                None
            }
        }
        PhoneResponse::NavigationHandoff { handoff } => {
            if manifest.allows_navigation_handoff() && handoff.target_app_id == manifest.app_id {
                Some(PhoneResponse::NavigationHandoff { handoff })
            } else {
                None
            }
        }
        other => Some(other),
    }
}

async fn relay_phone_stream(
    mut app_stream: UnixStream,
    phone_socket: PathBuf,
    manifest: AppManifest,
    mode: PhoneStreamMode,
) -> io::Result<()> {
    loop {
        let Some(req) = read_phone_frame(&mut app_stream, decode_phone).await? else {
            return Ok(());
        };
        let scoped = match scope_phone_request(req, &manifest, mode) {
            Ok(r) => r,
            Err(denied) => {
                app_stream.write_all(&encode_phone(&denied)?).await?;
                continue;
            }
        };
        match scoped {
            PhoneRequest::Subscribe => {
                let Ok(mut upstream) = UnixStream::connect(&phone_socket).await else {
                    return Ok(());
                };
                upstream
                    .write_all(&encode_phone(&PhoneRequest::Subscribe)?)
                    .await?;
                loop {
                    tokio::select! {
                        resp = read_phone_frame(&mut upstream, decode_phone) => {
                            let Some(resp) = resp? else {
                                return Ok(());
                            };
                            if let Some(filtered) = filter_phone_event(resp, &manifest) {
                                app_stream.write_all(&encode_phone(&filtered)?).await?;
                            }
                        }
                        sub_req = read_phone_frame(&mut app_stream, decode_phone) => {
                            let Some(sub_req) = sub_req? else {
                                return Ok(());
                            };
                            match scope_phone_request(sub_req, &manifest, mode) {
                                Ok(allowed) => {
                                    upstream.write_all(&encode_phone(&allowed)?).await?;
                                }
                                Err(denied) => {
                                    app_stream.write_all(&encode_phone(&denied)?).await?;
                                }
                            }
                        }
                    }
                }
            }
            other => {
                let Ok(mut upstream) = UnixStream::connect(&phone_socket).await else {
                    return Ok(());
                };
                upstream.write_all(&encode_phone(&other)?).await?;
                let resp = match read_phone_frame(&mut upstream, decode_phone).await {
                    Ok(Some(r)) => r,
                    Ok(None) => PhoneResponse::Denied,
                    Err(_) => return Ok(()),
                };
                if let Some(filtered) = filter_phone_event(resp, &manifest) {
                    app_stream.write_all(&encode_phone(&filtered)?).await?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use starship_common::widget_ctl::recv_with_fds;
    use starship_protocol::{
        protostar::Reading,
        vehicle_ipc::{
            checked_length as veh_len, decode as veh_decode, encode as veh_encode,
            State as VehState,
        },
    };
    use std::collections::BTreeMap;
    use tokio::net::UnixListener;

    fn test_manifest(app_id: &str, caps: serde_json::Value) -> AppManifest {
        let val = json!({
            "manifest_version": 1,
            "app_id": app_id,
            "name": app_id,
            "version": "1.0.0",
            "entrypoint": ["/app/bin/app"],
            "capabilities": caps,
        });
        AppManifest::parse_json(&serde_json::to_vec(&val).unwrap()).unwrap()
    }

    fn blocking_send(fd: &OwnedFd, req: &BrokerRequest) {
        let wire = encode_datagram(req).unwrap();
        send_with_fds(fd.as_raw_fd(), &wire, &[]).unwrap();
    }

    fn blocking_recv(fd: &OwnedFd) -> (BrokerEvent, Vec<OwnedFd>) {
        let mut buf = vec![0u8; MAX_MESSAGE_BYTES];
        let (n, fds) = recv_with_fds(fd.as_raw_fd(), &mut buf).unwrap();
        assert!(n > 0);
        (decode_datagram(&buf[..n]).unwrap(), fds)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn undeclared_capability_is_denied() {
        let tmp = tempfile::tempdir().unwrap();
        let broker = AppBroker::new(BrokerConfig {
            sandbox_mode: "host-sandbox".to_owned(),
            vehicle_socket: tmp.path().join("vehicle.sock"),
            phone_socket: tmp.path().join("phone.sock"),
            location_socket: tmp.path().join("location.sock"),
            widget_board_endpoint: None,
        });

        let manifest = test_manifest(
            "org.starship.minimal",
            json!([
                { "capability": "ui.main", "reason": "Main showcase view." }
            ]),
        );
        let (host_fd, app_fd) = socketpair_seqpacket().unwrap();
        broker
            .attach_app(manifest, LifecycleState::Foreground, host_fd, None)
            .unwrap();

        let ev = tokio::task::spawn_blocking(move || {
            let (welcome, _) = blocking_recv(&app_fd);
            assert!(matches!(welcome, BrokerEvent::Welcome { .. }));
            blocking_send(
                &app_fd,
                &BrokerRequest::RequestCapability {
                    request_id: 7,
                    capability: BrokerCapability::AudioPlayback {
                        role: AudioRole::Media,
                    },
                },
            );
            blocking_recv(&app_fd).0
        })
        .await
        .unwrap();

        assert_eq!(
            ev,
            BrokerEvent::CapabilityDenied {
                request_id: 7,
                capability: BrokerCapability::AudioPlayback {
                    role: AudioRole::Media,
                },
                reason: DenyReason::NotDeclaredInManifest,
                detail: "App manifest does not declare audio.playback:media capability.".to_owned(),
            }
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audio_handoff_revokes_previous_holder_before_issuing_new_fd() {
        let tmp = tempfile::tempdir().unwrap();
        let broker = AppBroker::with_revoke_deadline(
            BrokerConfig {
                sandbox_mode: "host-sandbox".to_owned(),
                vehicle_socket: tmp.path().join("vehicle.sock"),
                phone_socket: tmp.path().join("phone.sock"),
                location_socket: tmp.path().join("location.sock"),
                widget_board_endpoint: None,
            },
            Duration::from_millis(500),
        );

        let podcasts = test_manifest(
            "org.starship.podcasts",
            json!([
                { "capability": "ui.main", "reason": "Podcast player UI." },
                { "capability": "audio.playback:media", "reason": "Streams podcast episodes." }
            ]),
        );
        let music = test_manifest(
            "org.starship.music",
            json!([
                { "capability": "ui.main", "reason": "Music player UI." },
                { "capability": "audio.playback:media", "reason": "Streams music tracks." }
            ]),
        );

        let (p_host, p_app) = socketpair_seqpacket().unwrap();
        let (m_host, m_app) = socketpair_seqpacket().unwrap();
        broker
            .attach_app(podcasts, LifecycleState::Background, p_host, None)
            .unwrap();
        broker
            .attach_app(music, LifecycleState::Foreground, m_host, None)
            .unwrap();

        let (p_tx, p_revoked_rx) = oneshot::channel::<bool>();

        let podcasts_task = tokio::task::spawn_blocking(move || {
            let _ = blocking_recv(&p_app); // Welcome
            blocking_send(
                &p_app,
                &BrokerRequest::RequestCapability {
                    request_id: 1,
                    capability: BrokerCapability::AudioPlayback {
                        role: AudioRole::Media,
                    },
                },
            );
            let (ev, mut fds) = blocking_recv(&p_app);
            let lease_id = match ev {
                BrokerEvent::CapabilityGranted { lease_id, .. } => lease_id,
                other => panic!("expected CapabilityGranted, got {other:?}"),
            };
            let audio_fd = fds.pop().unwrap();
            let _ = p_tx.send(true);

            // Wait for FocusRevoking from Music's request
            let (rev_ev, _) = blocking_recv(&p_app);
            match rev_ev {
                BrokerEvent::FocusRevoking {
                    lease_id: rid,
                    requested_by,
                    ..
                } => {
                    assert_eq!(rid, lease_id);
                    assert_eq!(requested_by, "org.starship.music");
                }
                other => panic!("expected FocusRevoking, got {other:?}"),
            }

            // Flush state & send AckRevoke
            blocking_send(&p_app, &BrokerRequest::AckRevoke { lease_id });

            let (done_ev, _) = blocking_recv(&p_app);
            assert!(matches!(
                done_ev,
                BrokerEvent::CapabilityRevoked { lease_id: rid, .. } if rid == lease_id
            ));

            // Kernel-enforced closure: peer end of audio_fd is already closed.
            let mut byte = [0u8; 4];
            let rc = unsafe {
                libc::recv(
                    audio_fd.as_raw_fd(),
                    byte.as_mut_ptr() as *mut _,
                    byte.len(),
                    0,
                )
            };
            assert_eq!(rc, 0, "server audio FD must be closed after revoke");
        });

        // Wait until Podcasts holds active audio lease before Music requests preemption.
        p_revoked_rx.await.unwrap();
        let music_task = tokio::task::spawn_blocking(move || {
            let _ = blocking_recv(&m_app); // Welcome
            blocking_send(
                &m_app,
                &BrokerRequest::RequestCapability {
                    request_id: 99,
                    capability: BrokerCapability::AudioPlayback {
                        role: AudioRole::Media,
                    },
                },
            );
            let (ev, fds) = blocking_recv(&m_app);
            match ev {
                BrokerEvent::CapabilityGranted {
                    request_id: 99,
                    fd_count: 1,
                    ..
                } => assert_eq!(fds.len(), 1),
                other => panic!("expected CapabilityGranted for music, got {other:?}"),
            }
        });

        tokio::try_join!(podcasts_task, music_task).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audio_handoff_enforces_deadline_on_unresponsive_holder() {
        let tmp = tempfile::tempdir().unwrap();
        let broker = AppBroker::with_revoke_deadline(
            BrokerConfig {
                sandbox_mode: "host-sandbox".to_owned(),
                vehicle_socket: tmp.path().join("vehicle.sock"),
                phone_socket: tmp.path().join("phone.sock"),
                location_socket: tmp.path().join("location.sock"),
                widget_board_endpoint: None,
            },
            Duration::from_millis(60),
        );

        let buggy = test_manifest(
            "org.starship.buggy",
            json!([
                { "capability": "ui.main", "reason": "Buggy audio holder." },
                { "capability": "audio.playback:media", "reason": "Plays media without acking revoke." }
            ]),
        );
        let nav = test_manifest(
            "org.starship.nav",
            json!([
                { "capability": "ui.main", "reason": "Navigation prompts." },
                { "capability": "audio.playback:navigation", "reason": "Turn-by-turn voice prompts." }
            ]),
        );

        let (b_host, b_app) = socketpair_seqpacket().unwrap();
        let (n_host, n_app) = socketpair_seqpacket().unwrap();
        broker
            .attach_app(buggy, LifecycleState::Background, b_host, None)
            .unwrap();
        broker
            .attach_app(nav, LifecycleState::Foreground, n_host, None)
            .unwrap();

        let (ready_tx, ready_rx) = oneshot::channel();
        let buggy_holder = tokio::task::spawn_blocking(move || {
            let _ = blocking_recv(&b_app);
            blocking_send(
                &b_app,
                &BrokerRequest::RequestCapability {
                    request_id: 1,
                    capability: BrokerCapability::AudioPlayback {
                        role: AudioRole::Media,
                    },
                },
            );
            let (_, mut fds) = blocking_recv(&b_app);
            let audio_fd = fds.pop().unwrap();
            let _ = ready_tx.send(());
            // Intentionally ignore FocusRevoking and never send AckRevoke
            let _ = blocking_recv(&b_app); // FocusRevoking
            let (ev, _) = blocking_recv(&b_app);
            assert!(matches!(ev, BrokerEvent::CapabilityRevoked { .. }));
            let mut buf = [0u8; 4];
            let rc = unsafe { libc::recv(audio_fd.as_raw_fd(), buf.as_mut_ptr() as *mut _, 4, 0) };
            assert_eq!(rc, 0);
        });

        ready_rx.await.unwrap();
        let nav_requester = tokio::task::spawn_blocking(move || {
            let _ = blocking_recv(&n_app);
            blocking_send(
                &n_app,
                &BrokerRequest::RequestCapability {
                    request_id: 2,
                    capability: BrokerCapability::AudioPlayback {
                        role: AudioRole::Navigation,
                    },
                },
            );
            let (ev, fds) = blocking_recv(&n_app);
            assert!(matches!(
                ev,
                BrokerEvent::CapabilityGranted { request_id: 2, .. }
            ));
            assert_eq!(fds.len(), 1);
        });

        tokio::try_join!(buggy_holder, nav_requester).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn vehicle_proxy_filters_signals_and_commands_per_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let veh_sock = tmp.path().join("vehicle.sock");
        let listener = UnixListener::bind(&veh_sock).unwrap();

        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut hdr = [0u8; 4];
                stream.read_exact(&mut hdr).await.unwrap();
                let len = veh_len(u32::from_be_bytes(hdr)).unwrap();
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).await.unwrap();
                let req = veh_decode(&body).unwrap();
                match req {
                    VehicleRequest::GetState => {
                        let mut signals = BTreeMap::new();
                        signals.insert(
                            "vehicle.speed".to_owned(),
                            Some(Reading::Current(json!(55.0))),
                        );
                        signals
                            .insert("engine.rpm".to_owned(), Some(Reading::Current(json!(2200))));
                        let resp = VehicleResponse::State {
                            state: VehState {
                                cluster_connected: true,
                                adapter_connected: true,
                                source_ready: true,
                                adapter: None,
                                signals,
                                properties: BTreeMap::new(),
                            },
                        };
                        stream.write_all(&veh_encode(&resp).unwrap()).await.unwrap();
                    }
                    VehicleRequest::Command { id, .. } => {
                        let resp = VehicleResponse::CommandResult {
                            id,
                            status: CommandStatus::Unsupported,
                        };
                        stream.write_all(&veh_encode(&resp).unwrap()).await.unwrap();
                    }
                    VehicleRequest::Subscribe => {}
                }
            }
        });

        let broker = AppBroker::new(BrokerConfig {
            sandbox_mode: "host-sandbox".to_owned(),
            vehicle_socket: veh_sock,
            phone_socket: tmp.path().join("phone.sock"),
            location_socket: tmp.path().join("location.sock"),
            widget_board_endpoint: None,
        });
        let manifest = test_manifest(
            "org.starship.speedonly",
            json!([
                { "capability": "ui.main", "reason": "Displays current speed." },
                { "capability": "vehicle.read:vehicle.speed", "reason": "Shows speed readout only." }
            ]),
        );

        let (host_fd, app_fd) = socketpair_seqpacket().unwrap();
        broker
            .attach_app(manifest, LifecycleState::Foreground, host_fd, None)
            .unwrap();

        tokio::task::spawn_blocking(move || {
            use std::io::{Read, Write};
            let _ = blocking_recv(&app_fd); // Welcome
            blocking_send(
                &app_fd,
                &BrokerRequest::RequestCapability {
                    request_id: 1,
                    capability: BrokerCapability::Vehicle,
                },
            );
            let (_, mut fds) = blocking_recv(&app_fd);
            let mut vstream = std::os::unix::net::UnixStream::from(fds.pop().unwrap());

            // GetState returns only vehicle.speed (engine.rpm stripped by manifest filter)
            vstream
                .write_all(&veh_encode(&VehicleRequest::GetState).unwrap())
                .unwrap();
            let mut hdr = [0u8; 4];
            vstream.read_exact(&mut hdr).unwrap();
            let mut body = vec![0u8; veh_len(u32::from_be_bytes(hdr)).unwrap()];
            vstream.read_exact(&mut body).unwrap();
            let VehicleResponse::State { state } = veh_decode(&body).unwrap() else {
                panic!("expected State");
            };
            assert!(state.signals.contains_key("vehicle.speed"));
            assert!(!state.signals.contains_key("engine.rpm"));

            // Undeclared command is denied immediately by broker
            vstream
                .write_all(
                    &veh_encode(&VehicleRequest::Command {
                        id: 44,
                        action: Action::SetCabinTemperature {
                            tenths_celsius: 210,
                        },
                    })
                    .unwrap(),
                )
                .unwrap();
            vstream.read_exact(&mut hdr).unwrap();
            let mut body2 = vec![0u8; veh_len(u32::from_be_bytes(hdr)).unwrap()];
            vstream.read_exact(&mut body2).unwrap();
            assert!(matches!(
                veh_decode::<VehicleResponse>(&body2).unwrap(),
                VehicleResponse::CommandResult {
                    id: 44,
                    status: CommandStatus::Denied
                }
            ));
        })
        .await
        .unwrap();

        srv.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn location_capability_proxies_and_denies_when_undeclared() {
        let tmp = tempfile::tempdir().unwrap();
        let loc_sock = tmp.path().join("location.sock");
        let listener = UnixListener::bind(&loc_sock).unwrap();

        let srv = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req = read_location_frame::<LocationRequest>(&mut stream, decode_location)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(req, LocationRequest::GetState);
            let resp = LocationResponse::State {
                state: starship_protocol::location_ipc::LocationState {
                    source_ready: true,
                    stale: false,
                    device: Some("/dev/ttyACM0".to_owned()),
                    fix: None,
                },
            };
            stream
                .write_all(&encode_location(&resp).unwrap())
                .await
                .unwrap();
        });

        let broker = AppBroker::new(BrokerConfig {
            sandbox_mode: "host-sandbox".to_owned(),
            vehicle_socket: tmp.path().join("vehicle.sock"),
            phone_socket: tmp.path().join("phone.sock"),
            location_socket: loc_sock,
            widget_board_endpoint: None,
        });

        let maps = test_manifest(
            "org.starship.maps",
            json!([
                { "capability": "ui.main", "reason": "Maps UI." },
                { "capability": "location.read", "reason": "Shows live vehicle position on map." }
            ]),
        );
        let (h1, a1) = socketpair_seqpacket().unwrap();
        broker
            .attach_app(maps, LifecycleState::Foreground, h1, None)
            .unwrap();

        tokio::task::spawn_blocking(move || {
            use std::io::{Read, Write};
            let _ = blocking_recv(&a1); // Welcome
            blocking_send(
                &a1,
                &BrokerRequest::RequestCapability {
                    request_id: 10,
                    capability: BrokerCapability::Location,
                },
            );
            let (ev, mut fds) = blocking_recv(&a1);
            assert!(matches!(ev, BrokerEvent::CapabilityGranted { request_id: 10, .. }));
            let mut lstream = std::os::unix::net::UnixStream::from(fds.pop().unwrap());
            lstream
                .write_all(&encode_location(&LocationRequest::GetState).unwrap())
                .unwrap();
            let mut hdr = [0u8; 4];
            lstream.read_exact(&mut hdr).unwrap();
            let len = checked_location_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            lstream.read_exact(&mut body).unwrap();
            let LocationResponse::State { state } = decode_location(&body).unwrap() else {
                panic!("expected LocationResponse::State");
            };
            assert_eq!(state.device.as_deref(), Some("/dev/ttyACM0"));
        })
        .await
        .unwrap();

        srv.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn companion_auth_enforces_app_id_scoping_and_denies_phone_state_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let phone_sock = tmp.path().join("phone.sock");
        let listener = UnixListener::bind(&phone_sock).unwrap();

        let srv = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req = read_phone_frame(&mut stream, decode_phone)
                .await
                .unwrap()
                .unwrap();
            let PhoneRequest::RequestAuthHandoff {
                request_id,
                app_id,
                provider,
                ..
            } = req
            else {
                panic!("expected RequestAuthHandoff, got {req:?}");
            };
            // Broker MUST rewrite spoofed app_id to the verified manifest app_id.
            assert_eq!(app_id, "org.starship.music");
            let resp = PhoneResponse::AuthHandoff {
                result: AuthHandoffResult {
                    request_id,
                    app_id,
                    provider,
                    status: AuthHandoffStatus::Approved,
                    access_token: Some("tok_scoped_music".to_owned()),
                    expires_in_secs: Some(3600),
                    detail: "ok".to_owned(),
                },
            };
            stream
                .write_all(&encode_phone(&resp).unwrap())
                .await
                .unwrap();
        });

        let broker = AppBroker::new(BrokerConfig {
            sandbox_mode: "host-sandbox".to_owned(),
            vehicle_socket: tmp.path().join("vehicle.sock"),
            phone_socket: phone_sock,
            location_socket: tmp.path().join("location.sock"),
            widget_board_endpoint: None,
        });

        let music = test_manifest(
            "org.starship.music",
            json!([
                { "capability": "ui.main", "reason": "Music UI." },
                { "capability": "companion.auth", "reason": "Signs into music service via iPhone." }
            ]),
        );
        let (h1, a1) = socketpair_seqpacket().unwrap();
        broker
            .attach_app(music, LifecycleState::Foreground, h1, None)
            .unwrap();

        tokio::task::spawn_blocking(move || {
            use std::io::{Read, Write};
            let _ = blocking_recv(&a1); // Welcome
            blocking_send(
                &a1,
                &BrokerRequest::RequestCapability {
                    request_id: 20,
                    capability: BrokerCapability::CompanionAuth,
                },
            );
            let (ev, mut fds) = blocking_recv(&a1);
            assert!(matches!(ev, BrokerEvent::CapabilityGranted { request_id: 20, .. }));
            let mut pstream = std::os::unix::net::UnixStream::from(fds.pop().unwrap());

            // GetState must be denied on an AuthOnly stream.
            pstream
                .write_all(&encode_phone(&PhoneRequest::GetState).unwrap())
                .unwrap();
            let mut hdr = [0u8; 4];
            pstream.read_exact(&mut hdr).unwrap();
            let len = checked_phone_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            pstream.read_exact(&mut body).unwrap();
            assert_eq!(
                decode_phone::<PhoneResponse>(&body).unwrap(),
                PhoneResponse::Denied
            );

            // Attempt to spoof another app_id — broker rewrites to org.starship.music.
            pstream
                .write_all(
                    &encode_phone(&PhoneRequest::RequestAuthHandoff {
                        request_id: 5,
                        app_id: "org.starship.evil".to_owned(),
                        provider: "apple_music".to_owned(),
                        scopes: vec!["library.read".to_owned()],
                        auth_url: "https://music.example.invalid/oauth".to_owned(),
                    })
                    .unwrap(),
                )
                .unwrap();
            pstream.read_exact(&mut hdr).unwrap();
            let len2 = checked_phone_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body2 = vec![0u8; len2];
            pstream.read_exact(&mut body2).unwrap();
            let PhoneResponse::AuthHandoff { result } = decode_phone(&body2).unwrap() else {
                panic!("expected AuthHandoff");
            };
            assert_eq!(result.app_id, "org.starship.music");
            assert_eq!(result.access_token.as_deref(), Some("tok_scoped_music"));
        })
        .await
        .unwrap();

        srv.abort();
    }
}
