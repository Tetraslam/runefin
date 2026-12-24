use std::sync::Arc;

use anyhow::Result;
use serde_json::json;

use crate::AppState;

/// Performs a full catalog sync from Jellyfin into local SQLite + FTS5,
/// reconciles any offline pending progress first, and pre-warms the top Continue Watching items.
pub async fn sync_all(state: Arc<AppState>) -> Result<usize> {
    let (jf, user_id) = state.client_and_user().await?;

    // 1. Flush any offline progress mutations recorded while disconnected.
    let pending = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.take_pending_progress().unwrap_or_default()
    };
    for (item_id, pos, played) in pending {
        let ok = if let Some(p) = played {
            jf.set_played(&user_id, &item_id, p).await.is_ok()
        } else {
            jf.report_playing_stopped(&item_id, pos).await.is_ok()
        };
        if ok && let Ok(db) = state.db.lock() {
            let _ = db.clear_pending_progress(&item_id);
        }
    }

    // 2. Sync views & all items across Movies, Shows, YouTube.
    let views = jf.user_views(&user_id).await?;
    {
        let mut db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.replace_libraries(&views)?;
    }

    let mut total_items = 0usize;
    for lib in &views {
        let items = jf.fetch_library_items(&user_id, lib).await?;
        total_items += items.len();
        let mut db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.upsert_items_batch(&items)?;
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.set_meta("last_sync_epoch_ms", &now_ms.to_string())?;
    }

    state.emit(
        "sync.updated",
        json!({ "items": total_items, "libraries": views.len(), "ts_ms": now_ms }),
    );

    // 3. Background pre-warm top 2 continue-watching / next-up items so clicking play is instant.
    let prewarm_ids: Vec<String> = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut ids = Vec::new();
        if let Ok(cw) = db.continue_watching(2) {
            ids.extend(cw.into_iter().map(|i| i.id));
        }
        if ids.len() < 2
            && let Ok(nu) = db.next_up(2 - ids.len())
        {
            ids.extend(nu.into_iter().map(|i| i.id));
        }
        ids
    };
    for id in prewarm_ids {
        let st = state.clone();
        tokio::spawn(async move {
            if let Err(e) = crate::proxy::prewarm_item(st, id.clone()).await {
                tracing::debug!(item_id = %id, error = %e, "background prewarm skipped");
            }
        });
    }

    Ok(total_items)
}

/// Ensures an artwork image (`Primary`, `Backdrop`, `Thumb`) is cached on disk at exact pixel dimensions.
pub async fn ensure_artwork(
    state: &AppState,
    item_id: &str,
    kind: &str,
    max_width: u32,
) -> Result<std::path::PathBuf> {
    let safe_id: String = item_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_kind = match kind.to_ascii_lowercase().as_str() {
        "backdrop" => "Backdrop",
        "thumb" => "Thumb",
        "logo" => "Logo",
        _ => "Primary",
    };
    let file_path = state
        .artwork_dir
        .join(format!("{safe_id}_{safe_kind}_{max_width}.jpg"));
    if file_path.exists() {
        return Ok(file_path);
    }

    let tag = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.get_item(item_id)?.and_then(|it| match safe_kind {
            "Backdrop" => it.backdrop_image_tag,
            "Thumb" => it.thumb_image_tag,
            _ => it.primary_image_tag.or(it.series_primary_image_tag),
        })
    };

    let (jf, _) = state.client_and_user().await?;
    let bytes = jf
        .download_image_bytes(item_id, safe_kind, max_width, None, tag.as_deref())
        .await?;
    let tmp = file_path.with_extension("jpg.tmp");
    tokio::fs::write(&tmp, &bytes).await?;
    tokio::fs::rename(&tmp, &file_path).await?;
    Ok(file_path)
}
