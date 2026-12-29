pub mod api;
pub mod db;
pub mod proxy;
mod seerr_api;
pub(crate) mod seerr_art;
mod seerr_cache;
pub mod subtitle;
pub mod sync;
mod trickplay;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, Weak};

use anyhow::{Context, Result};
use tokio::sync::{Mutex as AsyncMutex, RwLock, Semaphore, broadcast};

use runefin_core::JellyfinClient;
use runefin_core::config::{Config, cache_dir, data_dir};
use runefin_core::models::{AudioDeviceInfo, DaemonEvent, PlaybackSnapshot};

type DefaultsSlot = Arc<AsyncMutex<Option<(std::time::Instant, runefin_core::PlaybackInfo)>>>;

pub struct AppState {
    seerr: seerr_cache::Cache,
    active_requests: Mutex<seerr_api::ActiveRequests>,
    trickplay: trickplay::Trickplay,
    pub(crate) seerr_art: seerr_art::SeerrArt,
    pub config: RwLock<Config>,
    pub db: Arc<Mutex<db::Db>>,
    pub jellyfin: RwLock<Option<JellyfinClient>>,
    pub user_id: RwLock<Option<String>>,
    pub events: broadcast::Sender<DaemonEvent>,
    pub ui_clients: AtomicUsize,
    pub downloads_in_flight: Mutex<HashSet<String>>,
    pub download_slots: Semaphore,
    pub prewarm_lock: AsyncMutex<()>,
    pub sync_lock: AsyncMutex<()>,
    pub artwork_locks: Mutex<HashMap<PathBuf, Weak<AsyncMutex<()>>>>,
    server_defaults: Mutex<HashMap<String, DefaultsSlot>>,
    subtitle_http: reqwest::Client,
    subtitle_flights: Mutex<HashMap<String, Weak<subtitle::Flight>>>,
    pub playback: RwLock<PlaybackSnapshot>,
    pub audio_devices: RwLock<Vec<AudioDeviceInfo>>,
    pub artwork_dir: PathBuf,
    pub offline_dir: PathBuf,
    pub prewarm_dir: PathBuf,
    pub clips_dir: PathBuf,
}

impl AppState {
    fn invalidate_defaults(&self, id: &str) {
        if let Ok(mut cache) = self.server_defaults.lock() {
            cache.remove(id);
        }
    }

    /// Keep this file open for the daemon's lifetime, including startup recovery.
    /// An alternate TCP port and runtime directory must not create a second writer.
    pub fn lock_data_dir() -> Result<std::fs::File> {
        let data = data_dir();
        std::fs::create_dir_all(&data)?;
        let owner = std::fs::File::open(data)?;
        owner.try_lock().context("lock runefind data directory")?;
        Ok(owner)
    }

    pub fn new(config: Config) -> Result<Arc<Self>> {
        let data = data_dir();
        std::fs::create_dir_all(&data)?;
        let db = db::Db::open(&data.join("runefind.db"))?;
        let jf = config
            .resolve_jellyfin_api_key()
            .ok()
            .and_then(|key| JellyfinClient::new(&config.jellyfin_url, key).ok());
        let state = Self::build(config, db, data, cache_dir(), jf)?;
        proxy::recover(&state)?;
        Ok(state)
    }

    /// No credential lookup or access to the user's database or caches.
    pub fn isolated(config: Config, db: db::Db, dir: PathBuf) -> Arc<Self> {
        Self::build(config, db, dir.clone(), dir, None).expect("isolated daemon state")
    }

    fn build(
        config: Config,
        db: db::Db,
        data: PathBuf,
        cache: PathBuf,
        jf: Option<JellyfinClient>,
    ) -> Result<Arc<Self>> {
        let artwork_dir = cache.join("artwork");
        let prewarm_dir = cache.join("prewarm");
        let offline_dir = data.join("offline");
        let clips_dir = data.join("clips");
        std::fs::create_dir_all(&artwork_dir)?;
        std::fs::create_dir_all(&prewarm_dir)?;
        std::fs::create_dir_all(&offline_dir)?;
        std::fs::create_dir_all(&clips_dir)?;

        let (events, _) = broadcast::channel(256);
        let seerr_art = seerr_art::SeerrArt::new(cache.join("seerr-art"))?;

        Ok(Arc::new(Self {
            seerr: seerr_cache::Cache::default(),
            active_requests: Mutex::default(),
            trickplay: trickplay::Trickplay::new(cache.join("trickplay")),
            seerr_art,
            config: RwLock::new(config),
            db: Arc::new(Mutex::new(db)),
            jellyfin: RwLock::new(jf),
            user_id: RwLock::new(None),
            events,
            ui_clients: AtomicUsize::new(0),
            downloads_in_flight: Mutex::default(),
            download_slots: Semaphore::new(2),
            prewarm_lock: AsyncMutex::default(),
            sync_lock: AsyncMutex::default(),
            artwork_locks: Mutex::default(),
            server_defaults: Mutex::default(),
            subtitle_flights: Mutex::default(),
            subtitle_http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(15))
                .build()?,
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

    /// Caller holds the config write lock. No lookup from a retired account
    /// may repopulate either handle after this point.
    async fn reset_identity(&self) {
        let mut client = self.jellyfin.write().await;
        let mut user = self.user_id.write().await;
        self.seerr.reset();
        *self.active_requests.lock().unwrap() = Default::default();
        *client = None;
        *user = None;
        self.server_defaults.lock().unwrap().clear();
    }

    pub async fn client_and_user(&self) -> Result<(JellyfinClient, String)> {
        let config = self.config.read().await;
        let generation = self.seerr.generation();
        let cached = self.jellyfin.read().await.clone();
        if let (Some(jf), Some(uid)) = (&cached, self.user_id.read().await.clone()) {
            return Ok((jf.clone(), uid));
        }
        let cfg = config.clone();
        drop(config);
        self.resolve_identity(cfg, cached, generation).await
    }

    async fn resolve_identity(
        &self,
        cfg: Config,
        cached: Option<JellyfinClient>,
        generation: usize,
    ) -> Result<(JellyfinClient, String)> {
        let username = cfg.jellyfin_user.clone();
        let jf = match cached {
            Some(c) => c,
            None => {
                // Retry key resolution lazily (e.g. if runefind started at boot before
                // Wi-Fi/1Password was online and cached None at startup).
                tokio::task::spawn_blocking(move || {
                    let key = cfg.resolve_jellyfin_api_key().map_err(|_| {
                        anyhow::anyhow!("Jellyfin client not initialized (check API key)")
                    })?;
                    JellyfinClient::new(&cfg.jellyfin_url, key)
                })
                .await??
            }
        };
        let uid = jf.resolve_user_id(&username).await?;
        let _config = self.config.read().await;
        anyhow::ensure!(self.seerr.generation() == generation, "account changed");
        self.jellyfin
            .write()
            .await
            .get_or_insert_with(|| jf.clone());
        *self.user_id.write().await = Some(uid.clone());
        Ok((jf, uid))
    }
}
