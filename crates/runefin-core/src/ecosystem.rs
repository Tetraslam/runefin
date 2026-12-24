//! Ecosystem integrations tailored to `tetrapod` and Shresht's local tools:
//! - SponsorBlock segment lookup for Pinchflat YouTube archives
//! - Seerr search & media requests
//! - Bazarr subtitle search trigger
//! - `mal-sync` integration
//! - `[` / `]` sakuga clip export (`ffmpeg`) + `zipline` upload

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::config::{EcosystemConfig, sanitize_url_secrets};
use crate::models::{ClipExportResult, MediaItem, MediaSegment, MediaStream, SeerrSearchResult};
use crate::tracks::TrackMap;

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

/// Runs `mal-sync` in Shresht's `~/Programming/mal-sync` repo.
///
/// `apply = false` fetches Jellyfin history into the local `review.json`; `dry_run` has no effect
/// on it. `apply = true, dry_run = true` previews the review. `apply = true, dry_run = false`
/// **writes to MyAnimeList without prompting**, so callers must have confirmed with the user.
pub fn run_mal_sync(cfg: &EcosystemConfig, apply: bool, dry_run: bool) -> Result<String> {
    let dir = cfg
        .mal_sync_dir
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("mal_sync_dir not configured"))?;
    if !dir.exists() {
        anyhow::bail!("mal-sync directory not found at {}", dir.display());
    }
    let out = Command::new("uv")
        .args(mal_sync_args(apply, dry_run))
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .context("invoke uv run mal-sync")?;
    let combined = sanitize_url_secrets(&format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    if !out.status.success() {
        anyhow::bail!("mal-sync exited with {}: {}", out.status, combined.trim());
    }
    Ok(combined.trim().to_string())
}

fn mal_sync_args(apply: bool, dry_run: bool) -> &'static [&'static str] {
    match (apply, dry_run) {
        (false, _) => &["run", "mal-sync", "fetch", "--source", "jellyfin"],
        (true, true) => &["run", "mal-sync", "apply", "review.json", "--dry-run"],
        (true, false) => &["run", "mal-sync", "apply", "review.json", "--yes"],
    }
}

/// What Bazarr should search subtitles for, in Bazarr's own (Radarr/Sonarr) ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BazarrTarget {
    Movie { radarr_id: i64 },
    Episode { series_id: i64, episode_id: i64 },
}

/// Queues an English subtitle search in Bazarr. `Ok` means the search was accepted; Bazarr gives
/// no job id and does not say whether it found anything.
pub async fn bazarr_search(cfg: &EcosystemConfig, target: BazarrTarget) -> Result<()> {
    let base = cfg
        .bazarr_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| anyhow::anyhow!("bazarr_url not configured"))?
        .trim_end_matches('/');
    let (path, ids) = match target {
        BazarrTarget::Movie { radarr_id } => ("movies", vec![("radarrid", radarr_id)]),
        BazarrTarget::Episode {
            series_id,
            episode_id,
        } => (
            "episodes",
            vec![("seriesid", series_id), ("episodeid", episode_id)],
        ),
    };
    anyhow::ensure!(
        ids.iter().all(|(_, id)| *id > 0),
        "Bazarr ids must be positive"
    );
    let configured = cfg.bazarr_api_key.clone();
    // `opa` blocks.
    let key = tokio::task::spawn_blocking(move || {
        resolve_optional_key(
            configured.as_deref(),
            "BAZARR_API_KEY",
            "op://Agents/BAZARR_API_KEY/credential",
        )
    })
    .await?
    .ok_or_else(|| anyhow::anyhow!("no Bazarr API key configured (BAZARR_API_KEY or opa)"))?;

    // Following a redirect would hand the key to the login proxy and look like success.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let resp = client
        .patch(format!("{base}/api/{path}/subtitles"))
        .header("X-API-KEY", key)
        .query(&ids)
        .query(&[("language", "en"), ("forced", "False"), ("hi", "False")])
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("reach Bazarr")?;
    let status = resp.status();
    if status.is_redirection() {
        anyhow::bail!(
            "Bazarr redirected to a login page; bazarr_url needs a route that accepts API keys"
        );
    }
    match status.as_u16() {
        204 => Ok(()),
        401 | 403 => anyhow::bail!("Bazarr rejected the API key ({status})"),
        404 => anyhow::bail!("Bazarr does not know this item ({status})"),
        _ => anyhow::bail!("unexpected Bazarr response to subtitle search ({status})"),
    }
}

/// A subtitle that can be burned into a clip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipSubtitle {
    /// Text track inside the input. `ordinal` counts embedded subtitle streams from zero
    /// (FFmpeg's `0:s:N`), so it is neither a Jellyfin index nor an mpv id.
    Embedded { ordinal: u32, codec: String },
    /// Local `.ass`, `.ssa`, `.srt` or `.vtt` file timed against the whole video.
    File(PathBuf),
}

/// Tracks resolved for [`export_clip_resolved`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClipTracks {
    /// FFmpeg `0:a:N`. `None` lets FFmpeg choose, or takes the first track when burning.
    pub audio_ordinal: Option<u32>,
    pub subtitle: Option<ClipSubtitle>,
    /// Positive shows subtitles later, as in mpv's `sub-delay`.
    pub sub_delay_secs: f64,
}

impl ClipTracks {
    /// Translates Jellyfin stream indexes for the same direct-play source. `subtitle_index` is the
    /// track to burn, or `None` for a clean clip. Errors rather than substituting another track.
    pub fn resolve(
        streams: &[MediaStream],
        audio_index: Option<i32>,
        subtitle_index: Option<i32>,
    ) -> Result<Self> {
        let ordinal = |kind: &str, index: i32| {
            TrackMap::embedded_ordinal(streams, kind, index).and_then(|n| u32::try_from(n).ok())
        };
        let audio_ordinal = audio_index
            .map(|i| {
                ordinal("Audio", i)
                    .ok_or_else(|| anyhow::anyhow!("audio track {i} is not in this file"))
            })
            .transpose()?;
        let subtitle = subtitle_index
            .map(|i| {
                let stream = streams
                    .iter()
                    .find(|s| s.index == i && s.stream_type == "Subtitle")
                    .ok_or_else(|| anyhow::anyhow!("subtitle track {i} is not in this file"))?;
                anyhow::ensure!(
                    !stream.is_external,
                    "subtitle track {i} is a sidecar; download it and pass it as ClipSubtitle::File"
                );
                require_text_codec(&stream.codec)?;
                let ordinal = ordinal("Subtitle", i)
                    .ok_or_else(|| anyhow::anyhow!("subtitle track {i} is ambiguous"))?;
                Ok(ClipSubtitle::Embedded {
                    ordinal,
                    codec: stream.codec.clone(),
                })
            })
            .transpose()?;
        Ok(Self {
            audio_ordinal,
            subtitle,
            sub_delay_secs: 0.0,
        })
    }
}

fn require_text_codec(codec: &str) -> Result<()> {
    match codec.to_ascii_lowercase().as_str() {
        "ass" | "ssa" | "subrip" | "srt" | "webvtt" | "vtt" | "mov_text" => Ok(()),
        _ => anyhow::bail!(
            "burning {codec} subtitles is not supported; pick a text track or export without subtitles"
        ),
    }
}

/// Exports an A->B clip from a local path or direct stream URL using `ffmpeg`,
/// and optionally uploads it via `zipline` (`i.tetraslam.world`).
///
/// It cannot know which subtitle is selected, so `burn_subs` is an error here rather than a clip
/// with missing subtitles. Use [`export_clip_resolved`] to burn one.
pub fn export_clip(
    input: &str,
    output_path: &Path,
    start_secs: f64,
    end_secs: f64,
    burn_subs: bool,
    upload_zipline: bool,
    zipline_cmd: Option<&str>,
) -> Result<ClipExportResult> {
    anyhow::ensure!(
        !burn_subs,
        "burning subtitles needs a selected subtitle track"
    );
    export_clip_resolved(
        input,
        output_path,
        start_secs,
        end_secs,
        &ClipTracks::default(),
        upload_zipline,
        zipline_cmd,
    )
}

/// [`export_clip`] with explicit tracks, burning `tracks.subtitle` into the picture. The output
/// only appears at `output_path` once complete.
pub fn export_clip_resolved(
    input: &str,
    output_path: &Path,
    start_secs: f64,
    end_secs: f64,
    tracks: &ClipTracks,
    upload_zipline: bool,
    zipline_cmd: Option<&str>,
) -> Result<ClipExportResult> {
    anyhow::ensure!(
        start_secs.is_finite() && end_secs.is_finite() && start_secs >= 0.0,
        "clip marks must be finite and not negative"
    );
    if end_secs <= start_secs + 0.1 {
        anyhow::bail!("clip end ({end_secs:.2}s) must be after start ({start_secs:.2}s)");
    }
    anyhow::ensure!(
        tracks.sub_delay_secs.is_finite(),
        "subtitle delay must be finite"
    );
    let duration = end_secs - start_secs;
    // FFmpeg runs inside the work directory, and an absolute path can't be read as an option.
    let input = if input.starts_with("http://") || input.starts_with("https://") {
        input.to_string()
    } else {
        std::path::absolute(input)?.display().to_string()
    };
    let output_path = std::path::absolute(output_path)?;
    let parent = output_path.parent().context("clip path has no directory")?;
    std::fs::create_dir_all(parent)?;
    let work = WorkDir::create(parent)?;

    let encode = |cmd: &mut Command| {
        cmd.args(["-t", &format!("{duration:.3}")]);
        cmd.args([
            "-c:v",
            "libx264",
            "-crf",
            "18",
            "-preset",
            "fast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-sn",
            "-movflags",
            "+faststart",
            "clip.mp4",
        ]);
    };
    let audio_map = format!("0:a:{}?", tracks.audio_ordinal.unwrap_or(0));
    let delay = tracks.sub_delay_secs;
    let start = format!("{start_secs:.3}");
    let mut cmd = work.ffmpeg();
    match &tracks.subtitle {
        None => {
            cmd.args(["-ss", &start, "-i", &input]);
            if tracks.audio_ordinal.is_some() {
                cmd.args(["-map", "0:v:0", "-map", &audio_map]);
            }
        }
        Some(ClipSubtitle::File(path)) => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .filter(|e| matches!(e.as_str(), "ass" | "ssa" | "srt" | "vtt"))
                .context("subtitle file must be .ass, .ssa, .srt or .vtt")?;
            // A fixed name keeps filter-graph syntax out of the path.
            std::fs::copy(path, work.0.join(format!("sub.{ext}"))).context("read subtitle file")?;
            // After the seek frames start at zero; move them to source time to match the cues.
            let shift = start_secs - delay;
            cmd.args([
                "-ss", &start, "-i", &input, "-map", "0:v:0", "-map", &audio_map,
            ]);
            cmd.args([
                "-vf",
                &format!(
                    "setpts=PTS+({shift:.3})/TB,subtitles=sub.{ext},setpts=PTS-({shift:.3})/TB"
                ),
            ]);
        }
        Some(ClipSubtitle::Embedded { ordinal, codec }) => {
            require_text_codec(codec)?;
            // The subtitles filter reads its file from the beginning, so cut a local window first
            // instead of streaming the whole source twice. Preroll catches cues already on screen.
            let preroll = start_secs.min(30.0 + delay.abs());
            let window = preroll + duration + delay.abs();
            let sub_codec = match codec.to_ascii_lowercase().as_str() {
                "ass" | "ssa" => "copy",
                _ => "srt",
            };
            let mut cut = work.ffmpeg();
            cut.args(["-ss", &format!("{:.3}", start_secs - preroll)]);
            cut.args(["-t", &format!("{window:.3}"), "-copyts", "-i", &input]);
            cut.args(["-map", "0:v:0", "-map", &audio_map]);
            cut.args(["-map", &format!("0:s:{ordinal}"), "-map", "0:t?"]);
            cut.args(["-c", "copy", "-c:s", sub_codec, "window.mkv"]);
            run_ffmpeg(cut)?;

            // `-copyts` keeps the source's own clock, which need not begin at zero. Trim in the
            // filters: `-ss` on a copyts input counts the window's start time twice.
            let at = start_secs + container_start(&input);
            cmd.args([
                "-copyts",
                "-i",
                "window.mkv",
                "-map",
                "0:v:0",
                "-map",
                "0:a:0?",
            ]);
            cmd.args([
                "-vf",
                &format!(
                    "setpts=PTS-({delay:.3})/TB,subtitles=window.mkv:si=0,setpts=PTS-({:.3})/TB,trim=start=0",
                    at - delay
                ),
            ]);
            cmd.args(["-af", &format!("asetpts=PTS-({at:.3})/TB,atrim=start=0")]);
        }
    }
    encode(&mut cmd);
    run_ffmpeg(cmd)?;
    std::fs::rename(work.0.join("clip.mp4"), &output_path).context("save clip")?;

    let bytes = std::fs::metadata(&output_path)?.len();
    let mut zipline_url = None;
    if upload_zipline {
        let bin = zipline_cmd.unwrap_or("zipline");
        let zout = Command::new(bin).arg(&output_path).output();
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

/// Private scratch directory next to the output, removed on every exit path.
struct WorkDir(PathBuf);

impl WorkDir {
    fn create(parent: &Path) -> Result<Self> {
        let dir = parent.join(format!(".clip-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).context("create clip work directory")?;
        Ok(Self(dir))
    }

    fn ffmpeg(&self) -> Command {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .current_dir(&self.0)
            .stdin(Stdio::null());
        cmd
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_ffmpeg(mut cmd: Command) -> Result<()> {
    let out = cmd.output().context("invoke ffmpeg for clip export")?;
    if out.status.success() {
        return Ok(());
    }
    // FFmpeg echoes the input URL. Redact before truncating so a cut can't hide the parameter name.
    let err = sanitize_url_secrets(&String::from_utf8_lossy(&out.stderr));
    let skip = err.chars().count().saturating_sub(400);
    anyhow::bail!(
        "ffmpeg clip export failed: {}",
        err.chars().skip(skip).collect::<String>().trim()
    )
}

fn container_start(input: &str) -> f64 {
    Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=start_time"])
        .args(["-of", "csv=p=0", input])
        .stdin(Stdio::null())
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .filter(|v: &f64| v.is_finite())
        .unwrap_or(0.0)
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

    #[test]
    fn mal_sync_only_writes_when_dry_run_is_off() {
        for dry_run in [true, false] {
            assert!(mal_sync_args(false, dry_run).contains(&"fetch"));
        }
        let preview = mal_sync_args(true, true);
        assert!(preview.contains(&"--dry-run") && !preview.contains(&"--yes"));
        let write = mal_sync_args(true, false);
        assert!(write.contains(&"--yes") && !write.contains(&"--dry-run"));
    }

    fn bazarr(url: Option<String>) -> EcosystemConfig {
        EcosystemConfig {
            bazarr_url: url,
            bazarr_api_key: Some("fixture-key".into()),
            ..Default::default()
        }
    }

    /// Runs one search against a loopback stub, returning the result and the raw request.
    async fn search_stub(reply: &'static str, target: BazarrTarget) -> (Result<()>, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            while !raw.ends_with(b"\r\n\r\n") {
                raw.push(sock.read_u8().await.unwrap());
            }
            sock.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8(raw).unwrap()
        });
        let res = bazarr_search(&bazarr(Some(url)), target).await;
        (res, server.await.unwrap())
    }

    #[tokio::test]
    async fn bazarr_search_sends_the_right_request() {
        const ACCEPTED: &str = "HTTP/1.1 204 No Content\r\n\r\n";
        let (res, req) = search_stub(ACCEPTED, BazarrTarget::Movie { radarr_id: 7 }).await;
        res.unwrap();
        assert!(req.starts_with(
            "PATCH /api/movies/subtitles?radarrid=7&language=en&forced=False&hi=False "
        ));
        assert!(req.to_ascii_lowercase().contains("x-api-key: fixture-key"));
        let episode = BazarrTarget::Episode {
            series_id: 3,
            episode_id: 9,
        };
        let (res, req) = search_stub(ACCEPTED, episode).await;
        res.unwrap();
        assert!(req.starts_with("PATCH /api/episodes/subtitles?seriesid=3&episodeid=9&"));
    }

    #[tokio::test]
    async fn bazarr_search_reports_failure_honestly() {
        let movie = BazarrTarget::Movie { radarr_id: 7 };
        for (reply, expected) in [
            (
                "HTTP/1.1 302 Found\r\nLocation: /login\r\nContent-Length: 0\r\n\r\n",
                "login page",
            ),
            (
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
                "rejected the API key",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n<html>",
                "unexpected",
            ),
        ] {
            let err = search_stub(reply, movie).await.0.unwrap_err().to_string();
            assert!(err.contains(expected), "{err}");
            assert!(!err.contains("fixture-key"));
        }
        for url in [None, Some(" ".to_string())] {
            let err = bazarr_search(&bazarr(url), movie).await.unwrap_err();
            assert_eq!(err.to_string(), "bazarr_url not configured");
        }
        let bad = BazarrTarget::Movie { radarr_id: 0 };
        assert!(
            bazarr_search(&bazarr(Some("http://127.0.0.1:1".into())), bad)
                .await
                .is_err()
        );
    }

    #[test]
    fn clip_tracks_use_embedded_ordinals() {
        let stream = |index, kind: &str, codec: &str, is_external| MediaStream {
            index,
            stream_type: kind.into(),
            codec: codec.into(),
            is_external,
            ..Default::default()
        };
        let streams = [
            stream(0, "Subtitle", "ass", true),
            stream(1, "Video", "h264", false),
            stream(2, "Audio", "aac", false),
            stream(3, "Audio", "aac", false),
            stream(4, "Subtitle", "PGSSUB", false),
            stream(5, "Subtitle", "subrip", false),
        ];
        let t = ClipTracks::resolve(&streams, Some(3), Some(5)).unwrap();
        assert_eq!(t.audio_ordinal, Some(1));
        assert_eq!(
            t.subtitle,
            Some(ClipSubtitle::Embedded {
                ordinal: 1,
                codec: "subrip".into()
            })
        );
        for (index, expected) in [
            (0, "sidecar"),
            (4, "not supported"),
            (2, "not in this file"),
            (9, "not in this file"),
        ] {
            let err = ClipTracks::resolve(&streams, None, Some(index))
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{err}");
        }
        assert!(ClipTracks::resolve(&streams, Some(5), None).is_err());
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("runefin-clip-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn ffmpeg(&self, args: &[&str]) -> Vec<u8> {
            let out = Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-y"])
                .args(args)
                .current_dir(&self.0)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        }

        /// Whether text is visible at `at` in a clip whose picture is otherwise black.
        fn has_text(&self, clip: &Path, at: f64) -> bool {
            let clip = clip.to_str().unwrap();
            let at = at.to_string();
            self.ffmpeg(&[
                "-ss",
                &at,
                "-i",
                clip,
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "gray",
                "-",
            ])
            .iter()
            .any(|&p| p > 128)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn burns_only_the_selected_subtitle_in_sync() {
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            eprintln!("skipped: ffmpeg not installed");
            return;
        }
        let s = Scratch::new();
        // The decoy covers the whole clip; the wanted cue spans the in-point (40 s).
        std::fs::write(
            s.0.join("decoy.srt"),
            "1\n00:00:00,000 --> 00:01:00,000\nDECOY\n",
        )
        .unwrap();
        std::fs::write(
            s.0.join("want.srt"),
            "1\n00:00:38,000 --> 00:00:42,000\nWANTED\n",
        )
        .unwrap();
        s.ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=320x180:r=10:d=60",
            "-f",
            "lavfi",
            "-i",
            "sine=d=60",
            "-i",
            "decoy.srt",
            "-i",
            "want.srt",
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-map",
            "3",
            "-c:v",
            "libx264",
            "-g",
            "50",
            "-c:a",
            "aac",
            "-c:s",
            "srt",
            "in.mkv",
        ]);
        let input = s.0.join("in.mkv");
        let out = s.0.join("out/clip.mp4");
        let export = |input: &Path, subtitle, sub_delay_secs| {
            let tracks = ClipTracks {
                audio_ordinal: Some(0),
                subtitle,
                sub_delay_secs,
            };
            let r = export_clip_resolved(
                input.to_str().unwrap(),
                &out,
                40.0,
                45.0,
                &tracks,
                false,
                None,
            )
            .unwrap();
            assert!(r.bytes > 0);
            let probe = Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type,start_time,duration",
                    "-of",
                    "csv=p=0",
                ])
                .arg(&out)
                .output()
                .unwrap();
            let probe = String::from_utf8(probe.stdout).unwrap();
            let rows: Vec<Vec<&str>> = probe.lines().map(|l| l.split(',').collect()).collect();
            assert_eq!(
                rows.iter().map(|r| r[0]).collect::<Vec<_>>(),
                ["video", "audio"]
            );
            for r in &rows {
                assert!(r[1].parse::<f64>().unwrap().abs() < 0.15, "{probe}");
                assert!((r[2].parse::<f64>().unwrap() - 5.0).abs() < 0.2, "{probe}");
            }
            [0.5, 1.5, 2.5, 3.5, 4.5].map(|t| s.has_text(&out, t))
        };
        let embedded = {
            Some(ClipSubtitle::Embedded {
                ordinal: 1,
                codec: "subrip".into(),
            })
        };
        let file = Some(ClipSubtitle::File(s.0.join("want.srt")));
        assert_eq!(export(&input, None, 0.0), [false; 5]);
        for sub in [embedded.clone(), file] {
            assert_eq!(
                export(&input, sub.clone(), 0.0),
                [true, true, false, false, false]
            );
            assert_eq!(
                export(&input, sub.clone(), 2.0),
                [true, true, true, true, false]
            );
            assert_eq!(
                export(&input, sub.clone(), -1.0),
                [true, false, false, false, false]
            );
        }
        // Same content on a clock that starts at 7 s.
        s.ffmpeg(&[
            "-i",
            "in.mkv",
            "-map",
            "0",
            "-c",
            "copy",
            "-output_ts_offset",
            "7",
            "late.mkv",
        ]);
        assert_eq!(
            export(&s.0.join("late.mkv"), embedded, 0.0),
            [true, true, false, false, false]
        );
        let left: Vec<_> = std::fs::read_dir(s.0.join("out")).unwrap().collect();
        assert_eq!(left.len(), 1, "work directory not removed");
    }

    #[test]
    fn clip_errors_are_explicit_and_carry_no_secrets() {
        let s = Scratch::new();
        let out = s.0.join("clip.mp4");
        let url = "http://127.0.0.1:1/v.mkv?api_key=fixture-secret";
        let err = export_clip(url, &out, 0.0, 5.0, true, false, None).unwrap_err();
        assert!(err.to_string().contains("selected subtitle track"));
        assert!(export_clip(url, &out, f64::NAN, 5.0, false, false, None).is_err());
        let err = format!(
            "{:#}",
            export_clip(url, &out, 0.0, 5.0, false, false, None).unwrap_err()
        );
        assert!(!err.contains("fixture-secret"), "{err}");
        assert_eq!(std::fs::read_dir(&s.0).unwrap().count(), 0);
    }
}
