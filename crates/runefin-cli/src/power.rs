//! Power-user verbs: live tracks, stats, capture, library flags and ecosystem triggers.

use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

/// The app republishes a playing snapshot about twice a second.
const STALE_AFTER_MS: i64 = 5_000;

pub(super) async fn tracks(api: &Api, j: bool) -> Result<()> {
    let playback = active_playback(api).await?;
    let out = json!({
        "item_id": playback["item_id"],
        "title": playback["title"],
        "stale": stale(&playback),
        "secondary_subtitle_index": playback["secondary_subtitle_index"],
        "tracks": playback["tracks"].as_array().context("runefind sent no track list")?,
    });
    emit(j, &out, |v| {
        println!("{}", text(&v["title"]));
        warn_if_stale(v);
        let tracks = v["tracks"].as_array().map_or(&[][..], Vec::as_slice);
        if tracks.is_empty() {
            println!("  no tracks reported by the player");
        }
        for track in tracks {
            println!(
                "{}",
                track_line(track, v["secondary_subtitle_index"].as_i64())
            );
        }
    });
    Ok(())
}

/// Queues every episode of a season. `series_id` must already be resolved.
pub(super) async fn season(api: &Api, j: bool, series_id: &str, number: i32) -> Result<()> {
    anyhow::ensure!(number >= 0, "season number must be 0 (specials) or higher");
    let res = api
        .post(
            &format!(
                "/downloads/season/{}/{number}",
                urlencoding::encode(series_id)
            ),
            json!({}),
        )
        .await?;
    let count = queued_count(&res).context("missing season queue result")?;
    emit(j, &res, |v| {
        println!(
            "season {number}: {count} episodes queued, {} skipped",
            v_len(&v["skipped"])
        );
    });
    let failed = v_len(&res["failed"]);
    anyhow::ensure!(failed == 0, "{failed} episodes could not be queued");
    anyhow::ensure!(res["ok"] != false, "season queue request rejected");
    Ok(())
}

/// Sets the `played` or `favorite` flag. This is a set, never a toggle.
pub(super) async fn flag(api: &Api, j: bool, id: &str, field: &str, value: bool) -> Result<()> {
    let label = match (field, value) {
        ("played", true) => "played",
        ("played", false) => "unwatched",
        ("favorite", true) => "favorite",
        ("favorite", false) => "not favorite",
        _ => anyhow::bail!("unknown item flag '{field}'"),
    };
    let res = api
        .post(
            &format!("/items/{}/{field}", urlencoding::encode(id)),
            json!({ "value": value }),
        )
        .await?;
    anyhow::ensure!(res["ok"] == true, "item update not acknowledged");
    emit(j, &res, |_| println!("requested {label} for {id}"));
    Ok(())
}

pub(super) async fn stats(api: &Api, j: bool) -> Result<()> {
    let libraries = api.get("/libraries").await?;
    let downloads = api.get("/downloads").await?;
    let playback = api.get("/playback").await?;
    let libs = libraries
        .as_array()
        .context("runefind sent no library list")?;
    let jobs = downloads
        .as_array()
        .context("runefind sent no download list")?;
    let done: Vec<_> = jobs.iter().filter(|d| d["status"] == "completed").collect();
    let active = playback["active"]
        .as_bool()
        .context("runefind sent no playback state")?;

    let out = json!({
        "libraries": libs,
        "total_items": libs.iter().filter_map(|l| l["item_count"].as_i64()).sum::<i64>(),
        "downloads": {
            "total": jobs.len(),
            "completed": done.len(),
            "completed_bytes": done.iter().filter_map(|d| d["bytes_downloaded"].as_u64()).sum::<u64>(),
        },
        "playback": active.then(|| json!({
            "item_id": playback["item_id"],
            "title": playback["title"],
            "paused": playback["paused"],
            "stale": stale(&playback),
            "position_secs": playback["position_secs"],
            "duration_secs": playback["duration_secs"],
            "backend": playback["backend"],
            "hwdec": playback["hwdec"],
            "gpu_pass_us": playback["gpu_pass_us"],
            "cache_ahead_secs": playback["cache_ahead_secs"],
            "stats": playback["stats"],
        })),
    });
    emit(j, &out, print_stats);
    Ok(())
}

/// Asks the app for a capture. The app does not report back, so this only confirms the request.
pub(super) async fn screenshot(api: &Api, j: bool, with_subs: bool, zipline: bool) -> Result<()> {
    let playback = active_playback(api).await?;
    anyhow::ensure!(
        !stale(&playback),
        "playback snapshot is stale; capture not requested"
    );
    control::dispatch(
        api,
        j,
        json!({ "cmd": "screenshot", "with_subs": with_subs, "upload_zipline": zipline }),
        false,
    )
    .await
}

pub(super) async fn bazarr(api: &Api, j: bool, id: &str) -> Result<()> {
    let res = api
        .post(
            &format!("/bazarr/search/{}", urlencoding::encode(id)),
            json!({}),
        )
        .await?;
    anyhow::ensure!(
        res["ok"] == true && res["queued"] == true,
        "Bazarr queue request not confirmed"
    );
    emit(j, &res, |_| {
        println!("Bazarr accepted a subtitle search for {id}; it does not report the outcome");
    });
    Ok(())
}

pub(super) async fn password(api: &Api, j: bool, id: &str, password: &str) -> Result<()> {
    anyhow::ensure!(!password.trim().is_empty(), "password must not be blank");
    let res = api
        .post(
            &format!("/admin/users/{}/password", urlencoding::encode(id)),
            json!({ "password": password }),
        )
        .await?;
    anyhow::ensure!(res["ok"] == true, "password reset not confirmed");
    emit(j, &json!({"ok":true}), |_| {
        println!("password reset for {id}; their devices are signed out");
    });
    Ok(())
}

/// No flags fetches history into the local review. `dry_run` previews, even alongside `apply`.
/// `apply` alone writes to MyAnimeList.
pub(super) async fn mal(api: &Api, j: bool, apply: bool, dry_run: bool) -> Result<()> {
    let writes = apply && !dry_run;
    let res = api.post("/mal/sync", mal_body(apply, dry_run)).await;
    let res = if writes {
        res.context("MAL apply did not confirm; check MyAnimeList before retrying")?
    } else {
        res?
    };
    let mut res = res;
    anyhow::ensure!(res["ok"] == true, "mal-sync did not confirm the request");
    if (writes && res["applied"] != true) || (!writes && res["applied"] == true) {
        anyhow::bail!(
            "daemon did not confirm the requested mode; check MyAnimeList before retrying"
        );
    }
    res["mode"] = json!(if writes {
        "apply"
    } else if dry_run {
        "preview"
    } else {
        "fetch"
    });
    emit(j, &res, |v| {
        println!(
            "{}",
            match (writes, dry_run) {
                (true, _) => "mal-sync apply:",
                (_, true) => "mal-sync preview (nothing is written to MyAnimeList):",
                _ => "mal-sync fetch (updates the local review only):",
            }
        );
        println!("{}", text(&v["output"]));
    });
    Ok(())
}

/// `apply: false` always fetches in the daemon, so a preview has to be `apply` plus `dry_run`.
fn mal_body(apply: bool, dry_run: bool) -> Value {
    json!({ "apply": apply || dry_run, "dry_run": dry_run })
}

async fn active_playback(api: &Api) -> Result<Value> {
    let playback = api.get("/playback").await?;
    anyhow::ensure!(
        playback["active"].as_bool().unwrap_or(false),
        "nothing is playing in runefin"
    );
    Ok(playback)
}

pub(super) fn stale(playback: &Value) -> bool {
    playback["stale"] == true || playback["ui_connected"] == false || is_stale(playback, now_ms())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Paused snapshots may legitimately be old, so only a playing one can be called stale.
fn is_stale(playback: &Value, now: i64) -> bool {
    playback["paused"] != true
        && playback["updated_at_ms"]
            .as_i64()
            .is_some_and(|updated| now.saturating_sub(updated) > STALE_AFTER_MS)
}

fn warn_if_stale(v: &Value) {
    if v["stale"] == true {
        println!("  (stale: the player has stopped reporting)");
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn v_len(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

/// Accepts a bare job list, or an object holding a list or count under `queued`.
fn queued_count(v: &Value) -> Option<usize> {
    let queued = v.get("queued").unwrap_or(v);
    queued
        .as_array()
        .map(Vec::len)
        .or_else(|| queued.as_u64().and_then(|n| usize::try_from(n).ok()))
}

fn track_line(track: &Value, secondary: Option<i64>) -> String {
    let selected = track["selected"] == true;
    let id = track["id"].as_i64().unwrap_or(0);
    let or_dash = |key: &str| track[key].as_str().unwrap_or("-").to_string();
    let mut line = format!(
        "  {} {:5}  #{:<3} {:4} {:10} {}",
        if selected { "●" } else { " " },
        or_dash("kind"),
        id,
        or_dash("lang"),
        or_dash("codec"),
        text(&track["title"]),
    );
    for (key, label) in [
        ("external", "external"),
        ("is_forced", "forced"),
        ("is_default", "default"),
    ] {
        if track[key] == true {
            line.push_str(&format!(" [{label}]"));
        }
    }
    if selected && track["kind"] == "sub" && secondary == Some(id) {
        line.push_str(" [secondary]");
    }
    line.trim_end().to_string()
}

fn print_stats(v: &Value) {
    println!("library: {} items", v["total_items"]);
    for lib in v["libraries"].as_array().into_iter().flatten() {
        println!(
            "  {:6}  {}",
            lib["item_count"].as_i64().unwrap_or(0),
            text(&lib["name"])
        );
    }
    let downloads = &v["downloads"];
    println!(
        "downloads: {} of {} complete ({:.1} GiB)",
        downloads["completed"],
        downloads["total"],
        downloads["completed_bytes"].as_u64().unwrap_or(0) as f64 / f64::from(1 << 30)
    );
    let pb = &v["playback"];
    if pb.is_null() {
        println!("playback: idle");
        return;
    }
    println!(
        "playback: {} {} ({} / {})",
        if pb["paused"] == true {
            "paused"
        } else {
            "playing"
        },
        text(&pb["title"]),
        format_duration(pb["position_secs"].as_f64().unwrap_or(0.0)),
        format_duration(pb["duration_secs"].as_f64().unwrap_or(0.0)),
    );
    warn_if_stale(pb);
    let s = &pb["stats"];
    println!(
        "  video: {} {} {:.3} fps, {} kbps, {} dropped",
        text(&s["video_codec"]),
        text(&s["video_dims"]),
        s["fps"].as_f64().unwrap_or(0.0),
        s["bitrate_kbps"].as_u64().unwrap_or(0),
        s["dropped_frames"].as_i64().unwrap_or(0),
    );
    println!(
        "  gpu: {} us/pass, hwdec {}, {} {}",
        pb["gpu_pass_us"].as_u64().unwrap_or(0),
        text(&pb["hwdec"]),
        text(&pb["backend"]),
        text(&s["dmabuf_format"]),
    );
    println!(
        "  cache: {:.1} s ahead, {:.1} MiB",
        pb["cache_ahead_secs"].as_f64().unwrap_or(0.0),
        s["cache_mib"].as_f64().unwrap_or(0.0),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mal_only_writes_on_plain_apply() {
        for (apply, dry_run, sent) in [
            (false, false, (false, false)),
            (false, true, (true, true)),
            (true, true, (true, true)),
            (true, false, (true, false)),
        ] {
            let body = mal_body(apply, dry_run);
            assert_eq!(body, json!({ "apply": sent.0, "dry_run": sent.1 }));
        }
    }

    #[test]
    fn track_lines_mark_active_external_and_secondary() {
        let track = json!({
            "id": 4, "kind": "sub", "lang": "eng", "codec": "subrip",
            "title": "Signs", "external": true, "selected": true,
        });
        let line = track_line(&track, Some(4));
        assert!(line.contains('●') && line.contains("#4") && line.contains("eng"));
        assert!(line.ends_with("Signs [external] [secondary]"));
        assert!(!track_line(&track, Some(2)).contains("secondary"));
        assert!(!track_line(&json!({ "id": 1, "kind": "audio" }), None).contains('●'));
    }

    #[test]
    fn stale_applies_only_while_playing() {
        assert!(is_stale(
            &json!({ "paused": false, "updated_at_ms": 0 }),
            6_000
        ));
        assert!(!is_stale(
            &json!({ "paused": false, "updated_at_ms": 5_000 }),
            6_000
        ));
        assert!(!is_stale(
            &json!({ "paused": true, "updated_at_ms": 0 }),
            6_000
        ));
    }

    #[test]
    fn season_reply_shapes() {
        assert_eq!(queued_count(&json!([{}, {}])), Some(2));
        assert_eq!(queued_count(&json!({ "queued": ["a"] })), Some(1));
        assert_eq!(queued_count(&json!({ "queued": 3 })), Some(3));
        assert_eq!(queued_count(&json!({ "ok": true })), None);
    }
}
