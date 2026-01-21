use anyhow::{Context, Result};
use keyring::Entry;
use tracing::{debug, info};

pub struct SecretManager;

impl SecretManager {
    pub fn new() -> Self {
        Self
    }

    fn get_service_name(app_id: &str) -> String {
        format!("starship.{}", app_id)
    }

    pub fn get(&self, app_id: &str, key: &str) -> Result<String> {
        let service = Self::get_service_name(app_id);
        let entry = Entry::new(&service, key).context("Failed to create keyring entry")?;
        
        match entry.get_password() {
            Ok(secret) => Ok(secret),
            Err(keyring::Error::NoEntry) => {
                debug!("No secret found for {}/{}", app_id, key);
                Ok(String::new()) // Return empty string if not found, or maybe error?
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn set(&self, app_id: &str, key: &str, value: &str) -> Result<()> {
        let service = Self::get_service_name(app_id);
        let entry = Entry::new(&service, key).context("Failed to create keyring entry")?;
        
        entry.set_password(value).context("Failed to save secret")?;
        info!("Saved secret for {}/{}", app_id, key);
        Ok(())
    }
}
