use crate::secrets::SecretManager;
use crate::storage::StorageManager;
use std::sync::{Arc, RwLock};
use tracing::info;
use zbus::{
    fdo, interface,
    zvariant::{OwnedValue, Str},
};

pub struct SystemService {
    storage: StorageManager,
    secrets: SecretManager,
    theme: Arc<RwLock<String>>,
    distance_unit: Arc<RwLock<String>>,
    temp_unit: Arc<RwLock<String>>,
}

impl SystemService {
    pub fn new(storage: StorageManager) -> Self {
        let secrets = SecretManager::new();

        let theme = storage
            .get("system", "theme")
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "dark".to_string());

        let distance_unit = storage
            .get("system", "distance_unit")
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "metric".to_string());

        let temp_unit = storage
            .get("system", "temp_unit")
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "celsius".to_string());

        Self {
            storage,
            secrets,
            theme: Arc::new(RwLock::new(theme)),
            distance_unit: Arc::new(RwLock::new(distance_unit)),
            temp_unit: Arc::new(RwLock::new(temp_unit)),
        }
    }
}

#[interface(name = "com.starship.System1")]
impl SystemService {
    async fn set_config(&self, app_id: String, key: String, value: OwnedValue) -> fdo::Result<()> {
        info!("SetConfig: {}/{}", app_id, key);

        let json_val = serde_json::to_value(&value)
            .map_err(|e| fdo::Error::Failed(format!("Serialization error: {}", e)))?;

        self.storage
            .set(&app_id, &key, json_val)
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;

        Ok(())
    }

    async fn get_config(&self, app_id: String, key: String) -> fdo::Result<OwnedValue> {
        let json_val = self
            .storage
            .get(&app_id, &key)
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;

        // Convert serde_json::Value to zvariant::OwnedValue
        let val: OwnedValue = match json_val {
            serde_json::Value::Null => OwnedValue::from(0u8),
            serde_json::Value::Bool(b) => OwnedValue::from(b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    OwnedValue::from(i)
                } else if let Some(f) = n.as_f64() {
                    OwnedValue::from(f)
                } else {
                    OwnedValue::from(Str::from(n.to_string()))
                }
            }
            serde_json::Value::String(s) => OwnedValue::from(Str::from(s)),
            serde_json::Value::Array(_) => OwnedValue::from(Str::from(json_val.to_string())),
            serde_json::Value::Object(_) => OwnedValue::from(Str::from(json_val.to_string())),
        };

        Ok(val)
    }

    async fn set_secret(&self, app_id: String, key: String, value: String) -> fdo::Result<()> {
        info!("SetSecret: {}/{}", app_id, key);
        self.secrets
            .set(&app_id, &key, &value)
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }

    async fn get_secret(&self, app_id: String, key: String) -> fdo::Result<String> {
        self.secrets
            .get(&app_id, &key)
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    // Properties

    #[zbus(property)]
    fn theme(&self) -> String {
        self.theme.read().unwrap().clone()
    }

    #[zbus(property)]
    fn set_theme(&mut self, theme: String) -> fdo::Result<()> {
        let valid = matches!(theme.as_str(), "light" | "dark" | "auto");
        if !valid {
            return Err(fdo::Error::InvalidArgs("Invalid theme".into()));
        }

        *self.theme.write().unwrap() = theme.clone();

        self.storage
            .set("system", "theme", serde_json::Value::String(theme))
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;

        Ok(())
    }

    #[zbus(property)]
    fn distance_unit(&self) -> String {
        self.distance_unit.read().unwrap().clone()
    }

    #[zbus(property)]
    fn set_distance_unit(&mut self, unit: String) -> fdo::Result<()> {
        if !matches!(unit.as_str(), "metric" | "imperial") {
            return Err(fdo::Error::InvalidArgs("Invalid distance unit".into()));
        }

        *self.distance_unit.write().unwrap() = unit.clone();

        self.storage
            .set("system", "distance_unit", serde_json::Value::String(unit))
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }

    #[zbus(property)]
    fn temperature_unit(&self) -> String {
        self.temp_unit.read().unwrap().clone()
    }

    #[zbus(property)]
    fn set_temperature_unit(&mut self, unit: String) -> fdo::Result<()> {
        if !matches!(unit.as_str(), "celsius" | "fahrenheit") {
            return Err(fdo::Error::InvalidArgs("Invalid temp unit".into()));
        }

        *self.temp_unit.write().unwrap() = unit.clone();

        self.storage
            .set("system", "temp_unit", serde_json::Value::String(unit))
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }
}
