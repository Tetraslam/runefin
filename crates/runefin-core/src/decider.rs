//! Smart audio & subtitle track selection using Perplexity's decision model
//! (`~perplexity/pplx-decider-flash-latest` via OpenRouter `/api/alpha/decisions`,
//! matching `post/daemon/src/decider.rs`) backed by a fast deterministic anime/cinema heuristic.
//!
//! Results are cached per series/item + stream signature in `runefind` SQLite so ambiguous
//! multi-track releases (like fansubbed anime with English dub marked `[default]` and
//! `Signs & Songs` marked `[default]`) are solved once and remembered forever.

use std::time::Duration;

use serde_json::{Value, json};

use crate::models::{MediaItem, MediaStream, TrackDecision};

const ENDPOINT: &str = "https://openrouter.ai/api/alpha/decisions";
const DEFAULT_MODEL: &str = "~perplexity/pplx-decider-flash-latest";

pub fn stream_signature(streams: &[MediaStream]) -> String {
    let mut parts: Vec<String> = streams
        .iter()
        .filter(|s| s.stream_type == "Audio" || s.stream_type == "Subtitle")
        .map(|s| {
            format!(
                "{}:{}:{}:{}:{}",
                s.stream_type.chars().next().unwrap_or('?'),
                s.index,
                s.language.as_deref().unwrap_or("und"),
                s.codec,
                s.display_title
            )
        })
        .collect();
    parts.sort();
    parts.join("|")
}

/// Decides the best `(audio_index, subtitle_index)` for `item`.
/// Uses `pplx-decider` when `api_key` is provided and there are multiple plausible tracks,
/// falling back gracefully to our deterministic heuristic.
pub async fn decide_tracks(
    item: &MediaItem,
    api_key: Option<&str>,
    model: Option<&str>,
) -> TrackDecision {
    let sig = stream_signature(&item.streams);
    let audio_streams: Vec<&MediaStream> = item
        .streams
        .iter()
        .filter(|s| s.stream_type == "Audio")
        .collect();
    let sub_streams: Vec<&MediaStream> = item
        .streams
        .iter()
        .filter(|s| s.stream_type == "Subtitle")
        .collect();

    let heuristic = heuristic_decision(item, &audio_streams, &sub_streams, &sig);

    let ambiguous = audio_streams.len() > 1 || sub_streams.len() > 1;
    if !ambiguous {
        return heuristic;
    }

    if let Some(key) = api_key.filter(|k| !k.trim().is_empty())
        && let Ok(Some(ai_decision)) =
            ask_pplx_decider(item, &audio_streams, &sub_streams, key, model, &sig).await
    {
        return ai_decision;
    }

    heuristic
}

async fn ask_pplx_decider(
    item: &MediaItem,
    audio_streams: &[&MediaStream],
    sub_streams: &[&MediaStream],
    api_key: &str,
    model: Option<&str>,
    sig: &str,
) -> anyhow::Result<Option<TrackDecision>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;

    let mut audio_criteria = serde_json::Map::new();
    for s in audio_streams {
        let key = format!("a_{}", s.index);
        let desc = format!(
            "Audio stream #{}: language={}, codec={}, channels={}, default={}, title='{}'",
            s.index,
            s.language.as_deref().unwrap_or("unknown"),
            s.codec,
            s.channels.unwrap_or(2),
            s.is_default,
            s.display_title
        );
        audio_criteria.insert(key, Value::String(desc));
    }

    let mut sub_criteria = serde_json::Map::new();
    sub_criteria.insert(
        "s_none".into(),
        Value::String(
            "No subtitles (best when the original audio language is English and the viewer is fluent in English)."
                .into(),
        ),
    );
    for s in sub_streams {
        let key = format!("s_{}", s.index);
        let desc = format!(
            "Subtitle stream #{}: language={}, codec={}, default={}, forced={}, sdh={}, title='{}'",
            s.index,
            s.language.as_deref().unwrap_or("unknown"),
            s.codec,
            s.is_default,
            s.is_forced,
            s.is_hearing_impaired,
            s.display_title
        );
        sub_criteria.insert(key, Value::String(desc));
    }

    let mut decisions = serde_json::Map::new();
    if audio_streams.len() > 1 {
        decisions.insert(
            "audio".into(),
            json!({
                "type": "choice",
                "instructions": "Pick the original-language main audio track (never commentary or dubs). For Japanese anime pick Japanese (preferring lossless/5.1/highest quality over 2.0 when equal). For Korean/French/foreign films pick their original language. For English-original films pick English.",
                "criteria": Value::Object(audio_criteria),
            }),
        );
    }
    if !sub_streams.is_empty() {
        decisions.insert(
            "subtitle".into(),
            json!({
                "type": "choice",
                "instructions": "Pick the cleanest full English dialogue subtitle track for an English-speaking viewer watching in original audio. Strongly prefer full typeset ASS dialogue over Signs/Songs-only, forced-only, SDH/CC, or bitmap PGS. Choose s_none ONLY when the chosen audio is English original.",
                "criteria": Value::Object(sub_criteria),
            }),
        );
    }

    let body = json!({
        "model": model.unwrap_or(DEFAULT_MODEL),
        "state": {
            "title": item.series_name.as_deref().unwrap_or(&item.name),
            "episode": item.name,
            "original_title": item.original_title,
            "item_type": item.item_type,
            "library": item.library_name,
            "genres": item.genres,
            "studios": item.studios,
            "year": item.production_year,
        },
        "decisions": Value::Object(decisions),
    });

    let resp = client
        .post(ENDPOINT)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await?
        .error_for_status()?;
    let val: Value = resp.json().await?;

    let pick_best = |field: &str| -> Option<(String, f64)> {
        let map = val
            .get("decisions")
            .and_then(|d| d.get(field))
            .or_else(|| val.get(field))
            .and_then(Value::as_object)?;
        let mut best: Option<(String, f64)> = None;
        for (k, p) in map {
            if let Some(prob) = p.as_f64()
                && best.as_ref().is_none_or(|(_, bp)| prob > *bp)
            {
                best = Some((k.clone(), prob));
            }
        }
        best
    };

    let mut audio_idx = audio_streams.first().map(|s| s.index);
    let mut conf = 0.7;
    if let Some((choice, p)) = pick_best("audio")
        && let Some(id_str) = choice.strip_prefix("a_")
        && let Ok(parsed) = id_str.parse::<i32>()
    {
        audio_idx = Some(parsed);
        conf = p;
    }

    let mut sub_idx = None;
    if let Some((choice, p)) = pick_best("subtitle") {
        if choice == "s_none" {
            sub_idx = None;
        } else if let Some(id_str) = choice.strip_prefix("s_")
            && let Ok(parsed) = id_str.parse::<i32>()
        {
            sub_idx = Some(parsed);
        }
        conf = conf.min(p);
    }

    Ok(Some(TrackDecision {
        item_id: item.id.clone(),
        series_id: item.series_id.clone(),
        audio_index: audio_idx,
        subtitle_index: sub_idx,
        secondary_subtitle_index: None,
        reason: format!("pplx-decider ({:.0}% confidence)", conf * 100.0),
        source: "decider".into(),
        confidence: conf,
        stream_signature: sig.to_string(),
    }))
}

pub fn heuristic_decision(
    item: &MediaItem,
    audio_streams: &[&MediaStream],
    sub_streams: &[&MediaStream],
    sig: &str,
) -> TrackDecision {
    let likely_anime = is_likely_anime(item, audio_streams);

    // 1. Score audio tracks.
    let best_audio = audio_streams
        .iter()
        .max_by_key(|s| score_audio(s, likely_anime))
        .copied();
    let audio_idx = best_audio.map(|s| s.index);
    let audio_is_english =
        best_audio.is_some_and(|s| is_lang(s.language.as_deref(), &["en", "eng"]));

    // 2. Score subtitle tracks.
    let sub_idx = if audio_is_english && !likely_anime {
        // For native English movies/shows, pick only a forced English track if present; otherwise off.
        sub_streams
            .iter()
            .filter(|s| is_lang(s.language.as_deref(), &["en", "eng"]) && s.is_forced)
            .max_by_key(|s| score_subtitle(s))
            .map(|s| s.index)
    } else {
        sub_streams
            .iter()
            .filter(|s| is_lang(s.language.as_deref(), &["en", "eng"]))
            .max_by_key(|s| score_subtitle(s))
            .map(|s| s.index)
    };

    let reason = match (best_audio, sub_idx) {
        (Some(a), Some(si)) => {
            let s_label = sub_streams
                .iter()
                .find(|s| s.index == si)
                .map(|s| format!("{} {}", s.language.as_deref().unwrap_or("eng"), s.codec))
                .unwrap_or_else(|| format!("#{si}"));
            format!(
                "heuristic: {} {} + {}",
                a.language.as_deref().unwrap_or("und"),
                a.codec,
                s_label
            )
        }
        (Some(a), None) => format!(
            "heuristic: {} {} (subs off)",
            a.language.as_deref().unwrap_or("und"),
            a.codec
        ),
        _ => "heuristic: default tracks".into(),
    };

    TrackDecision {
        item_id: item.id.clone(),
        series_id: item.series_id.clone(),
        audio_index: audio_idx,
        subtitle_index: sub_idx,
        secondary_subtitle_index: None,
        reason,
        source: "heuristic".into(),
        confidence: 0.85,
        stream_signature: sig.to_string(),
    }
}

fn is_likely_anime(item: &MediaItem, audio_streams: &[&MediaStream]) -> bool {
    let has_jpn = audio_streams
        .iter()
        .any(|s| is_lang(s.language.as_deref(), &["ja", "jpn"]));
    if !has_jpn {
        return false;
    }
    let genre_anime = item
        .genres
        .iter()
        .any(|g| g.eq_ignore_ascii_case("anime") || g.eq_ignore_ascii_case("animation"));
    let has_ass = item
        .streams
        .iter()
        .any(|s| s.stream_type == "Subtitle" && s.codec.eq_ignore_ascii_case("ass"));
    genre_anime || has_ass || has_jpn
}

fn score_audio(s: &MediaStream, likely_anime: bool) -> i32 {
    let mut score = 0i32;
    let title = s.display_title.to_ascii_lowercase();
    let raw_title = s.title.as_deref().unwrap_or("").to_ascii_lowercase();

    // Never pick commentary / audio description.
    if title.contains("commentary")
        || raw_title.contains("commentary")
        || title.contains("description")
        || raw_title.contains("audio description")
    {
        score -= 500;
    }

    if likely_anime {
        if is_lang(s.language.as_deref(), &["ja", "jpn"]) {
            score += 200;
        } else if is_lang(s.language.as_deref(), &["en", "eng"]) {
            score += 20;
        }
    } else if is_lang(
        s.language.as_deref(),
        &["ko", "kor", "fr", "fre", "fra", "ja", "jpn"],
    ) {
        // Non-English original language tracks on foreign films/dramas beat English dubs!
        score += 180;
    } else if is_lang(s.language.as_deref(), &["en", "eng"]) {
        score += 100;
    }

    // Prefer lossless / surround over stereo within the same language.
    if matches!(
        s.codec.to_ascii_lowercase().as_str(),
        "flac" | "truehd" | "dts" | "pcm"
    ) {
        score += 25;
    } else if matches!(s.codec.to_ascii_lowercase().as_str(), "eac3" | "opus") {
        score += 15;
    }
    score += s.channels.unwrap_or(2) * 5;

    // Slight tie-breaker for default (small so it never overrides original-language preference).
    if s.is_default {
        score += 4;
    }
    score
}

fn score_subtitle(s: &MediaStream) -> i32 {
    let mut score = 0i32;
    let title = format!(
        "{} {}",
        s.display_title.to_ascii_lowercase(),
        s.title.as_deref().unwrap_or("").to_ascii_lowercase()
    );

    // Strongly penalize signs/songs-only, forced, commentary, SDH/CC.
    if title.contains("signs") || title.contains("songs") || s.is_forced {
        score -= 300;
    }
    if title.contains("commentary") {
        score -= 400;
    }
    if s.is_hearing_impaired || title.contains("sdh") || title.contains("cc") {
        score -= 80;
    }
    if title.contains("secondary") {
        score -= 20;
    }

    // Prefer typeset ASS > clean SRT/VTT > PGS bitmap.
    match s.codec.to_ascii_lowercase().as_str() {
        "ass" | "ssa" => score += 120,
        "subrip" | "srt" | "webvtt" | "vtt" => score += 80,
        "pgssub" | "hdmv_pgs_subtitle" => score += 40,
        _ => score += 20,
    }

    if title.contains("full") || title.contains("dialogue") || title.contains("translation") {
        score += 25;
    }
    if s.is_external {
        score += 5;
    }
    score
}

fn is_lang(lang: Option<&str>, targets: &[&str]) -> bool {
    let Some(l) = lang else {
        return false;
    };
    let low = l.trim().to_ascii_lowercase();
    targets.iter().any(|t| low == *t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evangelion_picks_jpn_6ch_and_full_ass_over_default_dub_and_signs() {
        let item = MediaItem {
            id: "eva-01".into(),
            name: "Episode 01: Angel Attack".into(),
            series_id: Some("eva".into()),
            series_name: Some("Neon Genesis Evangelion".into()),
            item_type: "Episode".into(),
            genres: vec!["Anime".into(), "Sci-Fi".into()],
            streams: vec![
                MediaStream {
                    index: 1,
                    stream_type: "Audio".into(),
                    codec: "aac".into(),
                    language: Some("eng".into()),
                    channels: Some(6),
                    is_default: true,
                    display_title: "English AAC 5.1 (Default)".into(),
                    ..Default::default()
                },
                MediaStream {
                    index: 2,
                    stream_type: "Audio".into(),
                    codec: "aac".into(),
                    language: Some("jpn".into()),
                    channels: Some(6),
                    display_title: "Japanese AAC 5.1".into(),
                    ..Default::default()
                },
                MediaStream {
                    index: 3,
                    stream_type: "Audio".into(),
                    codec: "aac".into(),
                    language: Some("jpn".into()),
                    channels: Some(2),
                    display_title: "Japanese AAC Stereo".into(),
                    ..Default::default()
                },
                MediaStream {
                    index: 4,
                    stream_type: "Subtitle".into(),
                    codec: "ass".into(),
                    language: Some("eng".into()),
                    is_default: true,
                    display_title: "English Signs/Song".into(),
                    ..Default::default()
                },
                MediaStream {
                    index: 5,
                    stream_type: "Subtitle".into(),
                    codec: "ass".into(),
                    language: Some("eng".into()),
                    display_title: "English Subtitles (2D4U TS/ADV Translation)".into(),
                    ..Default::default()
                },
                MediaStream {
                    index: 6,
                    stream_type: "Subtitle".into(),
                    codec: "ass".into(),
                    language: Some("eng".into()),
                    display_title: "English secondary (Central Anime)".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let audio: Vec<&MediaStream> = item
            .streams
            .iter()
            .filter(|s| s.stream_type == "Audio")
            .collect();
        let subs: Vec<&MediaStream> = item
            .streams
            .iter()
            .filter(|s| s.stream_type == "Subtitle")
            .collect();
        let d = heuristic_decision(&item, &audio, &subs, "sig");
        assert_eq!(
            d.audio_index,
            Some(2),
            "should pick Japanese 6ch over English default dub"
        );
        assert_eq!(
            d.subtitle_index,
            Some(5),
            "should pick full 2D4U ASS over Signs/Song default"
        );
    }

    #[test]
    fn english_movie_keeps_subtitles_off_unless_forced() {
        let item = MediaItem {
            id: "br2049".into(),
            name: "Blade Runner 2049".into(),
            item_type: "Movie".into(),
            streams: vec![
                MediaStream {
                    index: 1,
                    stream_type: "Audio".into(),
                    codec: "truehd".into(),
                    language: Some("eng".into()),
                    channels: Some(8),
                    is_default: true,
                    display_title: "English TrueHD 7.1".into(),
                    ..Default::default()
                },
                MediaStream {
                    index: 2,
                    stream_type: "Subtitle".into(),
                    codec: "PGSSUB".into(),
                    language: Some("eng".into()),
                    is_hearing_impaired: true,
                    display_title: "English SDH".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let audio: Vec<&MediaStream> = item
            .streams
            .iter()
            .filter(|s| s.stream_type == "Audio")
            .collect();
        let subs: Vec<&MediaStream> = item
            .streams
            .iter()
            .filter(|s| s.stream_type == "Subtitle")
            .collect();
        let d = heuristic_decision(&item, &audio, &subs, "sig");
        assert_eq!(d.audio_index, Some(1));
        assert_eq!(d.subtitle_index, None);
    }
}
