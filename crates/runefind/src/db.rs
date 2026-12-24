use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use runefin_core::models::{
    DownloadJob, HomePayload, ItemDetailPayload, LibraryView, MediaItem, QueueEntry, TrackDecision,
};

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("open sqlite db at {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS libraries (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                collection_type TEXT NOT NULL,
                is_youtube INTEGER NOT NULL DEFAULT 0,
                item_count INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS items (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                original_title TEXT,
                item_type TEXT NOT NULL,
                library_id TEXT,
                library_name TEXT,
                is_youtube INTEGER NOT NULL DEFAULT 0,
                series_id TEXT,
                series_name TEXT,
                season_id TEXT,
                season_number INTEGER,
                episode_number INTEGER,
                production_year INTEGER,
                date_created TEXT,
                last_played_date TEXT,
                runtime_secs REAL NOT NULL DEFAULT 0,
                position_secs REAL NOT NULL DEFAULT 0,
                played INTEGER NOT NULL DEFAULT 0,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                people_text TEXT NOT NULL DEFAULT '',
                studios_text TEXT NOT NULL DEFAULT '',
                genres_text TEXT NOT NULL DEFAULT '',
                overview TEXT NOT NULL DEFAULT '',
                payload_json TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_items_type ON items(item_type);
            CREATE INDEX IF NOT EXISTS idx_items_library ON items(library_id, item_type);
            CREATE INDEX IF NOT EXISTS idx_items_series ON items(series_id, season_number, episode_number);
            CREATE INDEX IF NOT EXISTS idx_items_resume ON items(position_secs, last_played_date);
            CREATE INDEX IF NOT EXISTS idx_items_created ON items(date_created);

            CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
                id UNINDEXED,
                name,
                original_title,
                series_name,
                people_text,
                studios_text,
                genres_text,
                overview,
                tokenize = 'unicode61 remove_diacritics 2'
            );

            CREATE TABLE IF NOT EXISTS track_decisions (
                scope_key TEXT PRIMARY KEY,
                item_id TEXT NOT NULL,
                series_id TEXT,
                audio_index INTEGER,
                subtitle_index INTEGER,
                secondary_subtitle_index INTEGER,
                reason TEXT NOT NULL,
                source TEXT NOT NULL,
                confidence REAL NOT NULL,
                stream_signature TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS episode_sub_delay (
                item_id TEXT PRIMARY KEY,
                delay_secs REAL NOT NULL
            );

            CREATE TABLE IF NOT EXISTS library_speed (
                library_key TEXT PRIMARY KEY,
                speed REAL NOT NULL
            );

            CREATE TABLE IF NOT EXISTS queue (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                position INTEGER NOT NULL,
                item_id TEXT NOT NULL,
                added_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS downloads (
                item_id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                subtitle TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL,
                bytes_downloaded INTEGER NOT NULL DEFAULT 0,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                local_path TEXT,
                error TEXT,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pending_progress (
                item_id TEXT PRIMARY KEY,
                position_secs REAL NOT NULL,
                played INTEGER,
                updated_at TEXT NOT NULL
            );
            ",
        )?;
        Ok(())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Option<String> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key=?1", params![key], |r| {
                r.get(0)
            })
            .optional()
            .ok()
            .flatten()
    }

    pub fn replace_libraries(&mut self, libs: &[LibraryView]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM libraries", [])?;
        for (idx, l) in libs.iter().enumerate() {
            tx.execute(
                "INSERT INTO libraries(id, name, collection_type, is_youtube, item_count, sort_order) VALUES (?1,?2,?3,?4,?5,?6)",
                params![l.id, l.name, l.collection_type, i32::from(l.is_youtube), l.item_count, idx as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_libraries(&self) -> Result<Vec<LibraryView>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, collection_type, is_youtube,
                    COALESCE((SELECT COUNT(*) FROM items i WHERE i.library_id = libraries.id AND i.item_type IN ('Movie','Series')), item_count)
             FROM libraries ORDER BY sort_order ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(LibraryView {
                id: r.get(0)?,
                name: r.get(1)?,
                collection_type: r.get(2)?,
                is_youtube: r.get::<_, i32>(3)? != 0,
                item_count: r.get(4)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn upsert_items_batch(&mut self, items: &[MediaItem]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO items(
                    id, name, original_title, item_type, library_id, library_name, is_youtube,
                    series_id, series_name, season_id, season_number, episode_number, production_year,
                    date_created, last_played_date, runtime_secs, position_secs, played, is_favorite,
                    people_text, studios_text, genres_text, overview, payload_json
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24)
                ON CONFLICT(id) DO UPDATE SET
                    name=excluded.name,
                    original_title=excluded.original_title,
                    item_type=excluded.item_type,
                    library_id=excluded.library_id,
                    library_name=excluded.library_name,
                    is_youtube=excluded.is_youtube,
                    series_id=excluded.series_id,
                    series_name=excluded.series_name,
                    season_id=excluded.season_id,
                    season_number=excluded.season_number,
                    episode_number=excluded.episode_number,
                    production_year=excluded.production_year,
                    date_created=excluded.date_created,
                    last_played_date=excluded.last_played_date,
                    runtime_secs=excluded.runtime_secs,
                    position_secs=excluded.position_secs,
                    played=excluded.played,
                    is_favorite=excluded.is_favorite,
                    people_text=excluded.people_text,
                    studios_text=excluded.studios_text,
                    genres_text=excluded.genres_text,
                    overview=excluded.overview,
                    payload_json=excluded.payload_json",
            )?;
            let mut del_fts = tx.prepare("DELETE FROM items_fts WHERE id=?1")?;
            let mut ins_fts = tx.prepare(
                "INSERT INTO items_fts(id, name, original_title, series_name, people_text, studios_text, genres_text, overview)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            )?;

            for item in items {
                let people_text = item
                    .people
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let studios_text = item.studios.join(" ");
                let genres_text = item.genres.join(" ");
                let overview = item.overview.as_deref().unwrap_or("");
                let json = serde_json::to_string(item)?;

                upsert.execute(params![
                    item.id,
                    item.name,
                    item.original_title,
                    item.item_type,
                    item.library_id,
                    item.library_name,
                    i32::from(item.is_youtube),
                    item.series_id,
                    item.series_name,
                    item.season_id,
                    item.season_number,
                    item.episode_number,
                    item.production_year,
                    item.date_created,
                    item.last_played_date,
                    item.runtime_secs,
                    item.position_secs,
                    i32::from(item.played),
                    i32::from(item.is_favorite),
                    people_text,
                    studios_text,
                    genres_text,
                    overview,
                    json
                ])?;

                del_fts.execute(params![item.id])?;
                ins_fts.execute(params![
                    item.id,
                    item.name,
                    item.original_title.as_deref().unwrap_or(""),
                    item.series_name.as_deref().unwrap_or(""),
                    people_text,
                    studios_text,
                    genres_text,
                    overview
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_local_progress(
        &self,
        item_id: &str,
        position_secs: f64,
        played: Option<bool>,
    ) -> Result<()> {
        if let Some(mut item) = self.get_item(item_id)? {
            item.position_secs = position_secs;
            if let Some(p) = played {
                item.played = p;
                if p {
                    item.position_secs = 0.0;
                }
            }
            item.last_played_date = Some(chrono::Utc::now().to_rfc3339());
            let json = serde_json::to_string(&item)?;
            self.conn.execute(
                "UPDATE items SET position_secs=?1, played=?2, last_played_date=?3, payload_json=?4 WHERE id=?5",
                params![item.position_secs, i32::from(item.played), item.last_played_date, json, item_id],
            )?;
        }
        Ok(())
    }

    pub fn queue_pending_progress(
        &self,
        item_id: &str,
        position_secs: f64,
        played: Option<bool>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO pending_progress(item_id, position_secs, played, updated_at) VALUES (?1,?2,?3,?4)
             ON CONFLICT(item_id) DO UPDATE SET position_secs=excluded.position_secs, played=excluded.played, updated_at=excluded.updated_at",
            params![item_id, position_secs, played.map(i32::from), chrono::Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn take_pending_progress(&self) -> Result<Vec<(String, f64, Option<bool>)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT item_id, position_secs, played FROM pending_progress")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, Option<i32>>(2)?.map(|v| v != 0),
                ))
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(rows)
    }

    pub fn clear_pending_progress(&self, item_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM pending_progress WHERE item_id=?1",
            params![item_id],
        )?;
        Ok(())
    }

    fn hydrate_item(&self, payload_json: String) -> Option<MediaItem> {
        let mut item: MediaItem = serde_json::from_str(&payload_json).ok()?;
        if let Ok(Some((status, path))) = self
            .conn
            .query_row(
                "SELECT status, local_path FROM downloads WHERE item_id=?1",
                params![item.id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()
        {
            item.offline_status = Some(status);
            item.offline_path = path;
        }
        Some(item)
    }

    pub fn get_item(&self, item_id: &str) -> Result<Option<MediaItem>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT payload_json FROM items WHERE id=?1",
                params![item_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw.and_then(|s| self.hydrate_item(s)))
    }

    pub fn continue_watching(&self, limit: usize) -> Result<Vec<MediaItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT payload_json FROM items
             WHERE item_type IN ('Movie','Episode','Video') AND position_secs > 10.0 AND played = 0
             ORDER BY COALESCE(last_played_date, '') DESC, position_secs DESC
             LIMIT ?1",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![limit as i64], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        Ok(rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .collect())
    }

    pub fn next_up(&self, limit: usize) -> Result<Vec<MediaItem>> {
        // For each series with at least one played or in-progress episode, find the next unplayed episode.
        let mut stmt = self.conn.prepare(
            "SELECT e.payload_json FROM items e
             WHERE e.item_type = 'Episode' AND e.played = 0 AND e.position_secs <= 10.0
               AND e.series_id IS NOT NULL
               AND EXISTS (
                   SELECT 1 FROM items p
                   WHERE p.series_id = e.series_id AND p.item_type = 'Episode' AND (p.played = 1 OR p.position_secs > 10.0)
               )
               AND e.id = (
                   SELECT e2.id FROM items e2
                   WHERE e2.series_id = e.series_id AND e2.item_type = 'Episode' AND e2.played = 0
                   ORDER BY COALESCE(e2.season_number, 1) ASC, COALESCE(e2.episode_number, 0) ASC
                   LIMIT 1
               )
             ORDER BY (
                 SELECT MAX(COALESCE(p2.last_played_date, '')) FROM items p2
                 WHERE p2.series_id = e.series_id AND p2.item_type = 'Episode'
             ) DESC
             LIMIT ?1",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![limit as i64], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        Ok(rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .collect())
    }

    pub fn recently_added(&self, limit: usize) -> Result<Vec<MediaItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT payload_json FROM items
             WHERE item_type IN ('Movie','Series')
             ORDER BY COALESCE(date_created, '') DESC, name ASC
             LIMIT ?1",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![limit as i64], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        Ok(rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .collect())
    }

    pub fn home_payload(&self, offline_mode: bool) -> Result<HomePayload> {
        let continue_watching = self.continue_watching(16)?;
        let next_up = self.next_up(16)?;
        let recently_added = self.recently_added(20)?;
        let hero = continue_watching
            .first()
            .cloned()
            .or_else(|| next_up.first().cloned())
            .or_else(|| recently_added.first().cloned());
        let queue = self.list_queue()?;
        let libraries = self.list_libraries()?;
        let last_sync_epoch_ms = self
            .get_meta("last_sync_epoch_ms")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        Ok(HomePayload {
            hero,
            continue_watching,
            next_up,
            recently_added,
            queue,
            libraries,
            last_sync_epoch_ms,
            offline_mode,
        })
    }

    pub fn library_items(
        &self,
        library_id: &str,
        unwatched_only: bool,
        sort: &str,
        filter: Option<&str>,
    ) -> Result<Vec<MediaItem>> {
        // For YouTube library, return episodes/videos directly sorted newest first; otherwise Movies & Series.
        let is_yt: bool = self
            .conn
            .query_row(
                "SELECT is_youtube FROM libraries WHERE id=?1",
                params![library_id],
                |r| r.get::<_, i32>(0),
            )
            .optional()?
            .unwrap_or(0)
            != 0;

        let order = match sort {
            "recent" | "date" => "COALESCE(date_created, '') DESC, name ASC",
            "year" => "COALESCE(production_year, 0) DESC, name ASC",
            "runtime" => "runtime_secs ASC, name ASC",
            _ => "name COLLATE NOCASE ASC",
        };
        let type_clause = if is_yt {
            "item_type IN ('Episode','Video')"
        } else {
            "item_type IN ('Movie','Series')"
        };
        let unwatched_clause = if unwatched_only {
            " AND played = 0"
        } else {
            ""
        };
        let sql = format!(
            "SELECT payload_json FROM items WHERE library_id=?1 AND {type_clause}{unwatched_clause} ORDER BY {order}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows: Vec<String> = stmt
            .query_map(params![library_id], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        let mut items: Vec<MediaItem> = rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .collect();

        if let Some(q) = filter.map(str::trim).filter(|s| !s.is_empty()) {
            let low = q.to_ascii_lowercase();
            items.retain(|it| {
                it.name.to_ascii_lowercase().contains(&low)
                    || it
                        .original_title
                        .as_deref()
                        .is_some_and(|t| t.to_ascii_lowercase().contains(&low))
                    || it
                        .genres
                        .iter()
                        .any(|g| g.to_ascii_lowercase().contains(&low))
                    || it
                        .studios
                        .iter()
                        .any(|s| s.to_ascii_lowercase().contains(&low))
            });
        }
        Ok(items)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MediaItem>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.recently_added(limit);
        }
        let fts_query = trimmed
            .split_whitespace()
            .map(|tok| {
                let clean: String = tok
                    .chars()
                    .filter(|c| c.is_alphanumeric() || *c == '\'' || *c == '-')
                    .collect();
                if clean.is_empty() {
                    String::new()
                } else {
                    format!("\"{clean}\"*")
                }
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        if fts_query.is_empty() {
            return Ok(Vec::new());
        }

        let mut stmt = self.conn.prepare(
            "SELECT i.payload_json FROM items_fts f
             JOIN items i ON i.id = f.id
             WHERE items_fts MATCH ?1 AND i.item_type IN ('Movie','Series','Episode','Video')
             ORDER BY
               CASE i.item_type WHEN 'Movie' THEN 0 WHEN 'Series' THEN 0 ELSE 1 END,
               bm25(items_fts) ASC
             LIMIT ?2",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![fts_query, limit as i64], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        Ok(rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .collect())
    }

    pub fn item_detail(&self, item_id: &str) -> Result<Option<ItemDetailPayload>> {
        let Some(item) = self.get_item(item_id)? else {
            return Ok(None);
        };
        let series_id = if item.item_type == "Series" {
            Some(item.id.as_str())
        } else {
            item.series_id.as_deref()
        };

        let mut seasons = Vec::new();
        let mut episodes = Vec::new();
        if let Some(sid) = series_id {
            let mut s_stmt = self.conn.prepare(
                "SELECT payload_json FROM items WHERE series_id=?1 AND item_type='Season' ORDER BY COALESCE(episode_number, season_number, 0) ASC",
            )?;
            let s_rows: Vec<String> = s_stmt
                .query_map(params![sid], |r| r.get(0))?
                .filter_map(Result::ok)
                .collect();
            seasons = s_rows
                .into_iter()
                .filter_map(|s| self.hydrate_item(s))
                .collect();

            let mut e_stmt = self.conn.prepare(
                "SELECT payload_json FROM items WHERE series_id=?1 AND item_type='Episode' ORDER BY COALESCE(season_number, 1) ASC, COALESCE(episode_number, 0) ASC",
            )?;
            let e_rows: Vec<String> = e_stmt
                .query_map(params![sid], |r| r.get(0))?
                .filter_map(Result::ok)
                .collect();
            episodes = e_rows
                .into_iter()
                .filter_map(|s| self.hydrate_item(s))
                .collect();
        }

        let next_episode = if item.item_type == "Series" {
            episodes
                .iter()
                .find(|e| e.position_secs > 10.0 && !e.played)
                .or_else(|| episodes.iter().find(|e| !e.played))
                .or_else(|| episodes.first())
                .cloned()
        } else if item.item_type == "Episode" {
            episodes
                .iter()
                .position(|e| e.id == item.id)
                .and_then(|idx| episodes.get(idx + 1))
                .cloned()
        } else {
            None
        };

        let target_for_decision = if item.item_type == "Series" {
            next_episode.as_ref().unwrap_or(&item)
        } else {
            &item
        };
        let track_decision = self.get_track_decision(
            &target_for_decision.id,
            target_for_decision.series_id.as_deref(),
        )?;

        // Similar items by shared genre/studio (local instant query).
        let similar = self.find_similar(&item, 8)?;

        Ok(Some(ItemDetailPayload {
            item,
            seasons,
            episodes,
            next_episode,
            track_decision,
            similar,
        }))
    }

    fn find_similar(&self, item: &MediaItem, limit: usize) -> Result<Vec<MediaItem>> {
        let Some(genre) = item.genres.first() else {
            return Ok(Vec::new());
        };
        let pattern = format!("%{genre}%");
        let mut stmt = self.conn.prepare(
            "SELECT payload_json FROM items
             WHERE id != ?1 AND item_type IN ('Movie','Series') AND genres_text LIKE ?2
             ORDER BY COALESCE(production_year, 0) DESC
             LIMIT ?3",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![item.id, pattern, limit as i64], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        Ok(rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .collect())
    }

    pub fn items_by_person(&self, name: &str) -> Result<Vec<MediaItem>> {
        let pattern = format!("%{}%", name.trim());
        let mut stmt = self.conn.prepare(
            "SELECT payload_json FROM items
             WHERE item_type IN ('Movie','Series') AND people_text LIKE ?1
             ORDER BY COALESCE(production_year, 0) DESC, name ASC",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![pattern], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        Ok(rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .collect())
    }

    pub fn items_by_studio(&self, studio: &str) -> Result<Vec<MediaItem>> {
        let pattern = format!("%{}%", studio.trim());
        let mut stmt = self.conn.prepare(
            "SELECT payload_json FROM items
             WHERE item_type IN ('Movie','Series') AND studios_text LIKE ?1
             ORDER BY COALESCE(production_year, 0) DESC, name ASC",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![pattern], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        Ok(rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .collect())
    }

    pub fn room_night_filter(
        &self,
        max_runtime_mins: Option<f64>,
        exclude_anime: bool,
        exclude_played_ids: &[String],
        movies_only: bool,
    ) -> Result<Vec<MediaItem>> {
        let type_clause = if movies_only {
            "item_type = 'Movie'"
        } else {
            "item_type IN ('Movie','Series')"
        };
        let sql = format!(
            "SELECT payload_json FROM items WHERE {type_clause} ORDER BY COALESCE(production_year, 0) DESC, name ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        let excluded: std::collections::HashSet<&str> =
            exclude_played_ids.iter().map(String::as_str).collect();

        Ok(rows
            .into_iter()
            .filter_map(|s| self.hydrate_item(s))
            .filter(|it| {
                if it.played || excluded.contains(it.id.as_str()) {
                    return false;
                }
                if let Some(max_m) = max_runtime_mins
                    && it.runtime_secs > 0.0
                    && it.runtime_secs > max_m * 60.0
                {
                    return false;
                }
                if exclude_anime
                    && it.genres.iter().any(|g| {
                        g.eq_ignore_ascii_case("anime") || g.eq_ignore_ascii_case("animation")
                    })
                {
                    return false;
                }
                true
            })
            .collect())
    }

    // ---- Track Decisions & Preferences ----

    pub fn get_track_decision(
        &self,
        item_id: &str,
        series_id: Option<&str>,
    ) -> Result<Option<TrackDecision>> {
        // Check item-level override first, then series-level decision.
        for scope in [
            Some(format!("item:{item_id}")),
            series_id.map(|s| format!("series:{s}")),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(d) = self
                .conn
                .query_row(
                    "SELECT item_id, series_id, audio_index, subtitle_index, secondary_subtitle_index, reason, source, confidence, stream_signature
                     FROM track_decisions WHERE scope_key=?1",
                    params![scope],
                    |r| {
                        Ok(TrackDecision {
                            item_id: r.get(0)?,
                            series_id: r.get(1)?,
                            audio_index: r.get(2)?,
                            subtitle_index: r.get(3)?,
                            secondary_subtitle_index: r.get(4)?,
                            reason: r.get(5)?,
                            source: r.get(6)?,
                            confidence: r.get(7)?,
                            stream_signature: r.get(8)?,
                        })
                    },
                )
                .optional()?
            {
                return Ok(Some(d));
            }
        }
        Ok(None)
    }

    pub fn save_track_decision(&self, d: &TrackDecision, series_wide: bool) -> Result<()> {
        let scope = if series_wide {
            if let Some(ref sid) = d.series_id {
                format!("series:{sid}")
            } else {
                format!("item:{}", d.item_id)
            }
        } else {
            format!("item:{}", d.item_id)
        };
        self.conn.execute(
            "INSERT INTO track_decisions(
                scope_key, item_id, series_id, audio_index, subtitle_index, secondary_subtitle_index,
                reason, source, confidence, stream_signature, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(scope_key) DO UPDATE SET
                audio_index=excluded.audio_index,
                subtitle_index=excluded.subtitle_index,
                secondary_subtitle_index=excluded.secondary_subtitle_index,
                reason=excluded.reason,
                source=excluded.source,
                confidence=excluded.confidence,
                stream_signature=excluded.stream_signature,
                updated_at=excluded.updated_at",
            params![
                scope,
                d.item_id,
                d.series_id,
                d.audio_index,
                d.subtitle_index,
                d.secondary_subtitle_index,
                d.reason,
                d.source,
                d.confidence,
                d.stream_signature,
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn set_sub_delay(&self, item_id: &str, delay_secs: f64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO episode_sub_delay(item_id, delay_secs) VALUES (?1,?2)
             ON CONFLICT(item_id) DO UPDATE SET delay_secs=excluded.delay_secs",
            params![item_id, delay_secs],
        )?;
        Ok(())
    }

    pub fn get_sub_delay(&self, item_id: &str) -> f64 {
        self.conn
            .query_row(
                "SELECT delay_secs FROM episode_sub_delay WHERE item_id=?1",
                params![item_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0.0)
    }

    pub fn set_library_speed(&self, library_key: &str, speed: f64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO library_speed(library_key, speed) VALUES (?1,?2)
             ON CONFLICT(library_key) DO UPDATE SET speed=excluded.speed",
            params![library_key, speed],
        )?;
        Ok(())
    }

    pub fn get_library_speed(&self, library_key: &str) -> f64 {
        self.conn
            .query_row(
                "SELECT speed FROM library_speed WHERE library_key=?1",
                params![library_key],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(1.0)
    }

    // ---- Cross-Library Queue ----

    pub fn list_queue(&self) -> Result<Vec<QueueEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT q.id, q.position, q.item_id, q.added_at,
                    COALESCE(i.name, q.item_id),
                    COALESCE(i.series_name, i.library_name, ''),
                    COALESCE(i.item_type, 'Video'),
                    COALESCE(i.runtime_secs, 0.0)
             FROM queue q
             LEFT JOIN items i ON i.id = q.item_id
             ORDER BY q.position ASC, q.id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(QueueEntry {
                    id: r.get(0)?,
                    position: r.get(1)?,
                    item_id: r.get(2)?,
                    added_at: r.get(3)?,
                    title: r.get(4)?,
                    subtitle: r.get(5)?,
                    item_type: r.get(6)?,
                    runtime_secs: r.get(7)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(rows)
    }

    pub fn enqueue(&self, item_id: &str) -> Result<QueueEntry> {
        let next_pos: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(position), 0) + 1 FROM queue",
            [],
            |r| r.get(0),
        )?;
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO queue(position, item_id, added_at) VALUES (?1,?2,?3)",
            params![next_pos, item_id, now],
        )?;
        let id = self.conn.last_insert_rowid();
        let item = self.get_item(item_id)?;
        Ok(QueueEntry {
            id,
            position: next_pos,
            item_id: item_id.to_string(),
            title: item
                .as_ref()
                .map(|i| i.name.clone())
                .unwrap_or_else(|| item_id.to_string()),
            subtitle: item
                .as_ref()
                .and_then(|i| i.series_name.clone().or_else(|| i.library_name.clone()))
                .unwrap_or_default(),
            item_type: item
                .as_ref()
                .map(|i| i.item_type.clone())
                .unwrap_or_else(|| "Video".into()),
            runtime_secs: item.as_ref().map(|i| i.runtime_secs).unwrap_or(0.0),
            added_at: now,
        })
    }

    pub fn remove_queue_entry(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM queue WHERE id=?1", params![id])?;
        Ok(())
    }

    pub fn pop_queue(&self) -> Result<Option<QueueEntry>> {
        let list = self.list_queue()?;
        let Some(first) = list.into_iter().next() else {
            return Ok(None);
        };
        self.remove_queue_entry(first.id)?;
        Ok(Some(first))
    }

    pub fn clear_queue(&self) -> Result<()> {
        self.conn.execute("DELETE FROM queue", [])?;
        Ok(())
    }

    // ---- Offline Downloads ----

    pub fn upsert_download(&self, job: &DownloadJob) -> Result<()> {
        self.conn.execute(
            "INSERT INTO downloads(item_id, title, subtitle, status, bytes_downloaded, total_bytes, local_path, error, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(item_id) DO UPDATE SET
                title=excluded.title,
                subtitle=excluded.subtitle,
                status=excluded.status,
                bytes_downloaded=excluded.bytes_downloaded,
                total_bytes=excluded.total_bytes,
                local_path=excluded.local_path,
                error=excluded.error,
                updated_at=excluded.updated_at",
            params![
                job.item_id,
                job.title,
                job.subtitle,
                job.status,
                job.bytes_downloaded as i64,
                job.total_bytes as i64,
                job.local_path,
                job.error,
                job.updated_at
            ],
        )?;
        Ok(())
    }

    pub fn list_downloads(&self) -> Result<Vec<DownloadJob>> {
        let mut stmt = self.conn.prepare(
            "SELECT item_id, title, subtitle, status, bytes_downloaded, total_bytes, local_path, error, updated_at
             FROM downloads ORDER BY updated_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(DownloadJob {
                    item_id: r.get(0)?,
                    title: r.get(1)?,
                    subtitle: r.get(2)?,
                    status: r.get(3)?,
                    bytes_downloaded: r.get::<_, i64>(4)?.max(0) as u64,
                    total_bytes: r.get::<_, i64>(5)?.max(0) as u64,
                    local_path: r.get(6)?,
                    error: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(rows)
    }

    pub fn get_download(&self, item_id: &str) -> Result<Option<DownloadJob>> {
        self.conn
            .query_row(
                "SELECT item_id, title, subtitle, status, bytes_downloaded, total_bytes, local_path, error, updated_at
                 FROM downloads WHERE item_id=?1",
                params![item_id],
                |r| {
                    Ok(DownloadJob {
                        item_id: r.get(0)?,
                        title: r.get(1)?,
                        subtitle: r.get(2)?,
                        status: r.get(3)?,
                        bytes_downloaded: r.get::<_, i64>(4)?.max(0) as u64,
                        total_bytes: r.get::<_, i64>(5)?.max(0) as u64,
                        local_path: r.get(6)?,
                        error: r.get(7)?,
                        updated_at: r.get(8)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn delete_download(&self, item_id: &str) -> Result<Option<String>> {
        let path: Option<String> = self
            .conn
            .query_row(
                "SELECT local_path FROM downloads WHERE item_id=?1",
                params![item_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        self.conn
            .execute("DELETE FROM downloads WHERE item_id=?1", params![item_id])?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runefin_core::models::PersonCredit;

    #[test]
    fn fts5_search_and_queue_and_series_decision_roundtrip() {
        let mut db = Db::open_in_memory().unwrap();
        let m1 = MediaItem {
            id: "m1".into(),
            name: "Blade Runner 2049".into(),
            item_type: "Movie".into(),
            production_year: Some(2017),
            runtime_secs: 9840.0,
            studios: vec!["Alcon Entertainment".into()],
            genres: vec!["Sci-Fi".into()],
            people: vec![PersonCredit {
                id: "p1".into(),
                name: "Denis Villeneuve".into(),
                role: None,
                kind: "Director".into(),
            }],
            ..Default::default()
        };
        let ep1 = MediaItem {
            id: "e1".into(),
            name: "Angel Attack".into(),
            item_type: "Episode".into(),
            series_id: Some("s1".into()),
            series_name: Some("Neon Genesis Evangelion".into()),
            season_number: Some(1),
            episode_number: Some(1),
            runtime_secs: 1400.0,
            position_secs: 320.0,
            ..Default::default()
        };
        db.upsert_items_batch(&[m1, ep1]).unwrap();

        let hits = db.search("villeneuve", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "m1");

        let by_dir = db.items_by_person("Denis Villeneuve").unwrap();
        assert_eq!(by_dir.len(), 1);

        let q1 = db.enqueue("m1").unwrap();
        let _q2 = db.enqueue("e1").unwrap();
        assert_eq!(db.list_queue().unwrap().len(), 2);
        let popped = db.pop_queue().unwrap().unwrap();
        assert_eq!(popped.id, q1.id);
        assert_eq!(db.list_queue().unwrap().len(), 1);

        let dec = TrackDecision {
            item_id: "e1".into(),
            series_id: Some("s1".into()),
            audio_index: Some(2),
            subtitle_index: Some(5),
            secondary_subtitle_index: None,
            reason: "user override".into(),
            source: "user_override".into(),
            confidence: 1.0,
            stream_signature: "sig".into(),
        };
        db.save_track_decision(&dec, true).unwrap();
        // Episode 2 in same series inherits series-wide decision!
        let inherited = db.get_track_decision("e2", Some("s1")).unwrap().unwrap();
        assert_eq!(inherited.audio_index, Some(2));
        assert_eq!(inherited.subtitle_index, Some(5));
    }
}
