//! Ecosystem integrations tailored to `tetrapod` and Shresht's local tools:
//! - SponsorBlock segment lookup for Pinchflat YouTube archives
//! - Seerr search & media requests
//! - Bazarr subtitle search trigger
//! - `mal-sync` integration
//! - `[` / `]` sakuga clip export (`ffmpeg`) + `zipline` upload

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::config::EcosystemConfig;
use crate::models::{ClipExportResult, MediaItem, MediaSegment, SeerrSearchResult};

/// Extracts an 11-character YouTube video ID from Pinchflat filenames or provider IDs.
/// Pinchflat commonly names files like `Title [dQw4w9WgXcQ].mkv` or stores `YouTube` in ProviderIds.
pub fn extract_youtube_id(item: &MediaItem) -> Option<String> {
    for key in ["YouTube", "youtube", "yt"] {
        if let Some(v) = item.provider_ids.get(key)
            && is_valid_yt_id(v)
        {
            return Some(v.clone());
        }
    }
    let candidates = [item.path.as_deref(), Some(item.name.as_str())];
    for text in candidates.into_iter().flatten() {
        // Look for `[XXXXXXXXXXX]` bracketed YouTube IDs (Pinchflat / yt-dlp standard).
        let bytes = text.as_bytes();
        for i in 0..bytes.len() {
            if bytes[i] == b'[' && i + 12 < bytes.len() && bytes[i + 12] == b']' {
                let slice = &text[i + 1..i + 12];
                if is_valid_yt_id(slice) {
                    return Some(slice.to_string());
                }
            }
        }
    }
    None
}

fn is_valid_yt_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Fetches SponsorBlock skip segments for a YouTube video ID.
pub async fn fetch_sponsorblock_segments(video_id: &str) -> Vec<MediaSegment> {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    else {
        return Vec::new();
    };
    let url = format!(
        "https://sponsor.ajay.app/api/skipSegments?videoID={}&categories=[\"sponsor\",\"selfpromo\",\"interaction\",\"intro\",\"outro\"]",
        urlencoding::encode(video_id)
    );
    let Ok(resp) = client.get(&url).send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(val) = resp.json::<Value>().await else {
        return Vec::new();
    };
    val.as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|seg| {
            let pair = seg.get("segment")?.as_array()?;
            let start = pair.first()?.as_f64()?;
            let end = pair.get(1)?.as_f64()?;
            let cat = seg.get("category")?.as_str()?;
            let uuid = seg.get("UUID").and_then(Value::as_str).unwrap_or("");
            let kind = match cat {
                "sponsor" => "Sponsor",
                "selfpromo" => "SelfPromo",
                "interaction" => "Interaction",
                "intro" => "Intro",
                "outro" => "Outro",
                other => other,
            };
            Some(MediaSegment {
                id: format!("sb-{uuid}"),
                kind: kind.into(),
                start_secs: start,
                end_secs: end,
                source: "sponsorblock".into(),
            })
        })
        .collect()
}

/// Searches Seerr (`seerr.tetraslam.world`) for missing movies/shows.
pub async fn seerr_search(cfg: &EcosystemConfig, query: &str) -> Result<Vec<SeerrSearchResult>> {
    let base = cfg
        .seerr_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("seerr_url not configured"))?
        .trim_end_matches('/');
    let key = resolve_optional_key(
        cfg.seerr_api_key.as_deref(),
        "SEERR_API_KEY",
        "op://Agents/SEERR_API_KEY/credential",
    )
    .ok_or_else(|| anyhow::anyhow!("no Seerr API key configured (SEERR_API_KEY or opa)"))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let url = format!("{base}/api/v1/search?query={}", urlencoding::encode(query));
    let resp = client
        .get(&url)
        .header("X-Api-Key", key)
        .send()
        .await?
        .error_for_status()?;
    let val: Value = resp.json().await?;
    let results = val
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    Ok(results
        .iter()
        .filter_map(|r| {
            let media_type = r.get("mediaType")?.as_str()?.to_string();
            if media_type != "movie" && media_type != "tv" {
                return None;
            }
            let id = r.get("id")?.as_i64()?;
            let title = r
                .get("title")
                .or_else(|| r.get("name"))
                .and_then(Value::as_str)?
                .to_string();
            let date = r
                .get("releaseDate")
                .or_else(|| r.get("firstAirDate"))
                .and_then(Value::as_str)
                .map(|d| d.chars().take(4).collect::<String>());
            let status = r
                .get("mediaInfo")
                .and_then(|m| m.get("status"))
                .and_then(Value::as_i64)
                .map(|code| match code {
                    2 => "Pending",
                    3 => "Processing",
                    4 => "Partially Available",
                    5 => "Available",
                    _ => "Unknown",
                })
                .map(ToString::to_string);
            Some(SeerrSearchResult {
                id,
                media_type,
                title,
                year: date,
                overview: r
                    .get("overview")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                poster_path: r
                    .get("posterPath")
                    .and_then(Value::as_str)
                    .map(|p| format!("https://image.tmdb.org/t/p/w342{p}")),
                status,
            })
        })
        .collect())
}

pub async fn seerr_request(cfg: &EcosystemConfig, media_type: &str, tmdb_id: i64) -> Result<Value> {
    let base = cfg
        .seerr_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("seerr_url not configured"))?
        .trim_end_matches('/');
    let key = resolve_optional_key(
        cfg.seerr_api_key.as_deref(),
        "SEERR_API_KEY",
        "op://Agents/SEERR_API_KEY/credential",
    )
    .ok_or_else(|| anyhow::anyhow!("no Seerr API key configured"))?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let mut payload = json!({
        "mediaType": media_type,
        "mediaId": tmdb_id,
    });
    if media_type == "tv" {
        payload["seasons"] = json!("all");
    }
    let resp = client
        .post(format!("{base}/api/v1/request"))
        .header("X-Api-Key", key)
        .json(&payload)
        .send()
        .await?
        .error_for_status()?;
    Ok(resp.json().await?)
}

/// Triggers a `mal-sync` fetch or apply in Shresht's `~/Programming/mal-sync` repo.
pub fn run_mal_sync(cfg: &EcosystemConfig, apply: bool) -> Result<String> {
    let dir = cfg
        .mal_sync_dir
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("mal_sync_dir not configured"))?;
    if !dir.exists() {
        anyhow::bail!("mal-sync directory not found at {}", dir.display());
    }
    let args: Vec<&str> = if apply {
        vec!["run", "mal-sync", "apply", "review.json", "--dry-run"]
    } else {
        vec!["run", "mal-sync", "fetch", "--source", "jellyfin"]
    };
    let out = Command::new("uv")
        .args(&args)
        .current_dir(dir)
        .output()
        .context("invoke uv run mal-sync")?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        anyhow::bail!("mal-sync exited with {}: {}", out.status, combined.trim());
    }
    Ok(combined.trim().to_string())
}

/// Exports an A->B clip from a local path or direct stream URL using `ffmpeg`,
/// and optionally uploads it via `zipline` (`i.tetraslam.world`).
pub fn export_clip(
    input: &str,
    output_path: &Path,
    start_secs: f64,
    end_secs: f64,
    burn_subs: bool,
    upload_zipline: bool,
    zipline_cmd: Option<&str>,
) -> Result<ClipExportResult> {
    if end_secs <= start_secs + 0.1 {
        anyhow::bail!("clip end ({end_secs:.2}s) must be after start ({start_secs:.2}s)");
    }
    let duration = end_secs - start_secs;
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-ss",
        &format!("{start_secs:.3}"),
        "-i",
        input,
        "-t",
        &format!("{duration:.3}"),
    ]);
    if burn_subs {
        cmd.args([
            "-c:v", "libx264", "-crf", "18", "-preset", "fast", "-pix_fmt", "yuv420p", "-c:a",
            "aac", "-b:a", "192k",
        ]);
    } else {
        cmd.args([
            "-c:v", "libx264", "-crf", "18", "-preset", "fast", "-pix_fmt", "yuv420p", "-c:a",
            "aac", "-b:a", "192k", "-sn",
        ]);
    }
    cmd.arg("-movflags").arg("+faststart").arg(output_path);

    let out = cmd.output().context("invoke ffmpeg for clip export")?;
    if !out.status.success() {
        anyhow::bail!(
            "ffmpeg clip export failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .rev()
                .take(400)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        );
    }

    let bytes = std::fs::metadata(output_path)?.len();
    let mut zipline_url = None;
    if upload_zipline {
        let bin = zipline_cmd.unwrap_or("zipline");
        let zout = Command::new(bin).arg(output_path).output();
        if let Ok(z) = zout
            && z.status.success()
        {
            let u = String::from_utf8_lossy(&z.stdout).trim().to_string();
            if !u.is_empty() {
                zipline_url = Some(u);
            }
        }
    }

    Ok(ClipExportResult {
        local_path: output_path.display().to_string(),
        zipline_url,
        duration_secs: duration,
        bytes,
    })
}

fn resolve_optional_key(configured: Option<&str>, env_name: &str, opa_ref: &str) -> Option<String> {
    if let Some(k) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(k.to_string());
    }
    if let Ok(v) = std::env::var(env_name)
        && !v.trim().is_empty()
    {
        return Some(v.trim().to_string());
    }
    crate::config::read_opa_secret(opa_ref).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_pinchflat_youtube_id_from_path() {
        let item = MediaItem {
            id: "yt-1".into(),
            name: "Late night stream".into(),
            path: Some("/srv/media/library/youtube/yuyuslivestreamdiary/Season 2026/yuyu - S2026E01 - stream [dQw4w9WgXcQ].mkv".into()),
            ..Default::default()
        };
        assert_eq!(extract_youtube_id(&item).as_deref(), Some("dQw4w9WgXcQ"));
    }
}
