use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::broadcast;
use tracing::{error, info, warn};

/// Manages child processes (privileged services)
#[derive(Clone)]
pub struct ProcessManager {
    /// Set of currently running privileged PIDs
    trusted_pids: Arc<RwLock<HashSet<u32>>>,
    /// Configuration of services (Name -> Executable Path)
    services: Arc<RwLock<HashMap<String, String>>>,
    /// Controls for running services (Name -> Stop Signal Sender)
    controls: Arc<RwLock<HashMap<String, broadcast::Sender<()>>>>,
}

impl ProcessManager {
    pub fn new() -> Self {
        Self {
            trusted_pids: Arc::new(RwLock::new(HashSet::new())),
            services: Arc::new(RwLock::new(HashMap::new())),
            controls: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Check if a PID belongs to a privileged child process
    pub fn is_privileged(&self, pid: u32) -> bool {
        self.trusted_pids.read().unwrap().contains(&pid)
    }

    /// Register and start a service
    pub fn start_service(&self, name: String, path: String) {
        self.register_service(name.clone(), path.clone());
        self.spawn_supervisor(name, path);
    }

    /// Register a service configuration without starting it
    pub fn register_service(&self, name: String, path: String) {
        let mut services = self.services.write().unwrap();
        services.insert(name, path);
    }

    /// Start a service that was previously registered
    pub fn start_registered_service(&self, name: &str) -> bool {
        let path = {
            let services = self.services.read().unwrap();
            services.get(name).cloned()
        };

        if let Some(path) = path {
            // Check if already running
            let running = {
                let controls = self.controls.read().unwrap();
                controls.contains_key(name)
            };

            if !running {
                // Register stop channel
                let (tx, _) = broadcast::channel(1);
                {
                    let mut controls = self.controls.write().unwrap();
                    controls.insert(name.to_string(), tx);
                }
                self.spawn_supervisor(name.to_string(), path);
            }
            true
        } else {
            false
        }
    }

    /// Stop a running service
    pub fn stop_service(&self, name: &str) {
        let tx = {
            let mut controls = self.controls.write().unwrap();
            controls.remove(name)
        };

        if let Some(tx) = tx {
            info!("Stopping service: {}", name);
            let _ = tx.send(());
        } else {
            warn!("Service {} is not running", name);
        }
    }

    /// List running services
    pub fn list_services(&self) -> Vec<String> {
        self.controls.read().unwrap().keys().cloned().collect()
    }

    fn spawn_supervisor(&self, name: String, path: String) {
        let manager = self.clone();

        tokio::spawn(async move {
            info!("Supervisor started for: {} ({})", name, path);

            // Get our stop signal receiver
            let mut stop_rx = {
                let controls = manager.controls.read().unwrap();
                if let Some(tx) = controls.get(&name) {
                    tx.subscribe()
                } else {
                    return; // Should not happen
                }
            };

            loop {
                // Check if we should stop before spawning (e.g. rapid toggle)
                if stop_rx.try_recv().is_ok() {
                    break;
                }

                match Command::new(&path)
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit())
                    .kill_on_drop(true) // Ensure child dies if this task dies
                    .spawn()
                {
                    Ok(mut child) => {
                        if let Some(id) = child.id() {
                            info!("Service {} started with PID {}", name, id);
                            manager.trusted_pids.write().unwrap().insert(id);

                            // Wait for exit OR stop signal
                            tokio::select! {
                                status = child.wait() => {
                                    // Child exited naturally (crash or normal exit)
                                    match status {
                                        Ok(s) => warn!("Service {} exited: {}", name, s),
                                        Err(e) => error!("Service {} wait error: {}", name, e),
                                    }

                                    // Cleanup PID
                                    manager.trusted_pids.write().unwrap().remove(&id);

                                    // Check if we should stop (race condition check)
                                    if stop_rx.try_recv().is_ok() {
                                        info!("Service {} stopped by user", name);
                                        break;
                                    }

                                    // Restart logic
                                    info!("Restarting service {} in 2 seconds...", name);
                                    tokio::time::sleep(Duration::from_secs(2)).await;
                                }
                                _ = stop_rx.recv() => {
                                    info!("Killing service {}...", name);
                                    let _ = child.kill().await;
                                    manager.trusted_pids.write().unwrap().remove(&id);
                                    break;
                                }
                            }
                        } else {
                            error!("Failed to get PID for service {}", name);
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                    }
                    Err(e) => {
                        error!("Failed to spawn service {}: {}", name, e);
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
            info!("Supervisor for {} stopped", name);
        });
    }
}
