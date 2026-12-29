//! Cache upstream DTOs only. The route layer rechecks SQLite on every hit.
use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use runefin_core::{
    SeerrDetail, SeerrDiscoverPayload, SeerrProfileOption, SeerrRequestItem, SeerrSearchResult,
    seerr::{SeerrClient, SeerrError},
};
use tokio::sync::OnceCell;

use crate::AppState;

type Result<T> = std::result::Result<T, SeerrError>;
type Slot<T> = Arc<OnceCell<(Instant, T)>>;
const SESSION_TTL: u64 = 900;
const REQUEST_TTL: u64 = 30;

struct Reads<K, V, const LIMIT: usize, const SECONDS: u64>(Mutex<HashMap<K, Slot<V>>>);

impl<K, V, const N: usize, const S: u64> Default for Reads<K, V, N, S> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Eq + Hash + Clone, V: Clone, const N: usize, const S: u64> Reads<K, V, N, S> {
    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    async fn get(
        &self,
        key: K,
        refresh: bool,
        fetch: impl Future<Output = Result<V>>,
    ) -> Result<V> {
        let slot = {
            let mut map = self.0.lock().unwrap();
            // Refresh joins an in-progress fill, but bypasses a completed one.
            if let Some((when, _)) = map.get(&key).and_then(|entry| entry.get())
                && (refresh || when.elapsed() >= Duration::from_secs(S))
            {
                map.remove(&key);
            }
            if map.len() >= N && !map.contains_key(&key) {
                // Never evict live fills. An abandoned initializer has no other owner.
                let oldest = map
                    .iter()
                    .filter_map(|(k, v)| {
                        let time = v.get().map(|(t, _)| *t);
                        (time.is_some() || Arc::strong_count(v) == 1).then_some((k, time))
                    })
                    .min_by_key(|(_, time)| *time)
                    .map(|(k, _)| k.clone());
                map.remove(&oldest.ok_or(SeerrError::Transport)?);
            }
            map.entry(key.clone()).or_default().clone()
        };
        let (_, value) = slot
            .get_or_try_init(|| async { fetch.await.map(|v| (Instant::now(), v)) })
            .await?;
        // A mutation or config change may have detached this fill mid-flight.
        if !self
            .0
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|v| Arc::ptr_eq(v, &slot))
        {
            return Err(SeerrError::Conflict);
        }
        Ok(value.clone())
    }
}

#[derive(Default)]
pub(crate) struct Cache {
    generation: Arc<AtomicUsize>,
    auth: Reads<(), Arc<Session>, 1, SESSION_TTL>,
    warming: AtomicBool,
    pub mutations: Mutex<HashSet<String>>,
}

impl Cache {
    /// Home never waits for authentication or a request page. Serve the last
    /// completed page while revalidating it against the current account.
    pub fn home_requests(&self, state: &Arc<AppState>) -> Vec<SeerrRequestItem> {
        let (rows, fresh) = self.cached_requests().unwrap_or_default();
        if !fresh && !self.warming.swap(true, Ordering::AcqRel) {
            let state = state.clone();
            tokio::spawn(async move {
                let result = crate::seerr_api::refresh_requests(&state, false).await;
                state.seerr.warming.store(false, Ordering::Release);
                if result.is_ok()
                    && state
                        .seerr
                        .cached_requests()
                        .is_some_and(|(rows, fresh)| fresh && !rows.is_empty())
                {
                    state.emit("home.updated", serde_json::json!({}));
                }
            });
        }
        rows
    }

    fn cached_requests(&self) -> Option<(Vec<SeerrRequestItem>, bool)> {
        let auth = self.auth.0.lock().unwrap();
        let (started, session) = auth.get(&())?.get()?;
        if !session.is_current()
            || session.rejected.load(Ordering::Acquire)
            || started.elapsed() >= Duration::from_secs(SESSION_TTL)
        {
            return None;
        }
        let Some(user) = *session.linked.get()? else {
            return Some((Vec::new(), true));
        };
        let pages = session.requests.0.lock().unwrap();
        let (when, rows) = pages
            .iter()
            .filter(|((filter, _), _)| filter == "all")
            .filter_map(|(_, slot)| slot.get())
            .max_by_key(|(when, _)| *when)?;
        let mine = rows
            .iter()
            .filter(|r| r.requested_by_id == Some(user))
            .cloned()
            .collect();
        Some((mine, when.elapsed() < Duration::from_secs(REQUEST_TTL)))
    }

    pub fn generation(&self) -> usize {
        self.generation.load(Ordering::Acquire)
    }

    pub fn reset(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.auth.clear();
    }

    // Auth TTL can expire between dispatch and confirmation of a write.
    pub fn invalidate(&self, writer: &Session) {
        writer.invalidate();
        if let Some((_, current)) = self.auth.0.lock().unwrap().get(&()).and_then(|s| s.get())
            && writer.generation == current.generation
            && !std::ptr::eq(writer, current.as_ref())
        {
            current.invalidate();
        }
    }

    pub async fn session(&self, state: &AppState) -> Result<Arc<Session>> {
        self.auth.0.lock().unwrap().retain(|_, slot| {
            slot.get()
                .is_none_or(|(_, s)| !s.rejected.load(Ordering::Acquire))
        });
        let session = self
            .auth
            .get((), false, async {
                let generation = self.generation();
                let cfg = state.config.read().await.clone();
                let (jf, user) = state
                    .client_and_user()
                    .await
                    .map_err(|_| SeerrError::Transport)?;
                if generation != self.generation() {
                    return Err(SeerrError::Conflict);
                }
                let client = SeerrClient::resolve(&cfg, &jf, &user).await?;
                Ok(Arc::new(Session {
                    client,
                    user_id: user,
                    linked: OnceCell::new(),
                    generation,
                    current: self.generation.clone(),
                    rejected: AtomicBool::default(),
                    discover: Reads::default(),
                    profiles: Reads::default(),
                    requests: Reads::default(),
                    search: Reads::default(),
                    detail: Reads::default(),
                }))
            })
            .await?;
        if !session.is_current() {
            return Err(SeerrError::Conflict);
        }
        Ok(session)
    }
}

pub(crate) struct Session {
    pub client: SeerrClient,
    pub user_id: String,
    linked: OnceCell<Option<i64>>,
    generation: usize,
    current: Arc<AtomicUsize>,
    rejected: AtomicBool,
    discover: Reads<(), SeerrDiscoverPayload, 1, 300>,
    profiles: Reads<String, Vec<SeerrProfileOption>, 2, 600>,
    requests: Reads<(String, u32), Vec<SeerrRequestItem>, 16, REQUEST_TTL>,
    search: Reads<(String, u32), Vec<SeerrSearchResult>, 128, 60>,
    detail: Reads<(String, i64), SeerrDetail, 128, 60>,
}

impl Session {
    pub fn is_current(&self) -> bool {
        self.generation == self.current.load(Ordering::Acquire)
    }

    fn invalidate(&self) {
        self.discover.clear();
        self.requests.clear();
        self.search.clear();
        self.detail.clear();
    }

    fn checked<T>(&self, result: Result<T>) -> Result<T> {
        if matches!(
            result,
            Err(SeerrError::Unauthorized | SeerrError::Forbidden)
        ) {
            self.rejected.store(true, Ordering::Release);
        }
        if !self.is_current() {
            return Err(SeerrError::Conflict);
        }
        result
    }

    pub async fn discover(&self, refresh: bool) -> Result<SeerrDiscoverPayload> {
        self.checked(
            self.discover
                .get((), refresh, self.client.discover_home())
                .await,
        )
    }

    pub async fn profiles(&self, kind: &str) -> Result<Vec<SeerrProfileOption>> {
        if !matches!(kind, "movie" | "tv") {
            return Err(SeerrError::InvalidInput);
        }
        self.checked(
            self.profiles
                .get(kind.into(), false, self.client.list_profiles(kind))
                .await,
        )
    }

    pub async fn search(&self, q: &str, page: u32) -> Result<Vec<SeerrSearchResult>> {
        if q.trim().is_empty() || q.trim().chars().count() > 256 || !(1..=500).contains(&page) {
            return Err(SeerrError::InvalidInput);
        }
        self.checked(
            self.search
                .get((q.trim().into(), page), false, self.client.search(q, page))
                .await,
        )
    }

    pub async fn detail(&self, kind: &str, id: i64) -> Result<SeerrDetail> {
        self.checked(
            self.detail
                .get((kind.into(), id), false, self.client.detail(kind, id))
                .await,
        )
    }

    pub async fn linked_user(&self) -> Option<i64> {
        self.linked
            .get_or_try_init(|| self.client.resolve_user_id_by_jellyfin_id(&self.user_id))
            .await
            .ok()
            .copied()
            .flatten()
    }

    pub async fn requests(
        &self,
        filter: &str,
        take: u32,
        refresh: bool,
    ) -> Result<Vec<SeerrRequestItem>> {
        if refresh {
            // A progress update also changes filtered and shorter pages.
            self.requests
                .0
                .lock()
                .unwrap()
                .retain(|_, slot| slot.get().is_none());
        }
        self.checked(
            self.requests
                .get(
                    (filter.into(), take),
                    refresh,
                    self.client.list_requests(filter, take),
                )
                .await,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cold_home_does_not_wait_for_seerr_and_reset_discards_the_shelf() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;
        const USER: &str = "11112222333344445555666677778888";
        let gate = Arc::new(tokio::sync::Notify::new());
        let blocked = gate.clone();
        let app = Router::new()
            .route("/api/v1/user", get(|| async {
                Json(json!({"results":[{"id":7,"jellyfinUserId":USER}]}))
            }))
            .route("/api/v1/request", get(move || {
                let blocked = blocked.clone();
                async move {
                    blocked.notified().await;
                    let row = |id| json!({"id":id,"status":2,"type":"movie","requestedBy":{"id":id},
                        "media":{"tmdbId":id,"status":5,"title":"Test","releaseDate":"2020-01-01","posterPath":"/test.jpg"}});
                    Json(json!({"results":[row(6),row(7)]}))
                }
            }));
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", tcp.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut cfg = runefin_core::Config::default();
        cfg.ecosystem.seerr_url = Some(url.clone());
        cfg.ecosystem.seerr_api_key = Some("fixture".into());
        let state = AppState::isolated(cfg, crate::db::Db::open_in_memory().unwrap(), dir.clone());
        *state.jellyfin.write().await =
            Some(runefin_core::JellyfinClient::new(url, "fixture").unwrap());
        *state.user_id.write().await = Some(USER.into());
        let mut events = state.events.subscribe();
        assert!(state.seerr.home_requests(&state).is_empty());
        assert!(state.seerr.home_requests(&state).is_empty());
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(3), async {
            while events.recv().await.unwrap().kind != "home.updated" {}
        })
        .await
        .unwrap();
        let mine = state.seerr.home_requests(&state);
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].requested_by_id, Some(7));
        let _config = state.config.write().await;
        state.reset_identity().await;
        assert!(state.seerr.cached_requests().is_none());
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn ttl_refresh_and_invalidation_fence() {
        let reads = Reads::<(), usize, 1, 300>::default();
        assert_eq!(reads.get((), false, async { Ok(1) }).await, Ok(1));
        assert_eq!(reads.get((), false, async { Ok(2) }).await, Ok(1));
        let (first, second) = tokio::join!(
            biased;
            reads.get((), true, async {
                tokio::task::yield_now().await;
                Ok(3)
            }),
            reads.get((), true, async { panic!("refresh stampede") })
        );
        assert_eq!((first, second), (Ok(3), Ok(3)));
        let late = reads
            .get((), true, async {
                reads.clear();
                assert_eq!(reads.get((), false, async { Ok(4) }).await, Ok(4));
                Ok(5)
            })
            .await;
        assert_eq!(late, Err(SeerrError::Conflict));
        assert_eq!(reads.get((), false, async { Ok(6) }).await, Ok(4));
    }

    #[tokio::test]
    async fn expiry_failures_and_capacity() {
        let reads = Reads::<i32, usize, 2, 0>::default();
        assert_eq!(reads.get(0, false, async { Ok(1) }).await, Ok(1));
        assert_eq!(reads.get(0, false, async { Ok(2) }).await, Ok(2));
        let failure = Err(SeerrError::Timeout);
        assert_eq!(reads.get(1, false, async { failure }).await, failure);
        assert_eq!(reads.get(1, false, async { Ok(3) }).await, Ok(3));
        assert_eq!(reads.get(2, false, async { Ok(4) }).await, Ok(4));
        assert_eq!(reads.0.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn late_jellyfin_lookup_cannot_restore_old_identity() {
        use axum::{Json, Router, routing::get};
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let cfg = runefin_core::Config {
            jellyfin_url: format!("http://{}", tcp.local_addr().unwrap()),
            jellyfin_user: "old".into(),
            jellyfin_api_key: Some("fixture".into()),
            ..Default::default()
        };
        let state = AppState::isolated(cfg, crate::db::Db::open_in_memory().unwrap(), dir.clone());
        let account = state.clone();
        let app = Router::new().route(
            "/Users",
            get(move || async move {
                let mut config = account.config.write().await;
                account.reset_identity().await;
                config.jellyfin_user = "new".into();
                Json(serde_json::json!([{"Name":"old","Id":"old-id"}]))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
        let result = tokio::time::timeout(Duration::from_secs(3), state.client_and_user())
            .await
            .unwrap();
        assert!(matches!(result, Err(e) if e.to_string() == "account changed"));
        assert!(state.jellyfin.read().await.is_none());
        assert!(state.user_id.read().await.is_none());
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn identity_reset_retires_cached_handles_and_resolved_clients() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut cfg = runefin_core::Config::default();
        cfg.ecosystem.seerr_url = Some("http://localhost:1".into());
        cfg.ecosystem.seerr_api_key = Some("mock-key".into());
        let state = AppState::isolated(cfg, crate::db::Db::open_in_memory().unwrap(), dir.clone());
        *state.jellyfin.write().await =
            Some(runefin_core::JellyfinClient::new("http://localhost:1", "mock").unwrap());
        *state.user_id.write().await = Some(uuid::Uuid::new_v4().to_string());
        let original = state.seerr.session(&state).await.unwrap();
        let again = state.seerr.session(&state).await.unwrap();
        assert!(Arc::ptr_eq(&original, &again));
        let _ = original.checked::<()>(Err(SeerrError::Unauthorized));
        let replaced = state.seerr.session(&state).await.unwrap();
        assert!(!Arc::ptr_eq(&original, &replaced));
        let _guard = state.config.write().await;
        state.reset_identity().await;
        assert!(!original.is_current());
        assert!(state.jellyfin.read().await.is_none());
        assert!(state.user_id.read().await.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
