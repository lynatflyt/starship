use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tracing::{debug, warn};

/// Manages persistent configuration storage
#[derive(Clone)]
pub struct StorageManager {
    root_path: PathBuf,
    // In-memory cache: app_id -> (key -> value)
    cache: Arc<RwLock<HashMap<String, HashMap<String, Value>>>>,
}

impl StorageManager {
    pub fn new() -> Result<Self> {
        // Determine storage root
        let root_path = if let Ok(dev_root) = std::env::var("STARSHIP_DEV_ROOT") {
            let path = PathBuf::from(dev_root);
            warn!("Running in DEV MODE. Storage root: {:?}", path);
            path
        } else if let Some(proj_dirs) = ProjectDirs::from("com", "starship", "system") {
            proj_dirs.data_dir().to_path_buf()
        } else {
            // Fallback
            PathBuf::from("./starship-data")
        };

        if !root_path.exists() {
            fs::create_dir_all(&root_path).context("Failed to create storage root")?;
        }

        Ok(Self {
            root_path,
            cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Get the path for an app's storage file
    fn get_app_path(&self, app_id: &str) -> PathBuf {
        self.root_path.join(app_id).join("config.json")
    }

    /// Ensure the app's cache is loaded from disk
    fn ensure_loaded(&self, app_id: &str) -> Result<()> {
        // fast path: check read lock
        if self.cache.read().unwrap().contains_key(app_id) {
            return Ok(());
        }

        // slow path: load from disk
        let path = self.get_app_path(app_id);
        let data: HashMap<String, Value> = if path.exists() {
            let content = fs::read_to_string(&path)
                .with_context(|| format!("Failed to read config for {}", app_id))?;
            serde_json::from_str(&content)
                .with_context(|| format!("Failed to parse config for {}", app_id))?
        } else {
            HashMap::new()
        };

        // write to cache
        let mut cache = self.cache.write().unwrap();
        cache.insert(app_id.to_string(), data);
        debug!("Loaded config for {}", app_id);

        Ok(())
    }

    pub fn get(&self, app_id: &str, key: &str) -> Result<Value> {
        self.ensure_loaded(app_id)?;
        
        let cache = self.cache.read().unwrap();
        if let Some(app_data) = cache.get(app_id) {
            if let Some(val) = app_data.get(key) {
                return Ok(val.clone());
            }
        }
        
        Ok(Value::Null)
    }

    pub fn set(&self, app_id: &str, key: &str, value: Value) -> Result<()> {
        self.ensure_loaded(app_id)?;

        // Update cache
        {
            let mut cache = self.cache.write().unwrap();
            let app_data = cache.get_mut(app_id).expect("App data should be loaded");
            app_data.insert(key.to_string(), value);
        }

        // Persist to disk (simple synchronous write for now)
        self.persist(app_id)?;

        Ok(())
    }

    fn persist(&self, app_id: &str) -> Result<()> {
        let cache = self.cache.read().unwrap();
        if let Some(app_data) = cache.get(app_id) {
            let path = self.get_app_path(app_id);
            
            // Ensure parent dir exists
            if let Some(parent) = path.parent() {
                if !parent.exists() {
                    fs::create_dir_all(parent)?;
                }
            }

            let content = serde_json::to_string_pretty(app_data)?;
            fs::write(&path, content)
                .with_context(|| format!("Failed to write config for {}", app_id))?;
            debug!("Persisted config for {}", app_id);
        }
        Ok(())
    }
}
