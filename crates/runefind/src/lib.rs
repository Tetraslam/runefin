pub mod api;
pub mod db;
pub mod proxy;
pub mod sync;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use tokio::sync::{RwLock, broadcast};

use runefin_core::JellyfinClient;
use runefin_core::config::{Config, cache_dir, data_dir};
use runefin_core::models::{AudioDeviceInfo, DaemonEvent, PlaybackSnapshot};

pub struct AppState {
    pub config: RwLock<Config>,
    pub db: Arc<Mutex<db::Db>>,
    pub jellyfin: RwLock<Option<JellyfinClient>>,
    pub user_id: RwLock<Option<String>>,
    pub events: broadcast::Sender<DaemonEvent>,
    pub playback: RwLock<PlaybackSnapshot>,
    pub audio_devices: RwLock<Vec<AudioDeviceInfo>>,
    pub artwork_dir: PathBuf,
    pub offline_dir: PathBuf,
    pub prewarm_dir: PathBuf,
    pub clips_dir: PathBuf,
}

impl AppState {
    pub fn new(config: Config) -> Result<Arc<Self>> {
        let data = data_dir();
        let cache = cache_dir();
        let artwork_dir = cache.join("artwork");
        let prewarm_dir = cache.join("prewarm");
        let offline_dir = data.join("offline");
        let clips_dir = data.join("clips");
        std::fs::create_dir_all(&artwork_dir)?;
        std::fs::create_dir_all(&prewarm_dir)?;
        std::fs::create_dir_all(&offline_dir)?;
        std::fs::create_dir_all(&clips_dir)?;

        let db_path = data.join("runefind.db");
        let db = db::Db::open(&db_path)?;
        let (events, _) = broadcast::channel(256);

        let jf = config
            .resolve_jellyfin_api_key()
            .ok()
            .and_then(|key| JellyfinClient::new(&config.jellyfin_url, key).ok());

        Ok(Arc::new(Self {
            config: RwLock::new(config),
            db: Arc::new(Mutex::new(db)),
            jellyfin: RwLock::new(jf),
            user_id: RwLock::new(None),
            events,
            playback: RwLock::new(PlaybackSnapshot {
                speed: 1.0,
                volume: 100.0,
                ..PlaybackSnapshot::default()
            }),
            audio_devices: RwLock::new(Vec::new()),
            artwork_dir,
            offline_dir,
            prewarm_dir,
            clips_dir,
        }))
    }

    pub fn emit(&self, kind: &str, payload: serde_json::Value) {
        let ev = DaemonEvent {
            kind: kind.to_string(),
            payload,
            ts_ms: chrono::Utc::now().timestamp_millis(),
        };
        let _ = self.events.send(ev);
    }

    pub async fn client_and_user(&self) -> Result<(JellyfinClient, String)> {
        let jf =
            self.jellyfin.read().await.clone().ok_or_else(|| {
                anyhow::anyhow!("Jellyfin client not initialized (check API key)")
            })?;
        if let Some(uid) = self.user_id.read().await.clone() {
            return Ok((jf, uid));
        }
        let username = self.config.read().await.jellyfin_user.clone();
        let uid = jf.resolve_user_id(&username).await?;
        *self.user_id.write().await = Some(uid.clone());
        Ok((jf, uid))
    }
}
