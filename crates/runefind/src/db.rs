use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Params, Row, params};

use runefin_core::decider::decision_signature;
use runefin_core::models::{
    DownloadJob, HomePayload, ItemDetailPayload, LibraryView, MediaItem, QueueEntry,
    SeerrRequestItem, TrackDecision, inferred_episode_number, sort_episodes,
};
use runefin_core::sanitize_url_secrets;

/// Columns read by [`decode_item`]. Queries alias `items` as `i` and `downloads` as `d`.
const ITEM_COLUMNS: &str = "i.id, i.payload_json, d.status, d.local_path";
const ITEM_SELECT: &str = "SELECT i.id, i.payload_json, d.status, d.local_path
     FROM items i LEFT JOIN downloads d ON d.item_id = i.id";

/// Columns read by [`decode_brief`]: what ordering needs, without parsing whole payloads. The
/// path only matters to infer a missing episode number.
const BRIEF_COLUMNS: &str = "i.id, i.name, i.original_title, i.item_type, i.series_id,
     i.series_name, i.season_number, i.episode_number, i.position_secs,
     CASE WHEN i.item_type = 'Episode' AND i.episode_number IS NULL AND json_valid(i.payload_json)
          THEN json_extract(i.payload_json, '$.path') END";

fn decode_brief(row: &Row<'_>) -> rusqlite::Result<MediaItem> {
    Ok(MediaItem {
        id: row.get(0)?,
        name: row.get(1)?,
        original_title: row.get(2)?,
        item_type: row.get(3)?,
        series_id: row.get(4)?,
        series_name: row.get(5)?,
        season_number: row.get(6)?,
        episode_number: row.get(7)?,
        position_secs: row.get(8)?,
        path: row.get(9)?,
        ..Default::default()
    })
}

/// Fills in episode numbers Jellyfin lacks. For responses only: the catalog keeps Jellyfin's data.
fn expose_numbers(items: &mut [MediaItem]) {
    for item in items {
        item.episode_number = inferred_episode_number(item);
        if let Some((season, _)) = runefin_core::episodes::display_season_episode(item) {
            item.season_number = Some(season);
        }
    }
}

/// Lowercase words, so punctuation does not decide whether a title matches.
fn title_words(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Search rank of a hit, best first. Films and series never share a tier with episodes.
fn search_tier(item: &MediaItem, query: &str) -> u8 {
    let titles = [Some(&item.name), item.original_title.as_ref()]
        .map(|t| t.map(|t| title_words(t)).unwrap_or_default());
    let exact = titles.iter().any(|t| t == query);
    let prefix = titles.iter().any(|t| t.starts_with(query));
    let has_words = |t: &str| format!(" {t}").contains(&format!(" {query}"));
    let words = titles.iter().any(|t| has_words(t));
    if matches!(item.item_type.as_str(), "Movie" | "Series") {
        match () {
            () if exact => 0,
            () if prefix => 1,
            () if words => 3,
            () => 5,
        }
    } else {
        let series = item.series_name.as_deref().map(title_words);
        match () {
            () if exact => 2,
            () if words || series.is_some_and(|t| has_words(&t)) => 4,
            () => 6,
        }
    }
}

/// Decodes a catalog row. The download columns are the only source of offline state, so
/// whatever the stored payload says is overwritten. Corrupt payloads are logged and skipped.
fn decode_item(row: &Row<'_>) -> rusqlite::Result<Option<MediaItem>> {
    let mut item: MediaItem = match serde_json::from_str(row.get_ref(1)?.as_str()?) {
        Ok(item) => item,
        Err(e) => {
            let id: String = row.get(0)?;
            tracing::warn!(item_id = %id, line = e.line(), column = e.column(), "skipping corrupt catalog payload");
            return Ok(None);
        }
    };
    item.offline_status = row.get(2)?;
    item.offline_path = match item.offline_status.as_deref() {
        Some("completed") => row.get(3)?,
        _ => None,
    };
    Ok(Some(item))
}

/// Serializes an item for `payload_json` without its download overlay.
fn catalog_json(item: &MediaItem) -> Result<String> {
    let item = if item.offline_status.is_some() || item.offline_path.is_some() {
        let mut clean = item.clone();
        clean.offline_status = None;
        clean.offline_path = None;
        Cow::Owned(clean)
    } else {
        Cow::Borrowed(item)
    };
    Ok(serde_json::to_string(item.as_ref())?)
}

/// Progress reported to Jellyfin but not yet acknowledged, with the timestamp that identifies
/// the queued write.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingProgress {
    pub item_id: String,
    pub position_secs: f64,
    pub played: Option<bool>,
    pub updated_at: String,
}

/// A local Movie or Series matching one exact `(media_type, tmdb_id)` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTmdbMatch {
    pub media_type: String,
    pub tmdb_id: i64,
    pub item_id: String,
    pub name: String,
    pub production_year: Option<i32>,
}

/// A Jellyfin TMDB ID is a trimmed, positive decimal integer. Anything else is malformed.
fn normalize_tmdb_id(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id = trimmed.parse::<i64>().ok()?;
    (id > 0).then_some(id)
}

/// Case-insensitive `Tmdb` entries must all agree on one valid ID. A missing, malformed or
/// conflicting set yields no mapping.
fn tmdb_id_from_providers<'a>(
    entries: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> Option<i64> {
    let mut found: Option<i64> = None;
    for (key, value) in entries {
        if !key.eq_ignore_ascii_case("tmdb") {
            continue;
        }
        let id = normalize_tmdb_id(value?)?;
        if found.is_some_and(|previous| previous != id) {
            return None;
        }
        found = Some(id);
    }
    found
}

fn tmdb_id_from_map(provider_ids: &HashMap<String, String>) -> Option<i64> {
    tmdb_id_from_providers(
        provider_ids
            .iter()
            .map(|(key, value)| (key.as_str(), Some(value.as_str()))),
    )
}

fn tmdb_id_from_json_map(provider_ids: &serde_json::Map<String, serde_json::Value>) -> Option<i64> {
    tmdb_id_from_providers(
        provider_ids
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str())),
    )
}

/// Only Movies and Series carry catalog identity. Episodes never inherit their series'.
fn qualifying_tmdb_type(item_type: &str) -> Option<&'static str> {
    match item_type {
        "Movie" => Some("Movie"),
        "Series" => Some("Series"),
        _ => None,
    }
}

fn tmdb_mapping_for_item(item: &MediaItem) -> Option<(&'static str, i64)> {
    let item_type = qualifying_tmdb_type(&item.item_type)?;
    tmdb_id_from_map(&item.provider_ids).map(|tmdb_id| (item_type, tmdb_id))
}

fn media_item_type(media_type: &str) -> Option<&'static str> {
    match media_type {
        "movie" => Some("Movie"),
        "tv" => Some("Series"),
        _ => None,
    }
}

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
        conn.pragma_update(None, "foreign_keys", "ON")?;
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

            CREATE TABLE IF NOT EXISTS item_tmdb (
                item_id TEXT PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
                item_type TEXT NOT NULL,
                tmdb_id INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_item_tmdb_lookup ON item_tmdb(item_type, tmdb_id, item_id);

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
        self.conn.set_prepared_statement_cache_capacity(64);
        self.scrub_legacy_credentials()?;
        self.backfill_item_tmdb()?;
        self.align_fts()?;
        Ok(())
    }

    /// One-time rebuild of the exact TMDB identity table from legacy payloads. The rows and
    /// completion marker commit together, so an aborted pass is retried on the next open.
    fn backfill_item_tmdb(&self) -> Result<()> {
        if self.get_meta("item_tmdb_backfilled").is_some() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM item_tmdb", [])?;
        {
            let mut select = tx.prepare(
                "SELECT id, item_type, payload_json FROM items
                 WHERE item_type IN ('Movie', 'Series')",
            )?;
            let mut upsert = tx.prepare_cached(
                "INSERT INTO item_tmdb(item_id, item_type, tmdb_id) VALUES (?1, ?2, ?3)
                 ON CONFLICT(item_id) DO UPDATE SET
                     item_type = excluded.item_type,
                     tmdb_id = excluded.tmdb_id",
            )?;
            let mut rows = select.query([])?;
            while let Some(row) = rows.next()? {
                let Ok(id) = row.get::<_, String>(0) else {
                    continue;
                };
                let Ok(item_type) = row.get::<_, String>(1) else {
                    continue;
                };
                let Some(item_type) = qualifying_tmdb_type(&item_type) else {
                    continue;
                };
                let Ok(payload) = row.get::<_, String>(2) else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&payload) else {
                    continue;
                };
                let Some(providers) = value
                    .get("provider_ids")
                    .and_then(serde_json::Value::as_object)
                else {
                    continue;
                };
                let Some(tmdb_id) = tmdb_id_from_json_map(providers) else {
                    continue;
                };
                upsert.execute(params![id, item_type, tmdb_id])?;
            }
        }
        tx.execute(
            "INSERT INTO meta(key, value) VALUES ('item_tmdb_backfilled', '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Older builds stored authenticated URLs in download errors and stream metadata.
    fn scrub_legacy_credentials(&self) -> Result<()> {
        let dirty: Vec<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT item_id, error FROM downloads WHERE error IS NOT NULL")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut dirty = Vec::new();
            for row in rows {
                let (id, error) = row?;
                let clean = sanitize_url_secrets(&error);
                if clean != error {
                    dirty.push((id, clean));
                }
            }
            dirty
        };
        let legacy = self.get_meta("delivery_url_removed").is_none();
        if dirty.is_empty() && !legacy {
            return Ok(());
        }

        // Zero the freed bytes so the old text does not linger in the file.
        let prior: i64 = self
            .conn
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))?;
        self.conn.pragma_update(None, "secure_delete", "ON")?;
        let tx = self.conn.unchecked_transaction()?;
        if legacy {
            let mut query = tx.prepare(
                r#"SELECT id, payload_json FROM items WHERE instr(payload_json, '"delivery_url"') > 0"#,
            )?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let Ok(mut payload) =
                    serde_json::from_str::<serde_json::Value>(row.get_ref(1)?.as_str()?)
                else {
                    continue;
                };
                if let Some(streams) = payload["streams"].as_array_mut() {
                    for stream in streams
                        .iter_mut()
                        .filter_map(serde_json::Value::as_object_mut)
                    {
                        stream.remove("delivery_url");
                    }
                    tx.execute(
                        "UPDATE items SET payload_json=?1 WHERE id=?2",
                        params![payload.to_string(), row.get_ref(0)?.as_str()?],
                    )?;
                }
            }
            self.set_meta("delivery_url_removed", "1")?;
        }
        for (id, clean) in &dirty {
            tx.execute(
                "UPDATE downloads SET error=?1 WHERE item_id=?2",
                params![clean, id],
            )?;
        }
        tx.commit()?;
        self.conn.pragma_update(None, "secure_delete", prior)?;
        // Best effort: another reader can keep the old WAL frames alive.
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    /// Search rows share the rowid of their `items` row, which lets writes and joins avoid
    /// scanning the unindexed `items_fts.id`. Older databases and `VACUUM` (which may renumber
    /// `items`) break that, so check on open and rebuild when needed.
    fn align_fts(&self) -> Result<()> {
        let aligned: bool = self.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM items) = (SELECT COUNT(*) FROM items_fts)
                AND NOT EXISTS (
                    SELECT 1 FROM items i LEFT JOIN items_fts f ON f.rowid = i.rowid
                    WHERE f.id IS NOT i.id
                )",
            [],
            |r| r.get(0),
        )?;
        if aligned {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(
            "DELETE FROM items_fts;
             INSERT INTO items_fts(rowid, id, name, original_title, series_name, people_text, studios_text, genres_text, overview)
             SELECT rowid, id, name, COALESCE(original_title, ''), COALESCE(series_name, ''),
                    people_text, studios_text, genres_text, overview
             FROM items;",
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Runs a query selecting [`ITEM_COLUMNS`].
    fn query_items(&self, sql: &str, params: impl Params) -> Result<Vec<MediaItem>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            items.extend(decode_item(row)?);
        }
        Ok(items)
    }

    /// Runs a query selecting [`BRIEF_COLUMNS`].
    fn query_briefs(&self, sql: &str, params: impl Params) -> Result<Vec<MediaItem>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let rows = stmt.query_map(params, decode_brief)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Full items in the order given, with episode numbers exposed.
    fn load_in_order(&self, ids: &[&str]) -> Result<Vec<MediaItem>> {
        let sql = format!(
            "SELECT {ITEM_COLUMNS}
             FROM json_each(?1) batch CROSS JOIN items i ON i.id = batch.value
             LEFT JOIN downloads d ON d.item_id = i.id
             ORDER BY batch.key"
        );
        let mut items = self.query_items(&sql, params![serde_json::to_string(ids)?])?;
        expose_numbers(&mut items);
        Ok(items)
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
            // No row: new item. False: an indexed field changed.
            let mut fts_current = tx.prepare_cached(
                "SELECT name = ?2 AND COALESCE(original_title, '') = ?3
                    AND COALESCE(series_name, '') = ?4 AND people_text = ?5
                    AND studios_text = ?6 AND genres_text = ?7 AND overview = ?8
                 FROM items WHERE id = ?1",
            )?;
            let mut upsert = tx.prepare_cached(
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
                    payload_json=excluded.payload_json
                RETURNING rowid",
            )?;
            let mut write_fts = tx.prepare_cached(
                "INSERT OR REPLACE INTO items_fts(rowid, id, name, original_title, series_name, people_text, studios_text, genres_text, overview)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            )?;
            let mut tmdb_upsert = tx.prepare_cached(
                "INSERT INTO item_tmdb(item_id, item_type, tmdb_id) VALUES (?1, ?2, ?3)
                 ON CONFLICT(item_id) DO UPDATE SET
                     item_type = excluded.item_type,
                     tmdb_id = excluded.tmdb_id
                 WHERE item_type != excluded.item_type OR tmdb_id != excluded.tmdb_id",
            )?;
            let mut tmdb_delete = tx.prepare_cached("DELETE FROM item_tmdb WHERE item_id = ?1")?;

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
                let original_title = item.original_title.as_deref().unwrap_or("");
                let series_name = item.series_name.as_deref().unwrap_or("");
                let json = catalog_json(item)?;

                let search_unchanged = fts_current
                    .query_row(
                        params![
                            item.id,
                            item.name,
                            original_title,
                            series_name,
                            people_text,
                            studios_text,
                            genres_text,
                            overview
                        ],
                        |r| r.get::<_, bool>(0),
                    )
                    .optional()?
                    .unwrap_or(false);

                let params = params![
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
                ];
                let rowid: i64 = upsert.query_row(params, |r| r.get(0))?;

                if !search_unchanged {
                    write_fts.execute(params![
                        rowid,
                        item.id,
                        item.name,
                        original_title,
                        series_name,
                        people_text,
                        studios_text,
                        genres_text,
                        overview
                    ])?;
                }

                if let Some((kind, id)) = tmdb_mapping_for_item(item) {
                    tmdb_upsert.execute(params![item.id, kind, id])?;
                } else {
                    tmdb_delete.execute([item.id.as_str()])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Exact typed local matches for each `(media_type, tmdb_id)` pair. Media type is
    /// `movie` or `tv`; invalid inputs and non-positive IDs produce no rows. Distinct pairs
    /// are resolved in one indexed `json_each` batch. Collisions return every candidate so
    /// callers can disambiguate only with a supplied local Jellyfin ID.
    pub fn find_items_by_tmdb(&self, lookups: &[(&str, i64)]) -> Vec<LocalTmdbMatch> {
        let mut pairs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for &(media_type, tmdb_id) in lookups {
            let Some(item_type) = media_item_type(media_type) else {
                continue;
            };
            if tmdb_id <= 0 {
                continue;
            }
            let pair = (item_type, tmdb_id);
            if seen.insert(pair) {
                pairs.push(pair);
            }
        }
        match self.lookup_tmdb_matches(&pairs) {
            Ok(matches) => matches,
            Err(error) => {
                tracing::warn!(%error, "local tmdb lookup failed");
                Vec::new()
            }
        }
    }

    fn lookup_tmdb_matches(&self, pairs: &[(&str, i64)]) -> Result<Vec<LocalTmdbMatch>> {
        if pairs.is_empty() {
            return Ok(Vec::new());
        }
        let batch = serde_json::to_string(pairs)?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT CASE t.item_type WHEN 'Series' THEN 'tv' ELSE 'movie' END,
                    t.tmdb_id, t.item_id, i.name, i.production_year
             FROM json_each(?1) batch
             CROSS JOIN item_tmdb t
               ON t.item_type = json_extract(batch.value, '$[0]')
              AND t.tmdb_id = CAST(json_extract(batch.value, '$[1]') AS INTEGER)
             JOIN items i ON i.id = t.item_id AND i.item_type = t.item_type
             WHERE t.item_type IN ('Movie', 'Series')
             ORDER BY batch.key, t.item_id",
        )?;
        let rows = stmt.query_map([batch], |row| {
            Ok(LocalTmdbMatch {
                media_type: row.get(0)?,
                tmdb_id: row.get(1)?,
                item_id: row.get(2)?,
                name: row.get(3)?,
                production_year: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Returns the local ID only for a unique exact typed TMDB match.
    pub fn find_item_by_tmdb(&self, media_type: &str, tmdb_id: i64) -> Option<String> {
        let matches = self.find_items_by_tmdb(&[(media_type, tmdb_id)]);
        (matches.len() == 1).then(|| matches[0].item_id.clone())
    }

    /// Typed existence check only. For an upstream candidate use `resolve_local_id`,
    /// which also verifies the provider ID.
    pub fn verify_local_item_id(&self, candidate_id: &str, media_type: &str) -> Option<String> {
        let item_type = media_item_type(media_type)?;
        if candidate_id.is_empty() {
            return None;
        }
        self.conn
            .query_row(
                "SELECT id FROM items WHERE id = ?1 AND item_type = ?2",
                params![candidate_id, item_type],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Prefers the supplied Jellyfin ID only when it is one of the exact typed TMDB matches;
    /// otherwise accepts the match only when it is unique.
    pub fn resolve_local_id(
        &self,
        media_type: &str,
        tmdb_id: i64,
        candidate_jf_id: Option<&str>,
    ) -> Option<String> {
        self.resolve_local_items(&[(media_type, tmdb_id, candidate_jf_id)])
            .pop()?
            .map(|item| item.item_id)
    }

    /// Preserve input order, including duplicate cards across shelves.
    pub(crate) fn resolve_local_items(
        &self,
        inputs: &[(&str, i64, Option<&str>)],
    ) -> Vec<Option<LocalTmdbMatch>> {
        let keys: Vec<_> = inputs.iter().map(|&(kind, id, _)| (kind, id)).collect();
        let matches = self.find_items_by_tmdb(&keys);
        let mut groups = HashMap::new();
        for item in &matches {
            groups
                .entry((item.media_type.as_str(), item.tmdb_id))
                .or_insert_with(Vec::new)
                .push(item);
        }
        inputs
            .iter()
            .map(|&(kind, id, candidate)| {
                let hits = groups.get(&(kind, id))?;
                let hit = match hits.as_slice() {
                    [only] => *only,
                    _ => hits
                        .iter()
                        .copied()
                        .find(|hit| Some(hit.item_id.as_str()) == candidate)?,
                };
                Some(hit.clone())
            })
            .collect()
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
            let json = catalog_json(&item)?;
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

    pub fn take_pending_progress(&self) -> Result<Vec<PendingProgress>> {
        let mut stmt = self
            .conn
            .prepare("SELECT item_id, position_secs, played, updated_at FROM pending_progress")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(PendingProgress {
                    item_id: r.get(0)?,
                    position_secs: r.get(1)?,
                    played: r.get::<_, Option<i32>>(2)?.map(|v| v != 0),
                    updated_at: r.get(3)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(rows)
    }

    pub fn acknowledge_progress(&self, progress: &PendingProgress) -> Result<()> {
        self.conn.execute(
            "DELETE FROM pending_progress
             WHERE item_id=?1 AND position_secs=?2 AND played IS ?3 AND updated_at=?4",
            params![
                progress.item_id,
                progress.position_secs,
                progress.played.map(i32::from),
                progress.updated_at
            ],
        )?;
        Ok(())
    }

    /// Overlay unsent progress and local changes newer than this library fetch. Use one
    /// indexed join per chunk instead of reloading and deserializing every episode.
    pub(crate) fn merge_watch_state(
        &self,
        items: &mut [MediaItem],
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        let ids = items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>();
        let mut stmt = self.conn.prepare_cached(
            "SELECT batch.key, i.last_played_date, i.position_secs, i.played, p.item_id IS NOT NULL
             FROM json_each(?1) batch CROSS JOIN items i ON i.id=batch.value
             LEFT JOIN pending_progress p ON p.item_id=i.id
             WHERE i.last_played_date IS NOT NULL OR p.item_id IS NOT NULL",
        )?;
        let mut rows = stmt.query([serde_json::to_string(&ids)?])?;
        while let Some(row) = rows.next()? {
            let last: Option<String> = row.get(1)?;
            if row.get::<_, bool>(4)?
                || last
                    .as_deref()
                    .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                    .is_some_and(|timestamp| timestamp >= since)
            {
                let item = &mut items[row.get::<_, usize>(0)?];
                item.last_played_date = last;
                item.position_secs = row.get(2)?;
                item.played = row.get(3)?;
            }
        }
        Ok(())
    }

    pub(crate) fn has_items(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT EXISTS(SELECT 1 FROM items)", [], |row| row.get(0))?)
    }

    pub fn get_item(&self, item_id: &str) -> Result<Option<MediaItem>> {
        let sql = format!("{ITEM_SELECT} WHERE i.id=?1");
        Ok(self.query_items(&sql, params![item_id])?.pop())
    }

    pub fn continue_watching(&self, limit: usize) -> Result<Vec<MediaItem>> {
        let sql = format!(
            "{ITEM_SELECT}
             WHERE i.item_type IN ('Movie','Episode','Video') AND i.position_secs > 10.0 AND i.played = 0
             ORDER BY COALESCE(i.last_played_date, '') DESC, i.position_secs DESC, i.id
             LIMIT ?1"
        );
        self.query_items(&sql, params![limit as i64])
    }

    /// The first unplayed episode, in playback order, of every series with a played or in-progress
    /// episode. A series whose first unplayed episode is already in progress belongs in continue
    /// watching and must not skip ahead.
    pub fn next_up(&self, limit: usize) -> Result<Vec<MediaItem>> {
        let sql = format!(
            "WITH active AS MATERIALIZED (
                 SELECT series_id, MAX(COALESCE(last_played_date, '')) AS last_at
                 FROM items
                 WHERE item_type = 'Episode' AND series_id IS NOT NULL
                 GROUP BY series_id
                 HAVING MAX(played = 1 OR position_secs > 10.0) = 1
             )
             SELECT {BRIEF_COLUMNS}
             FROM active a CROSS JOIN items i ON i.series_id = a.series_id
             WHERE i.item_type = 'Episode' AND i.played = 0
             ORDER BY a.last_at DESC, a.series_id"
        );
        let mut unplayed = self.query_briefs(&sql, [])?;
        let next: Vec<&str> = unplayed
            .chunk_by_mut(|a, b| a.series_id == b.series_id)
            .filter_map(|series| {
                sort_episodes(series);
                series.first()
            })
            .filter(|e| e.position_secs <= 10.0)
            .take(limit)
            .map(|e| e.id.as_str())
            .collect();
        self.load_in_order(&next)
    }

    pub fn recently_added(&self, limit: usize) -> Result<Vec<MediaItem>> {
        let sql = format!(
            "{ITEM_SELECT}
             WHERE i.item_type IN ('Movie','Series')
             ORDER BY COALESCE(i.date_created, '') DESC, i.name ASC, i.id
             LIMIT ?1"
        );
        self.query_items(&sql, params![limit as i64])
    }

    /// Favorited movies and series, newest additions first.
    pub fn favorite_items(&self, limit: usize) -> Result<Vec<MediaItem>> {
        let sql = format!(
            "{ITEM_SELECT}
             WHERE i.item_type IN ('Movie','Series') AND i.is_favorite = 1
             ORDER BY COALESCE(i.date_created, '') DESC, i.name ASC, i.id
             LIMIT ?1"
        );
        self.query_items(&sql, params![limit as i64])
    }

    /// Flips the favorite flag in both the indexed column and the stored payload.
    /// Returns false when the item is not in the local catalog.
    pub fn set_favorite(&self, item_id: &str, favorite: bool) -> Result<bool> {
        let Some(mut item) = self.get_item(item_id)? else {
            return Ok(false);
        };
        item.is_favorite = favorite;
        let json = catalog_json(&item)?;
        self.conn.execute(
            "UPDATE items SET is_favorite=?1, payload_json=?2 WHERE id=?3",
            params![i32::from(favorite), json, item_id],
        )?;
        Ok(true)
    }

    /// Local catalog items behind a linked user's Seerr requests. Newest request wins
    /// for duplicates; only unwatched movies and series are eligible.
    pub(crate) fn request_shelf(&self, rows: &[SeerrRequestItem]) -> Result<Vec<MediaItem>> {
        const LIMIT: usize = 12;
        let mut ordered: Vec<&SeerrRequestItem> = rows.iter().collect();
        ordered.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        let keys: Vec<(&str, i64, Option<&str>)> = ordered
            .iter()
            .map(|row| {
                (
                    row.media_type.as_str(),
                    row.tmdb_id,
                    row.jellyfin_media_id.as_deref(),
                )
            })
            .collect();
        let mut seen = HashSet::new();
        let ids: Vec<String> = self
            .resolve_local_items(&keys)
            .into_iter()
            .flatten()
            .map(|local| local.item_id)
            .filter(|id| seen.insert(id.clone()))
            .collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let items = self.load_in_order(&refs)?;
        Ok(items
            .into_iter()
            .filter(|item| matches!(item.item_type.as_str(), "Movie" | "Series") && !item.played)
            .take(LIMIT)
            .collect())
    }

    pub fn home_payload(&self, offline_mode: bool) -> Result<HomePayload> {
        let continue_watching = self.continue_watching(16)?;
        let next_up = self.next_up(16)?;
        let recently_added = self.recently_added(20)?;
        let favorites = self.favorite_items(16)?;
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
            favorites,
            ..Default::default()
        })
    }

    pub fn library_items(
        &self,
        library_id: &str,
        unwatched_only: bool,
        favorites_only: bool,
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
            "recent" | "date" => "COALESCE(i.date_created, '') DESC, i.name ASC",
            "year" => "COALESCE(i.production_year, 0) DESC, i.name ASC",
            "runtime" => "i.runtime_secs ASC, i.name ASC",
            _ => "i.name COLLATE NOCASE ASC",
        };
        let type_clause = if is_yt {
            "i.item_type IN ('Episode','Video')"
        } else {
            "i.item_type IN ('Movie','Series')"
        };
        let unwatched_clause = if unwatched_only {
            " AND i.played = 0"
        } else {
            ""
        };
        let favorites_clause = if favorites_only {
            " AND i.is_favorite = 1"
        } else {
            ""
        };
        let sql = format!(
            "{ITEM_SELECT} WHERE i.library_id=?1 AND {type_clause}{unwatched_clause}{favorites_clause} ORDER BY {order}, i.id"
        );
        let mut items = self.query_items(&sql, params![library_id])?;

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
        let limit = limit.min(500);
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

        // CROSS JOIN pins the match as the outer loop. Every match is ranked before the limit
        // applies, because episode order can depend on inferred numbers.
        let sql = format!(
            "SELECT {BRIEF_COLUMNS}
             FROM items_fts CROSS JOIN items i ON i.rowid = items_fts.rowid
             WHERE items_fts MATCH ?1 AND i.item_type IN ('Movie','Series','Episode','Video')
             ORDER BY bm25(items_fts,0.0,10.0,8.0,4.0,3.0,2.0,2.0,0.5), i.name COLLATE NOCASE, i.id"
        );
        let words = title_words(trimmed);
        let mut tiers: [Vec<MediaItem>; 7] = Default::default();
        for hit in self.query_briefs(&sql, params![fts_query])? {
            tiers[usize::from(search_tier(&hit, &words))].push(hit);
        }
        for episodes in [2, 4, 6] {
            sort_episodes(&mut tiers[episodes]);
        }
        let ranked: Vec<&str> = tiers
            .iter()
            .flatten()
            .take(limit)
            .map(|hit| hit.id.as_str())
            .collect();
        self.load_in_order(&ranked)
    }

    pub fn item_detail(&self, item_id: &str) -> Result<Option<ItemDetailPayload>> {
        let Some(mut item) = self.get_item(item_id)? else {
            return Ok(None);
        };
        expose_numbers(std::slice::from_mut(&mut item));
        let series_id = if item.item_type == "Series" {
            Some(item.id.as_str())
        } else {
            item.series_id.as_deref()
        };

        let mut seasons = Vec::new();
        let mut episodes = Vec::new();
        if let Some(sid) = series_id {
            let seasons_sql = format!(
                "{ITEM_SELECT} WHERE i.series_id=?1 AND i.item_type='Season'
                 ORDER BY COALESCE(i.episode_number, i.season_number, 0) ASC, i.id"
            );
            seasons = self.query_items(&seasons_sql, params![sid])?;

            let episodes_sql =
                format!("{ITEM_SELECT} WHERE i.series_id=?1 AND i.item_type='Episode'");
            episodes = self.query_items(&episodes_sql, params![sid])?;
            sort_episodes(&mut episodes);
            expose_numbers(&mut episodes);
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
        // An inference made for other tracks or by an older ranking is no longer an answer.
        let track_decision = self
            .get_track_decision(
                &target_for_decision.id,
                target_for_decision.series_id.as_deref(),
            )?
            .filter(|d| {
                d.source == "user_override"
                    || d.stream_signature == decision_signature(target_for_decision)
            });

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

    /// Episodes of one season in playback order. Episodes without a season number count as
    /// season 1, matching the season tabs in the app.
    pub fn list_season_episodes(
        &self,
        series_id: &str,
        season_number: i32,
    ) -> Result<Vec<MediaItem>> {
        let sql = format!(
            "{ITEM_SELECT}
             WHERE i.series_id=?1 AND i.item_type='Episode' AND COALESCE(i.season_number, 1)=?2"
        );
        let mut episodes = self.query_items(&sql, params![series_id, season_number])?;
        sort_episodes(&mut episodes);
        expose_numbers(&mut episodes);
        Ok(episodes)
    }

    fn find_similar(&self, item: &MediaItem, limit: usize) -> Result<Vec<MediaItem>> {
        let Some(genre) = item.genres.first() else {
            return Ok(Vec::new());
        };
        let pattern = format!("%{genre}%");
        let sql = format!(
            "{ITEM_SELECT}
             WHERE i.id != ?1 AND i.item_type IN ('Movie','Series') AND i.genres_text LIKE ?2
             ORDER BY COALESCE(i.production_year, 0) DESC, i.id
             LIMIT ?3"
        );
        self.query_items(&sql, params![item.id, pattern, limit as i64])
    }

    pub fn items_by_person(&self, name: &str) -> Result<Vec<MediaItem>> {
        let pattern = format!("%{}%", name.trim());
        let sql = format!(
            "{ITEM_SELECT}
             WHERE i.item_type IN ('Movie','Series') AND i.people_text LIKE ?1
             ORDER BY COALESCE(i.production_year, 0) DESC, i.name ASC, i.id"
        );
        self.query_items(&sql, params![pattern])
    }

    pub fn items_by_studio(&self, studio: &str) -> Result<Vec<MediaItem>> {
        let pattern = format!("%{}%", studio.trim());
        let sql = format!(
            "{ITEM_SELECT}
             WHERE i.item_type IN ('Movie','Series') AND i.studios_text LIKE ?1
             ORDER BY COALESCE(i.production_year, 0) DESC, i.name ASC, i.id"
        );
        self.query_items(&sql, params![pattern])
    }

    pub fn room_night_filter(
        &self,
        max_runtime_mins: Option<f64>,
        exclude_anime: bool,
        exclude_played_ids: &[String],
        movies_only: bool,
    ) -> Result<Vec<MediaItem>> {
        let type_clause = if movies_only {
            "i.item_type = 'Movie'"
        } else {
            "i.item_type IN ('Movie','Series')"
        };
        let sql = format!(
            "{ITEM_SELECT}
             WHERE {type_clause} AND i.played = 0
               AND (?1 IS NULL OR i.runtime_secs <= 0 OR i.runtime_secs <= ?1)
             ORDER BY COALESCE(i.production_year, 0) DESC, i.name ASC, i.id"
        );
        let excluded: std::collections::HashSet<&str> =
            exclude_played_ids.iter().map(String::as_str).collect();

        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params![max_runtime_mins.map(|m| m * 60.0)])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            // Checked before the payload is parsed.
            if excluded.contains(row.get_ref(0)?.as_str()?) {
                continue;
            }
            let Some(item) = decode_item(row)? else {
                continue;
            };
            // `genres_text` is space-joined, so whole genre names need the parsed list.
            let is_anime = item
                .genres
                .iter()
                .any(|g| g.eq_ignore_ascii_case("anime") || g.eq_ignore_ascii_case("animation"));
            if !(exclude_anime && is_anime) {
                items.push(item);
            }
        }
        Ok(items)
    }

    // ---- Track Decisions & Preferences ----

    pub fn get_track_decision(
        &self,
        item_id: &str,
        series_id: Option<&str>,
    ) -> Result<Option<TrackDecision>> {
        // Explicit choices outrank inferences, even if an episode was cached first.
        let mut inference = None;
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
                if d.source == "user_override" {
                    return Ok(Some(d));
                }
                inference.get_or_insert(d);
            }
        }
        Ok(inference)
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
                item_id=excluded.item_id,
                series_id=excluded.series_id,
                audio_index=excluded.audio_index,
                subtitle_index=excluded.subtitle_index,
                secondary_subtitle_index=excluded.secondary_subtitle_index,
                reason=excluded.reason,
                source=excluded.source,
                confidence=excluded.confidence,
                stream_signature=excluded.stream_signature,
                updated_at=excluded.updated_at
             WHERE excluded.source='user_override' OR track_decisions.source!='user_override'",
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
                job.error.as_deref().map(sanitize_url_secrets),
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
        let mut later = dec;
        later.item_id = "e2".into();
        later.audio_index = Some(3);
        db.save_track_decision(&later, true).unwrap();
        later.source = "decider".into();
        later.audio_index = Some(4);
        db.save_track_decision(&later, false).unwrap();
        db.save_track_decision(&later, true).unwrap();
        let saved = db.get_track_decision("e2", Some("s1")).unwrap().unwrap();
        assert_eq!(saved.item_id, "e2");
        assert_eq!(saved.audio_index, Some(3));
    }

    fn item(id: &str, item_type: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            name: id.into(),
            item_type: item_type.into(),
            ..Default::default()
        }
    }

    fn episode(id: &str, season: Option<i32>, number: i32) -> MediaItem {
        MediaItem {
            series_id: Some("s1".into()),
            season_number: season,
            episode_number: Some(number),
            ..item(id, "Episode")
        }
    }

    fn job(id: &str, status: &str) -> DownloadJob {
        DownloadJob {
            item_id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            status: status.into(),
            bytes_downloaded: 0,
            total_bytes: 0,
            local_path: Some(format!("/offline/{id}.mkv")),
            error: None,
            updated_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    fn ids(items: &[MediaItem]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    fn stored_payload(db: &Db, id: &str) -> String {
        db.conn
            .query_row("SELECT payload_json FROM items WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// Any write to the search index changes its backing segments.
    fn fts_segments(db: &Db) -> Vec<(i64, Vec<u8>)> {
        let mut stmt = db
            .conn
            .prepare("SELECT id, block FROM items_fts_data ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("runefind-db-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn offline_state_comes_only_from_downloads() {
        let mut db = Db::open_in_memory().unwrap();
        let mut stale = item("m1", "Movie");
        stale.offline_status = Some("completed".into());
        stale.offline_path = Some("/gone.mkv".into());
        db.upsert_items_batch(&[stale.clone()]).unwrap();
        assert!(!stored_payload(&db, "m1").contains("/gone.mkv"));

        // A payload written by an older build still carries the overlay.
        db.conn
            .execute(
                "UPDATE items SET payload_json=?1",
                [serde_json::to_string(&stale).unwrap()],
            )
            .unwrap();
        let got = db.get_item("m1").unwrap().unwrap();
        assert_eq!((got.offline_status, got.offline_path), (None, None));

        db.upsert_download(&job("m1", "downloading")).unwrap();
        let got = db.get_item("m1").unwrap().unwrap();
        assert_eq!(got.offline_status.as_deref(), Some("downloading"));
        assert_eq!(got.offline_path, None);

        db.upsert_download(&job("m1", "completed")).unwrap();
        let got = db.recently_added(5).unwrap().remove(0);
        assert_eq!(got.offline_path.as_deref(), Some("/offline/m1.mkv"));

        db.update_local_progress("m1", 42.0, None).unwrap();
        db.delete_download("m1").unwrap();
        assert!(!stored_payload(&db, "m1").contains("completed"));
        let got = db.get_item("m1").unwrap().unwrap();
        assert_eq!(got.position_secs, 42.0);
        assert_eq!((got.offline_status, got.offline_path), (None, None));
    }

    #[test]
    fn every_list_read_joins_downloads() {
        let mut db = Db::open_in_memory().unwrap();
        let mut movie = item("m1", "Movie");
        movie.library_id = Some("lib".into());
        movie.genres = vec!["Drama".into()];
        movie.studios = vec!["Ghibli".into()];
        movie.people = vec![PersonCredit {
            name: "Miyazaki".into(),
            ..Default::default()
        }];
        let mut other = item("m2", "Movie");
        other.genres = movie.genres.clone();
        let mut watching = episode("e1", Some(1), 1);
        watching.position_secs = 60.0;
        let mut done = episode("f1", Some(1), 1);
        done.series_id = Some("s2".into());
        done.played = true;
        let mut next = episode("f2", Some(1), 2);
        next.series_id = Some("s2".into());
        db.upsert_items_batch(&[movie, other, watching, done, next, item("s1", "Series")])
            .unwrap();
        for id in ["m1", "e1", "f2"] {
            db.upsert_download(&job(id, "completed")).unwrap();
        }

        let detail = db.item_detail("s1").unwrap().unwrap();
        let reads = [
            (
                "m1",
                db.library_items("lib", false, false, "name", None).unwrap(),
            ),
            ("m1", db.search("m1", 5).unwrap()),
            ("m1", db.items_by_person("Miyazaki").unwrap()),
            ("m1", db.items_by_studio("Ghibli").unwrap()),
            ("m1", db.item_detail("m2").unwrap().unwrap().similar),
            ("m1", db.recently_added(5).unwrap()),
            ("m1", db.room_night_filter(None, false, &[], true).unwrap()),
            ("e1", db.continue_watching(5).unwrap()),
            ("f2", db.next_up(5).unwrap()),
            ("e1", detail.episodes),
            ("e1", db.list_season_episodes("s1", 1).unwrap()),
        ];
        for (n, (id, items)) in reads.iter().enumerate() {
            let hit = items.iter().find(|i| i.id == *id).expect("item listed");
            assert!(hit.offline_path.is_some(), "read {n} lost offline state");
        }
    }

    #[test]
    fn upsert_touches_search_index_only_for_indexed_changes() {
        let mut db = Db::open_in_memory().unwrap();
        let mut movie = item("m1", "Movie");
        movie.name = "Perfect Blue".into();
        db.upsert_items_batch(&[movie.clone(), item("m2", "Movie")])
            .unwrap();
        let before = fts_segments(&db);

        movie.position_secs = 99.0;
        movie.community_rating = Some(8.5);
        movie.original_title = Some(String::new());
        db.upsert_items_batch(&[movie.clone()]).unwrap();
        assert_eq!(fts_segments(&db), before);
        let got = db.get_item("m1").unwrap().unwrap();
        assert_eq!((got.position_secs, got.community_rating), (99.0, Some(8.5)));

        movie.name = "Paprika".into();
        db.upsert_items_batch(&[movie.clone()]).unwrap();
        assert!(db.search("perfect", 5).unwrap().is_empty());
        assert_eq!(ids(&db.search("paprika", 5).unwrap()), ["m1"]);

        movie.people = vec![PersonCredit {
            name: "Satoshi Kon".into(),
            ..Default::default()
        }];
        movie.overview = Some("dreams".into());
        db.upsert_items_batch(&[movie]).unwrap();
        assert_eq!(ids(&db.search("satoshi dreams", 5).unwrap()), ["m1"]);
        assert_eq!(ids(&db.search("m2", 5).unwrap()), ["m2"]);
    }

    #[test]
    fn open_repairs_misaligned_search_index() {
        let dir = temp_dir();
        let path = dir.join("db.sqlite");
        {
            let mut db = Db::open(&path).unwrap();
            db.upsert_items_batch(&[item("alpha", "Movie"), item("beta", "Movie")])
                .unwrap();
            db.conn
                .execute_batch(
                    "DELETE FROM items_fts;
                     INSERT INTO items_fts(id, name) VALUES ('beta','beta'), ('alpha','alpha'), ('ghost','ghost');",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(ids(&db.search("alpha", 5).unwrap()), ["alpha"]);
        assert_eq!(ids(&db.search("beta", 5).unwrap()), ["beta"]);
        let rows: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM items_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn download_errors_are_scrubbed_on_write_and_open() {
        let dir = temp_dir();
        let path = dir.join("db.sqlite");
        let leak = "500 for url (http://h/Videos/1/stream?static=true&api_key=s3cretsentinel)";
        {
            let mut db = Db::open(&path).unwrap();
            db.upsert_items_batch(&[item("legacy", "Movie")]).unwrap();
            db.conn
                .execute("DELETE FROM meta WHERE key='delivery_url_removed'", [])
                .unwrap();
            db.conn.execute("UPDATE items SET payload_json=json_set(payload_json, '$.streams', json_array(json_object('delivery_url', ?1, 'future', 42)))", [leak]).unwrap();
            let mut failed = job("new", "failed");
            failed.error = Some(leak.into());
            db.upsert_download(&failed).unwrap();
            let stored = db.get_download("new").unwrap().unwrap().error.unwrap();
            assert!(stored.contains("500 for url") && !stored.contains("s3cretsentinel"));

            db.upsert_download(&job("old", "failed")).unwrap();
            db.conn
                .execute("UPDATE downloads SET error=?1 WHERE item_id='old'", [leak])
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let payload = stored_payload(&db, "legacy");
        assert!(!payload.contains("delivery_url"));
        assert!(payload.contains("\"future\":42"));
        for job in db.list_downloads().unwrap() {
            assert!(!job.error.unwrap().contains("s3cretsentinel"));
        }
        // Checked with the connection open, so the WAL is covered too.
        for entry in std::fs::read_dir(&dir).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(!bytes.windows(14).any(|w| w == b"s3cretsentinel"));
        }
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn season_episodes_are_scoped_and_ordered() {
        let mut db = Db::open_in_memory().unwrap();
        let mut foreign = episode("x1", Some(1), 1);
        foreign.series_id = Some("s2".into());
        db.upsert_items_batch(&[
            episode("e3", None, 3),
            episode("e10", Some(1), 10),
            episode("e2", Some(1), 2),
            episode("sp", Some(0), 1),
            episode("t1", Some(2), 1),
            foreign,
        ])
        .unwrap();
        let season = |n| db.list_season_episodes("s1", n).unwrap();
        assert_eq!(ids(&season(1)), ["e2", "e3", "e10"]);
        assert_eq!(ids(&season(0)), ["sp"]);
        assert_eq!(ids(&season(2)), ["t1"]);
        assert!(season(3).is_empty());
    }

    #[test]
    fn next_up_orders_series_and_never_skips_in_progress() {
        let mut db = Db::open_in_memory().unwrap();
        let ep = |series: &str, n: i32, played: bool, pos: f64, at: Option<&str>| {
            let mut e = episode(&format!("{series}e{n}"), Some(1), n);
            e.series_id = Some(series.into());
            e.played = played;
            e.position_secs = pos;
            e.last_played_date = at.map(Into::into);
            e
        };
        db.upsert_items_batch(&[
            ep("a", 1, true, 0.0, Some("2026-01-01")),
            ep("a", 2, false, 0.0, None),
            ep("b", 1, true, 0.0, Some("2026-02-01")),
            ep("b", 2, false, 0.0, None),
            ep("b", 3, false, 0.0, None),
            ep("c", 1, false, 300.0, Some("2026-03-01")),
            ep("c", 2, false, 0.0, None),
            ep("d", 1, false, 0.0, None),
            ep("z", 1, true, 0.0, Some("2026-04-01")),
        ])
        .unwrap();
        assert_eq!(ids(&db.next_up(10).unwrap()), ["be2", "ae2"]);
        assert_eq!(ids(&db.next_up(1).unwrap()), ["be2"]);
    }

    #[test]
    fn room_night_applies_every_filter() {
        let mut db = Db::open_in_memory().unwrap();
        let movie = |id: &str, mins: f64, genre: &str| {
            let mut m = item(id, "Movie");
            m.runtime_secs = mins * 60.0;
            m.genres = vec![genre.into()];
            m
        };
        let mut played = movie("played", 80.0, "Drama");
        played.played = true;
        db.upsert_items_batch(&[
            movie("exact", 90.0, "Drama"),
            movie("long", 91.0, "Drama"),
            movie("unknown", 0.0, "Drama"),
            movie("anime", 80.0, "aNiMe"),
            movie("cartoon", 80.0, "Animation"),
            movie("docu", 80.0, "Animation History"),
            movie("seen", 80.0, "Drama"),
            played,
            item("series", "Series"),
        ])
        .unwrap();
        let seen = ["seen".to_string()];
        let strict = db.room_night_filter(Some(90.0), true, &seen, true).unwrap();
        assert_eq!(ids(&strict), ["docu", "exact", "unknown"]);
        let open = db.room_night_filter(None, false, &[], false).unwrap();
        assert_eq!(open.len(), 8);
    }

    #[test]
    fn batch_overlay_keeps_pending_progress_when_an_older_push_finishes() {
        let mut db = Db::open_in_memory().unwrap();
        let mut batch = [
            item("old", "Movie"),
            item("pending", "Movie"),
            item("changed", "Movie"),
        ];
        let mut local = batch.clone();
        local[0].position_secs = 40.0;
        local[1].position_secs = 40.0;
        db.upsert_items_batch(&local).unwrap();
        db.queue_pending_progress("pending", 40.0, None).unwrap();
        let pending = db.take_pending_progress().unwrap();
        assert_eq!(pending.len(), 1);
        let entry = pending[0].clone();
        assert_eq!(
            (&entry.item_id[..], entry.position_secs, entry.played),
            ("pending", 40.0, None)
        );
        assert!(chrono::DateTime::parse_from_rfc3339(&entry.updated_at).is_ok());
        db.acknowledge_progress(&PendingProgress {
            position_secs: 30.0,
            ..entry.clone()
        })
        .unwrap();
        db.acknowledge_progress(&PendingProgress {
            updated_at: "1970-01-01T00:00:00+00:00".into(),
            ..entry.clone()
        })
        .unwrap();
        assert_eq!(db.take_pending_progress().unwrap(), pending);
        let since = chrono::Utc::now();
        db.update_local_progress("changed", 85.0, None).unwrap();
        batch[0].position_secs = 120.0;
        db.merge_watch_state(&mut batch, since).unwrap();
        assert_eq!(batch.map(|it| it.position_secs), [120.0, 40.0, 85.0]);
        db.acknowledge_progress(&entry).unwrap();
        assert!(db.take_pending_progress().unwrap().is_empty());
    }

    #[test]
    fn films_and_series_outrank_an_exact_episode_title() {
        let mut db = Db::open_in_memory().unwrap();
        let mut movie = item("overview", "Movie");
        movie.overview = Some("An angel lands.".into());
        db.upsert_items_batch(&[
            movie,
            item("Angel-A", "Movie"),
            item("Angel", "Episode"),
            item("The Angel", "Series"),
        ])
        .unwrap();
        assert_eq!(
            ids(&db.search(" ANGEL ", 4).unwrap()),
            ["Angel-A", "Angel", "The Angel", "overview"]
        );
        assert_eq!(ids(&db.search("angel-a", 1).unwrap()), ["Angel-A"]);
    }

    /// Names and missing metadata as in the live catalog.
    fn frieren(n: i32) -> MediaItem {
        let name = format!("Frieren - Beyond Journey's End {n:02}");
        MediaItem {
            // Ids run against playback order.
            id: format!("f{:02}", 99 - n),
            path: Some(format!("/media/shows/Frieren/Season 1/{name}.mkv")),
            name,
            item_type: "Episode".into(),
            series_id: Some("frieren".into()),
            series_name: Some("Frieren: Beyond Journey's End".into()),
            ..Default::default()
        }
    }

    fn frieren_db(watched: &[i32]) -> Db {
        let mut show = item("frieren", "Series");
        show.name = "Frieren: Beyond Journey's End".into();
        let mut items = vec![show];
        items.extend([9, 2, 28, 18, 1, 17, 25, 3].map(|n| {
            let mut e = frieren(n);
            e.played = watched.contains(&n);
            e
        }));
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_items_batch(&items).unwrap();
        db
    }

    fn numbers(items: &[MediaItem]) -> Vec<Option<i32>> {
        items.iter().map(|i| i.episode_number).collect()
    }

    #[test]
    fn unnumbered_episodes_share_one_playback_order() {
        let order = [1, 2, 3, 9, 17, 18, 25, 28].map(Some);
        let db = frieren_db(&[1, 2]);
        let detail = db.item_detail("frieren").unwrap().unwrap();
        assert_eq!(numbers(&detail.episodes), order);
        assert!(detail.episodes.iter().all(|ep| ep.season_number == Some(1)));
        assert_eq!(detail.next_episode.unwrap().id, "f96");
        assert_eq!(
            numbers(&db.list_season_episodes("frieren", 1).unwrap()),
            order
        );
        let next = db.next_up(5).unwrap();
        assert_eq!(ids(&next), ["f96"]);
        assert_eq!(numbers(&next), [Some(3)]);

        // From an episode, the next one follows the same order.
        let detail = db.item_detail("f96").unwrap().unwrap();
        assert_eq!(detail.item.episode_number, Some(3));
        assert_eq!(detail.next_episode.unwrap().episode_number, Some(9));
        // The catalog keeps what Jellyfin said.
        assert_eq!(db.get_item("f96").unwrap().unwrap().episode_number, None);

        // Untouched series are not up next, and a gap is not skipped.
        assert!(frieren_db(&[]).next_up(5).unwrap().is_empty());
        assert_eq!(numbers(&frieren_db(&[1, 9]).next_up(5).unwrap()), [Some(2)]);
    }

    #[test]
    fn next_up_leaves_unnumbered_series_in_progress_alone() {
        let db = frieren_db(&[1]);
        db.update_local_progress("f97", 300.0, None).unwrap();
        assert!(db.next_up(5).unwrap().is_empty());
        let detail = db.item_detail("frieren").unwrap().unwrap();
        assert_eq!(detail.next_episode.unwrap().id, "f97");
    }

    #[test]
    fn unclear_numbers_stay_unknown_and_sort_last() {
        let mut db = Db::open_in_memory().unwrap();
        let mut unclear = item("a-unclear", "Episode");
        unclear.name = "Apollo 13".into();
        unclear.series_id = Some("s1".into());
        let mut done = episode("e1", Some(1), 1);
        done.played = true;
        db.upsert_items_batch(&[
            unclear,
            done,
            episode("z2", Some(1), 2),
            item("s1", "Series"),
        ])
        .unwrap();
        let detail = db.item_detail("s1").unwrap().unwrap();
        assert_eq!(ids(&detail.episodes), ["e1", "z2", "a-unclear"]);
        assert_eq!(numbers(&detail.episodes), [Some(1), Some(2), None]);
        assert_eq!(ids(&db.next_up(5).unwrap()), ["z2"]);
    }

    #[test]
    fn search_puts_the_series_first_and_orders_episodes_before_the_limit() {
        let db = frieren_db(&[]);
        for query in ["frieren", "frieren beyond", "Frieren: Beyond Journey's End"] {
            let hits = db.search(query, 4).unwrap();
            assert_eq!(ids(&hits), ["frieren", "f98", "f97", "f96"], "{query}");
            assert_eq!(numbers(&hits), [None, Some(1), Some(2), Some(3)]);
        }
    }

    #[test]
    fn search_orders_episodes_by_season_number_name_and_id() {
        let mut db = Db::open_in_memory().unwrap();
        let ep = |id: &str, name: &str, season, number| {
            let mut e = episode(id, season, 0);
            e.episode_number = number;
            e.name = name.into();
            e.series_name = Some("Robot Show".into());
            e
        };
        let mut film = item("film", "Movie");
        film.name = "Robot".into();
        let mut prefix = item("prefix", "Series");
        prefix.name = "Robot Show".into();
        db.upsert_items_batch(&[
            ep("a", "Robot", Some(2), Some(1)),
            ep("b", "Robot robot robot", Some(2), Some(2)),
            ep("d", "Same", Some(1), Some(10)),
            ep("c", "Same", Some(1), Some(10)),
            ep("e", "Alpha", Some(1), Some(10)),
            ep("f", "Quiet", None, Some(2)),
            prefix,
            film,
        ])
        .unwrap();
        let all = ["film", "prefix", "a", "f", "e", "c", "d", "b"];
        for limit in [1, 2, 4, 8] {
            assert_eq!(ids(&db.search("robot", limit).unwrap()), all[..limit]);
        }
    }

    #[test]
    fn detail_drops_stale_inferences_but_keeps_overrides() {
        let mut db = Db::open_in_memory().unwrap();
        let e1 = episode("e1", Some(1), 1);
        db.upsert_items_batch(&[e1.clone(), item("s1", "Series")])
            .unwrap();
        let mut row = TrackDecision {
            item_id: "e1".into(),
            series_id: Some("s1".into()),
            audio_index: Some(1),
            subtitle_index: None,
            secondary_subtitle_index: None,
            reason: String::new(),
            source: "heuristic".into(),
            confidence: 0.85,
            stream_signature: "v2|".into(),
        };
        let shown = |db: &Db| {
            ["e1", "s1"].map(|id| {
                let detail = db.item_detail(id).unwrap().unwrap();
                detail.track_decision.map(|d| d.source)
            })
        };
        db.save_track_decision(&row, false).unwrap();
        assert_eq!(shown(&db), [None, None]);
        row.stream_signature = decision_signature(&e1);
        db.save_track_decision(&row, false).unwrap();
        assert_eq!(
            shown(&db),
            [Some("heuristic".into()), Some("heuristic".into())]
        );
        row.stream_signature = "older layout".into();
        row.source = "user_override".into();
        db.save_track_decision(&row, true).unwrap();
        assert_eq!(
            shown(&db),
            [Some("user_override".into()), Some("user_override".into())]
        );
    }

    #[test]
    fn corrupt_payload_does_not_hide_other_items() {
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_items_batch(&[item("bad", "Movie"), item("good", "Movie")])
            .unwrap();
        db.conn
            .execute("UPDATE items SET payload_json='{' WHERE id='bad'", [])
            .unwrap();
        assert_eq!(ids(&db.recently_added(5).unwrap()), ["good"]);
        assert!(db.get_item("bad").unwrap().is_none());
    }

    fn tmdb_item(id: &str, item_type: &str, tmdb: &str) -> MediaItem {
        let mut it = item(id, item_type);
        it.provider_ids.insert("Tmdb".into(), tmdb.into());
        it
    }

    fn tmdb_rows(db: &Db) -> Vec<(String, String, i64)> {
        let mut stmt = db
            .conn
            .prepare("SELECT item_id, item_type, tmdb_id FROM item_tmdb ORDER BY item_id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn raw_item_sql(db: &Db, id: &str, item_type: &str, payload: &str) {
        db.conn
            .execute(
                "INSERT INTO items(id, name, item_type, payload_json) VALUES (?1, ?2, ?3, ?4)",
                params![id, id, item_type, payload],
            )
            .unwrap();
    }

    #[test]
    fn tmdb_identity_tracks_provider_and_type_updates() {
        let mut db = Db::open_in_memory().unwrap();
        assert_eq!(db.get_meta("item_tmdb_backfilled").as_deref(), Some("1"));
        let mut movie = tmdb_item("m1", "Movie", " 603 ");
        db.upsert_items_batch(&[movie.clone(), tmdb_item("s1", "Series", "1399")])
            .unwrap();
        assert_eq!(db.find_item_by_tmdb("movie", 603).as_deref(), Some("m1"));
        assert_eq!(db.find_item_by_tmdb("tv", 603), None);
        assert_eq!(db.find_item_by_tmdb("tv", 1399).as_deref(), Some("s1"));
        assert_eq!(db.find_item_by_tmdb("movie", 1399), None);
        assert_eq!(
            tmdb_rows(&db),
            [
                ("m1".into(), "Movie".into(), 603),
                ("s1".into(), "Series".into(), 1399)
            ]
        );

        // Provider changes update the mapping even when the search index is untouched.
        let before = fts_segments(&db);
        movie.provider_ids.remove("Tmdb");
        movie.provider_ids.insert("TMDB".into(), "604".into());
        db.upsert_items_batch(&[movie.clone()]).unwrap();
        assert_eq!(fts_segments(&db), before);
        assert_eq!(db.find_item_by_tmdb("movie", 603), None);
        assert_eq!(db.find_item_by_tmdb("movie", 604).as_deref(), Some("m1"));
        assert_eq!(tmdb_rows(&db).len(), 2);

        // Type changes replace the typed mapping rather than leaving a stale row behind.
        let mut reclassified = movie.clone();
        reclassified.item_type = "Series".into();
        db.upsert_items_batch(&[reclassified]).unwrap();
        assert_eq!(db.find_item_by_tmdb("movie", 604), None);
        assert_eq!(db.find_item_by_tmdb("tv", 604).as_deref(), Some("m1"));
        assert_eq!(db.find_item_by_tmdb("tv", 1399).as_deref(), Some("s1"));

        // Losing the provider ID removes the mapping.
        db.upsert_items_batch(&[item("m1", "Series")]).unwrap();
        assert_eq!(db.find_item_by_tmdb("tv", 604), None);
        assert_eq!(tmdb_rows(&db), [("s1".into(), "Series".into(), 1399)]);
        assert_eq!(db.verify_local_item_id("m1", "tv").as_deref(), Some("m1"));
    }

    #[test]
    fn tmdb_identity_skips_malformed_conflicting_and_non_qualifying_items() {
        let mut db = Db::open_in_memory().unwrap();
        let malformed = [
            "",
            "  ",
            "abc",
            "0",
            "-5",
            "+42",
            "12.0",
            "12a",
            "9999999999999999999999999999",
            "１２",
        ];
        let mut batch: Vec<MediaItem> = malformed
            .iter()
            .enumerate()
            .map(|(n, raw)| tmdb_item(&format!("bad{n}"), "Movie", raw))
            .collect();

        let mut conflict = tmdb_item("conflict", "Movie", "100");
        conflict.provider_ids.insert("TMDB".into(), "101".into());
        let mut mixed = tmdb_item("mixed", "Movie", "100");
        mixed.provider_ids.insert("TMDB".into(), "oops".into());
        let mut agree = tmdb_item("agree", "Movie", "100");
        agree.provider_ids.insert("tMdB".into(), " 100 ".into());
        let mut episode = tmdb_item("ep", "Episode", "555");
        episode.series_id = Some("show".into());
        let mut season = tmdb_item("season", "Season", "556");
        season.series_id = Some("show".into());
        let mut video = tmdb_item("video", "Video", "557");
        video.series_id = Some("show".into());
        let mut other = item("imdb", "Movie");
        other.provider_ids.insert("Imdb".into(), "tt0133093".into());
        other.provider_ids.insert("TmdbId".into(), "558".into());
        batch.extend([conflict, mixed, agree, episode, season, video, other]);
        db.upsert_items_batch(&batch).unwrap();

        assert_eq!(tmdb_rows(&db), [("agree".into(), "Movie".into(), 100)]);
        assert_eq!(db.find_item_by_tmdb("movie", 100).as_deref(), Some("agree"));
        for (media_type, tmdb_id) in [
            ("movie", 101),
            ("movie", 555),
            ("tv", 555),
            ("movie", 556),
            ("movie", 557),
            ("movie", 558),
        ] {
            assert_eq!(db.find_item_by_tmdb(media_type, tmdb_id), None);
        }
        for (media_type, id) in [("movie", "ep"), ("movie", "season"), ("movie", "video")] {
            assert_eq!(db.verify_local_item_id(id, media_type), None);
        }

        // A later malformed provider value removes the previously valid mapping.
        db.upsert_items_batch(&[tmdb_item("agree", "Movie", "not-a-number")])
            .unwrap();
        assert!(tmdb_rows(&db).is_empty());
        assert_eq!(db.find_item_by_tmdb("movie", 100), None);
    }

    #[test]
    fn tmdb_identity_collisions_need_a_supplied_exact_candidate() {
        let mut db = Db::open_in_memory().unwrap();
        let mut named = tmdb_item("named", "Movie", "42");
        named.name = "Named Film".into();
        named.production_year = Some(2020);
        db.upsert_items_batch(&[
            tmdb_item("m1", "Movie", "603"),
            tmdb_item("m2", "Movie", "603"),
            tmdb_item("s1", "Series", "603"),
            tmdb_item("other", "Movie", "999"),
            item("plain", "Movie"),
            named,
        ])
        .unwrap();

        // Batch lookups dedupe pairs and carry local hydration metadata.
        assert_eq!(
            db.find_items_by_tmdb(&[("movie", 42), ("movie", 42), ("tv", 42), ("bad", 42)]),
            [LocalTmdbMatch {
                media_type: "movie".into(),
                tmdb_id: 42,
                item_id: "named".into(),
                name: "Named Film".into(),
                production_year: Some(2020),
            }]
        );

        // Cross-type collisions stay separate: movie sees the two movies, tv the series.
        assert_eq!(db.find_item_by_tmdb("movie", 603), None);
        assert_eq!(db.find_item_by_tmdb("tv", 603).as_deref(), Some("s1"));
        assert_eq!(db.resolve_local_id("movie", 603, None), None);
        assert_eq!(
            db.resolve_local_id("movie", 603, Some("m1")).as_deref(),
            Some("m1")
        );
        assert_eq!(
            db.resolve_local_id("movie", 603, Some("m2")).as_deref(),
            Some("m2")
        );
        // A stale or cross-type candidate cannot break or win the ambiguity.
        assert_eq!(db.resolve_local_id("movie", 603, Some("other")), None);
        assert_eq!(db.resolve_local_id("movie", 603, Some("s1")), None);
        assert_eq!(db.resolve_local_id("movie", 603, Some("")), None);

        // Once unique, stale candidates are ignored instead of trusted.
        db.upsert_items_batch(&[tmdb_item("m2", "Movie", "604")])
            .unwrap();
        assert_eq!(db.find_item_by_tmdb("movie", 603).as_deref(), Some("m1"));
        assert_eq!(
            db.resolve_local_id("movie", 603, None).as_deref(),
            Some("m1")
        );
        assert_eq!(
            db.resolve_local_id("movie", 603, Some("m1")).as_deref(),
            Some("m1")
        );
        assert_eq!(
            db.resolve_local_id("movie", 603, Some("other")).as_deref(),
            Some("m1")
        );
        assert_eq!(
            db.resolve_local_id("movie", 603, Some("s1")).as_deref(),
            Some("m1")
        );

        for media_type in ["", "Movie", "series", "MOVIE", " tv"] {
            assert_eq!(db.resolve_local_id(media_type, 603, Some("m1")), None);
            assert_eq!(db.find_item_by_tmdb(media_type, 603), None);
            assert_eq!(db.verify_local_item_id("m1", media_type), None);
        }
        assert_eq!(db.find_item_by_tmdb("movie", 0), None);
        assert_eq!(db.find_item_by_tmdb("movie", -1), None);
        assert_eq!(db.resolve_local_id("tv", -1, Some("s1")), None);

        // Verification requires a locally present typed identity entry.
        assert_eq!(
            db.verify_local_item_id("m1", "movie").as_deref(),
            Some("m1")
        );
        assert_eq!(db.verify_local_item_id("s1", "tv").as_deref(), Some("s1"));
        assert_eq!(db.verify_local_item_id("s1", "movie"), None);
        assert_eq!(db.verify_local_item_id("m1", "tv"), None);
        assert_eq!(
            db.verify_local_item_id("plain", "movie").as_deref(),
            Some("plain")
        );
        assert_eq!(
            db.verify_local_item_id("other", "movie").as_deref(),
            Some("other")
        );
        assert_eq!(db.verify_local_item_id("missing", "movie"), None);
        assert_eq!(db.verify_local_item_id("", "movie"), None);
    }

    #[test]
    fn tmdb_identity_backfill_is_one_time_transactional_and_cascades() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.get_meta("item_tmdb_backfilled").as_deref(), Some("1"));

        // Simulate a legacy database: clear the marker/table and store payload-only items.
        db.conn.execute("DELETE FROM item_tmdb", []).unwrap();
        db.conn
            .execute("DELETE FROM meta WHERE key='item_tmdb_backfilled'", [])
            .unwrap();
        raw_item_sql(
            &db,
            "movie",
            "Movie",
            r#"{"provider_ids":{"Tmdb":" 603 "}}"#,
        );
        raw_item_sql(&db, "show", "Series", r#"{"provider_ids":{"tmdb":"1399"}}"#);
        raw_item_sql(
            &db,
            "conflict",
            "Movie",
            r#"{"provider_ids":{"Tmdb":"10","TMDB":"11"}}"#,
        );
        raw_item_sql(
            &db,
            "malformed",
            "Movie",
            r#"{"provider_ids":{"Tmdb":"-4"}}"#,
        );
        raw_item_sql(
            &db,
            "episode",
            "Episode",
            r#"{"provider_ids":{"Tmdb":"603"}}"#,
        );
        raw_item_sql(&db, "corrupt", "Movie", "{");
        raw_item_sql(&db, "missing", "Movie", r#"{"name":"No ids"}"#);
        raw_item_sql(
            &db,
            "wrongtype",
            "Movie",
            r#"{"provider_ids":{"Tmdb":603}}"#,
        );

        db.backfill_item_tmdb().unwrap();
        assert_eq!(db.get_meta("item_tmdb_backfilled").as_deref(), Some("1"));
        assert_eq!(
            tmdb_rows(&db),
            [
                ("movie".into(), "Movie".into(), 603),
                ("show".into(), "Series".into(), 1399)
            ]
        );
        assert_eq!(db.find_item_by_tmdb("movie", 603).as_deref(), Some("movie"));
        assert_eq!(db.find_item_by_tmdb("tv", 1399).as_deref(), Some("show"));
        // The episode's TMDB id does not leak into its series type.
        assert_eq!(db.find_item_by_tmdb("tv", 603), None);

        // The marker makes the backfill one-time.
        raw_item_sql(&db, "later", "Movie", r#"{"provider_ids":{"Tmdb":"77"}}"#);
        db.backfill_item_tmdb().unwrap();
        assert_eq!(db.find_item_by_tmdb("movie", 77), None);

        // A failing pass rolls back rows and marker together, preserving the prior table.
        db.conn
            .execute("DELETE FROM meta WHERE key='item_tmdb_backfilled'", [])
            .unwrap();
        db.conn
            .execute_batch(
                "CREATE TRIGGER reject_boom BEFORE INSERT ON item_tmdb
                 WHEN NEW.item_id = 'boom' BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
        raw_item_sql(&db, "boom", "Movie", r#"{"provider_ids":{"Tmdb":"88"}}"#);
        assert!(db.backfill_item_tmdb().is_err());
        assert_eq!(db.get_meta("item_tmdb_backfilled"), None);
        assert_eq!(
            tmdb_rows(&db),
            [
                ("movie".into(), "Movie".into(), 603),
                ("show".into(), "Series".into(), 1399)
            ]
        );
        db.conn.execute_batch("DROP TRIGGER reject_boom").unwrap();
        db.backfill_item_tmdb().unwrap();
        assert_eq!(db.get_meta("item_tmdb_backfilled").as_deref(), Some("1"));
        assert_eq!(db.find_item_by_tmdb("movie", 77).as_deref(), Some("later"));
        assert_eq!(db.find_item_by_tmdb("movie", 88).as_deref(), Some("boom"));
        assert_eq!(db.find_item_by_tmdb("movie", 603).as_deref(), Some("movie"));

        // Deleting an item cascades its identity row.
        db.conn
            .execute("DELETE FROM items WHERE id='movie'", [])
            .unwrap();
        assert_eq!(db.find_item_by_tmdb("movie", 603), None);
        assert_eq!(db.verify_local_item_id("movie", "movie"), None);
        assert!(!tmdb_rows(&db).iter().any(|(id, _, _)| id == "movie"));
    }

    fn request_row(
        id: i64,
        media_type: &str,
        tmdb_id: i64,
        created_at: Option<&str>,
    ) -> SeerrRequestItem {
        SeerrRequestItem {
            id,
            media_type: media_type.into(),
            tmdb_id,
            title: format!("{media_type} #{tmdb_id}"),
            year: None,
            poster_path: None,
            request_status: 1,
            media_status: None,
            requested_by: None,
            requested_by_id: Some(7),
            created_at: created_at.map(Into::into),
            seasons: Vec::new(),
            jellyfin_media_id: None,
            download_progress: None,
            download_eta: None,
            can_remove: true,
        }
    }

    #[test]
    fn favorites_update_both_columns_and_filter_shelves() {
        let mut db = Db::open_in_memory().unwrap();
        let mut first = item("m1", "Movie");
        first.library_id = Some("lib".into());
        first.date_created = Some("2024-01-01".into());
        let mut second = item("m2", "Movie");
        second.library_id = Some("lib".into());
        second.date_created = Some("2024-02-01".into());
        let mut ep = item("e1", "Episode");
        ep.library_id = Some("lib".into());
        ep.date_created = Some("2024-03-01".into());
        db.upsert_items_batch(&[first, second, ep]).unwrap();

        assert!(db.set_favorite("m1", true).unwrap());
        assert!(db.set_favorite("m1", true).unwrap());
        // Brief column and full payload stay in agreement.
        let stored = db.get_item("m1").unwrap().unwrap();
        assert!(stored.is_favorite);
        assert!(stored_payload(&db, "m1").contains("\"is_favorite\":true"));
        assert_eq!(db.favorite_items(10).unwrap().len(), 1);
        assert_eq!(ids(&db.favorite_items(10).unwrap()), ["m1"]);
        assert_eq!(
            ids(&db.library_items("lib", false, true, "name", None).unwrap()),
            ["m1"]
        );

        db.set_favorite("m2", true).unwrap();
        assert_eq!(
            ids(&db
                .library_items("lib", false, true, "recent", None)
                .unwrap()),
            ["m2", "m1"]
        );
        assert_eq!(
            ids(&db.library_items("lib", true, true, "name", None).unwrap()),
            ["m1", "m2"]
        );
        assert_eq!(ids(&db.favorite_items(10).unwrap()), ["m2", "m1"]);
        assert_eq!(db.home_payload(false).unwrap().favorites.len(), 2);

        db.set_favorite("m2", false).unwrap();
        assert_eq!(ids(&db.favorite_items(10).unwrap()), ["m1"]);
        assert!(!db.load_in_order(&["m2"]).unwrap()[0].is_favorite);
        assert!(!db.set_favorite("missing", true).unwrap());
    }

    #[test]
    fn request_shelf_matches_unwatched_local_items_newest_first_deduped() {
        let mut db = Db::open_in_memory().unwrap();
        let with_tmdb = |id: &str, item_type: &str, tmdb: &str| {
            let mut m = item(id, item_type);
            m.provider_ids = [("Tmdb".into(), tmdb.into())].into();
            m
        };
        let mut watched = with_tmdb("watched", "Movie", "20");
        watched.played = true;
        let mut fav = with_tmdb("fav", "Movie", "60");
        fav.is_favorite = true;
        db.upsert_items_batch(&[
            with_tmdb("a", "Movie", "10"),
            watched,
            with_tmdb("c", "Movie", "30"),
            with_tmdb("d", "Series", "40"),
            fav,
            item("ep", "Episode"),
        ])
        .unwrap();

        let rows = vec![
            request_row(1, "movie", 10, Some("2024-01-01T00:00:00Z")),
            request_row(2, "movie", 20, Some("2024-01-06T00:00:00Z")),
            request_row(3, "movie", 30, Some("2024-01-02T00:00:00Z")),
            request_row(4, "movie", 30, Some("2024-01-05T00:00:00Z")),
            request_row(5, "tv", 40, Some("2024-01-04T00:00:00Z")),
            request_row(6, "movie", 999, Some("2024-01-07T00:00:00Z")),
            request_row(7, "movie", 60, None),
        ];
        assert_eq!(
            ids(&db.request_shelf(&rows).unwrap()),
            ["c", "d", "a", "fav"]
        );

        let many: Vec<MediaItem> = (0..15)
            .map(|n| with_tmdb(&format!("m{n:02}"), "Movie", &format!("{}", 100 + n)))
            .collect();
        db.upsert_items_batch(&many).unwrap();
        let requests: Vec<SeerrRequestItem> = (0..15)
            .map(|n| {
                request_row(
                    100 + n,
                    "movie",
                    100 + n,
                    Some(&format!("2024-04-{:02}T00:00:00Z", n + 1)),
                )
            })
            .collect();
        assert_eq!(db.request_shelf(&requests).unwrap().len(), 12);
    }

    /// `cargo test --release -p runefind --lib db::tests::bench -- --ignored --nocapture`
    #[test]
    #[ignore = "timing depends on the machine"]
    fn bench_sync_of_1167_items() {
        let dir = temp_dir();
        let mut db = Db::open(&dir.join("db.sqlite")).unwrap();
        let mut items: Vec<MediaItem> = (0..1167)
            .map(|n| {
                let mut e = episode(&format!("item{n:028}"), Some(n / 24 % 8), n % 24);
                e.name = format!("Episode {n} of the long journey");
                e.series_id = Some(format!("series{}", n / 48));
                e.series_name = Some(format!("Series number {}", n / 48));
                e.overview = Some(format!("Word{n} drifts through a quiet harbour. ").repeat(12));
                e.genres = vec!["Drama".into(), "Adventure".into()];
                e.studios = vec![format!("Studio {}", n % 40)];
                e.people = (0..20)
                    .map(|p| PersonCredit {
                        id: format!("p{p}"),
                        name: format!("Person{} Surname{p}", (n * 7 + p) % 900),
                        role: Some("Role".into()),
                        kind: "Actor".into(),
                    })
                    .collect();
                e.streams = vec![Default::default(); 8];
                e
            })
            .collect();
        let mut run = |label: &str, items: &[MediaItem]| {
            let start = std::time::Instant::now();
            db.upsert_items_batch(items).unwrap();
            let took = start.elapsed();
            println!("{label}: {took:?}");
            assert!(took.as_millis() < 300, "{label} took {took:?}");
        };
        run("initial insert", &items);
        run("unchanged resync", &items);
        items.iter_mut().for_each(|i| i.position_secs += 30.0);
        run("progress-only resync", &items);
        items.iter_mut().for_each(|i| i.name.push_str(" redux"));
        run("every title changed", &items);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
