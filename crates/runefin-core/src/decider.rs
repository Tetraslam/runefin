//! Picks the audio and subtitle track for an item.
//!
//! Each slot resolves on its own: a credible Jellyfin default first, then a deterministic
//! original-language ranking. A default that only echoes container flags is not credible against
//! an original Korean, Japanese or Chinese track; see [`flags_hide_original`]. Perplexity's
//! decision model (`pplx-decider` via OpenRouter, same wire format as
//! `post/daemon/src/decider.rs`) only breaks ties the ranking cannot.
//!
//! `runefind` caches results by [`decision_signature`]. Stored user overrides are applied there,
//! before this module is consulted.

use std::cmp::Reverse;
use std::time::Duration;

use serde_json::{Value, json};

use crate::models::{MediaItem, MediaStream, TrackDecision};

const ENDPOINT: &str = "https://openrouter.ai/api/alpha/decisions";
const DEFAULT_MODEL: &str = "~perplexity/pplx-decider-flash-latest";
/// Format of [`stream_signature`]. Stored user overrides are matched by it, so changing it
/// orphans them.
const LAYOUT: &str = "v2";
/// Bump when the ranking changes so inferences cached under the old policy are dropped.
const POLICY: u32 = 3;
/// Below this, a saved position is more likely a misclick than a real viewing.
const RESUME_AFTER_SECS: f64 = 10.0;

/// Fingerprint of the track layout, independent of the ranking policy.
pub fn stream_signature(streams: &[MediaStream]) -> String {
    let mut parts: Vec<String> = streams
        .iter()
        .filter(|s| s.stream_type == "Audio" || s.stream_type == "Subtitle")
        .map(|s| {
            format!(
                "{}:{}:{}:{}:{}:{}:{}{}{}{}{}:{}",
                s.stream_type.chars().next().unwrap_or('?'),
                s.index,
                s.language.as_deref().unwrap_or("und"),
                s.codec,
                s.channels.unwrap_or(0),
                s.title.as_deref().unwrap_or(""),
                u8::from(s.is_default),
                u8::from(s.is_forced),
                u8::from(s.is_external),
                u8::from(s.is_hearing_impaired),
                u8::from(s.is_original),
                s.display_title
            )
        })
        .collect();
    parts.sort();
    format!("{LAYOUT}|{}", parts.join("|"))
}

/// [`stream_signature`] plus the ranking policy and any server default applied to this item. Use
/// it as the cache key: a server default belongs to one episode and must not leak across a series.
pub fn decision_signature(item: &MediaItem) -> String {
    let plan = plan(item);
    let mut sig = format!("{}|policy={POLICY}", stream_signature(&item.streams));
    if let Some(l) = original_language(item, &audio_of(item)) {
        sig.push_str(&format!("|orig={}{}", l.family, u8::from(l.cantonese)));
    }
    if let Some(s) = plan.overruled {
        sig.push_str(&format!("|not={}", s.index));
    }
    if plan.audio_from_server {
        sig.push_str(&format!("|a={:?}", plan.audio.map(|s| s.index)));
    }
    if plan.subtitle_from_server {
        sig.push_str(&format!("|s={:?}", plan.subtitle.map(|s| s.index)));
    }
    sig
}

/// Decides the best `(audio_index, subtitle_index)` for `item`. The model is asked at most once,
/// and only about candidates the ranking considers equivalent; any failure keeps the ranking's pick.
pub async fn decide_tracks(
    item: &MediaItem,
    api_key: Option<&str>,
    model: Option<&str>,
) -> TrackDecision {
    let sig = decision_signature(item);
    let mut plan = plan(item);
    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty())
        && let Some((slot, offered)) = plan.tie()
        && let Ok(Some((index, confidence))) =
            ask_pplx_decider(item, slot, &offered, key, model).await
        && let Some(choice) = offered.into_iter().find(|s| s.index == index)
    {
        match slot {
            Slot::Audio => {
                plan.audio = Some(choice);
                plan.resolve_subtitle(item);
            }
            Slot::Subtitle => plan.subtitle = Some(choice),
        }
        let basis = plan.server_note();
        let mut d = plan.into_decision(item, &sig);
        d.reason = format!(
            "pplx-decider ({:.0}% confidence){basis}",
            confidence * 100.0
        );
        d.source = "decider".into();
        d.confidence = confidence;
        return d;
    }
    plan.into_decision(item, &sig)
}

/// Deterministic ranking over the given streams, honouring credible Jellyfin defaults.
pub fn heuristic_decision(
    item: &MediaItem,
    audio_streams: &[&MediaStream],
    sub_streams: &[&MediaStream],
    sig: &str,
) -> TrackDecision {
    Plan::new(item, audio_streams.to_vec(), sub_streams.to_vec()).into_decision(item, sig)
}

fn audio_of(item: &MediaItem) -> Vec<&MediaStream> {
    of_type(item, "Audio")
}

fn of_type<'a>(item: &'a MediaItem, kind: &str) -> Vec<&'a MediaStream> {
    item.streams
        .iter()
        .filter(|s| s.stream_type == kind)
        .collect()
}

fn plan(item: &MediaItem) -> Plan<'_> {
    Plan::new(item, audio_of(item), of_type(item, "Subtitle"))
}

// ---- Resolution ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Audio,
    Subtitle,
}

struct Plan<'a> {
    audio_streams: Vec<&'a MediaStream>,
    sub_streams: Vec<&'a MediaStream>,
    original: Option<Original>,
    audio: Option<&'a MediaStream>,
    subtitle: Option<&'a MediaStream>,
    audio_from_server: bool,
    subtitle_from_server: bool,
    /// The server default passed over for the original language on resume.
    overruled: Option<&'a MediaStream>,
}

impl<'a> Plan<'a> {
    fn new(
        item: &MediaItem,
        audio_streams: Vec<&'a MediaStream>,
        sub_streams: Vec<&'a MediaStream>,
    ) -> Self {
        let original = original_language(item, &audio_streams);
        let mut plan = Self {
            audio: None,
            subtitle: None,
            audio_from_server: false,
            subtitle_from_server: false,
            overruled: None,
            audio_streams,
            sub_streams,
            original,
        };
        let ranked = plan
            .audio_streams
            .iter()
            .copied()
            .max_by_key(|s| audio_rank(s, plan.original.as_ref()));
        let mut server = server_audio(item, &plan.audio_streams);
        if let Some(s) = server
            && flags_hide_original(s, &plan.audio_streams, plan.original.as_ref())
        {
            plan.overruled = server.take();
        }
        plan.audio_from_server = server.is_some();
        plan.audio = server.or(ranked);
        plan.resolve_subtitle(item);
        plan
    }

    /// Depends on the chosen audio, so rerun it when that changes.
    fn resolve_subtitle(&mut self, item: &MediaItem) {
        let ranked = self.ranked_subtitle(item);
        // A flagged subtitle that came with an overruled dub is no more credible than the dub.
        let trust_flags = resuming(item) && self.overruled.is_none();
        let server = server_subtitle(item, &self.sub_streams, trust_flags);
        self.subtitle_from_server = server.is_some();
        self.subtitle = server.unwrap_or(ranked);
    }

    fn ranked_subtitle(&self, item: &MediaItem) -> Option<&'a MediaStream> {
        let english = |s: &&&MediaStream| stream_lang(s).as_deref() == Some("en");
        let best = |role: Role| {
            self.sub_streams
                .iter()
                .filter(english)
                .filter(|s| subtitle_role(s) == role)
                .max_by_key(|s| subtitle_rank(s))
                .copied()
        };
        if self.audio.is_some_and(|a| self.is_english(item, a)) {
            // Fluent viewer: only translate what the audio leaves foreign. Dubs also need signs.
            let dubbed = self.original.as_ref().is_some_and(|o| o.family != "en");
            return best(Role::Forced)
                .or_else(|| {
                    // A bare flag on English audio is trusted, unlike on foreign audio.
                    self.sub_streams
                        .iter()
                        .filter(english)
                        .filter(|s| s.is_forced && subtitle_role(s) == Role::Full)
                        .max_by_key(|s| subtitle_rank(s))
                        .copied()
                })
                .or_else(|| dubbed.then(|| best(Role::Signs)).flatten());
        }
        best(Role::Full)
            .or_else(|| {
                // Often a mistagged English translation. Known other languages stay off.
                self.sub_streams
                    .iter()
                    .filter(|s| stream_lang(s).is_none() && subtitle_role(s) == Role::Full)
                    .max_by_key(|s| subtitle_rank(s))
                    .copied()
            })
            .or_else(|| best(Role::Forced))
            .or_else(|| best(Role::Signs))
    }

    fn is_english(&self, item: &MediaItem, audio: &MediaStream) -> bool {
        match (stream_lang(audio), &self.original) {
            (Some(l), _) => l == "en",
            (None, Some(o)) => o.family == "en",
            (None, None) => latin_original_title(item),
        }
    }

    /// The first slot whose top candidates only differ by stream order.
    fn tie(&self) -> Option<(Slot, Vec<&'a MediaStream>)> {
        if !self.audio_from_server && self.original.is_none() {
            let main: Vec<_> = self
                .audio_streams
                .iter()
                .copied()
                .filter(|s| !is_secondary_audio(s))
                .collect();
            let mut langs: Vec<_> = main.iter().filter_map(|s| stream_lang(s)).collect();
            langs.sort();
            langs.dedup();
            if langs.len() > 1 {
                return Some((Slot::Audio, main));
            }
        }
        if self.subtitle_from_server {
            return None;
        }
        let top = self.subtitle?;
        let key = |s: &MediaStream| {
            (
                subtitle_role(s),
                stream_lang(s),
                subtitle_score(s),
                s.is_default,
            )
        };
        let tied: Vec<_> = self
            .sub_streams
            .iter()
            .copied()
            .filter(|s| key(s) == key(top))
            .collect();
        (tied.len() > 1).then_some((Slot::Subtitle, tied))
    }

    /// What Jellyfin contributed. Its defaults don't say who picked them, so neither does this.
    fn server_note(&self) -> String {
        let audio = match self.overruled {
            Some(s) => Some(format!(
                "original audio preferred over server default {}",
                s.language.as_deref().unwrap_or("und")
            )),
            None => self
                .audio_from_server
                .then(|| "audio from server default".into()),
        };
        let subtitle = self
            .subtitle_from_server
            .then(|| "subtitles from server default".to_string());
        let notes: Vec<String> = audio.into_iter().chain(subtitle).collect();
        if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join(", "))
        }
    }

    fn into_decision(self, item: &MediaItem, sig: &str) -> TrackDecision {
        let note = self.server_note();
        let label =
            |s: &MediaStream| format!("{} {}", s.language.as_deref().unwrap_or("und"), s.codec);
        let reason = match (self.audio, self.subtitle) {
            (Some(a), Some(s)) => format!("heuristic: {} + {}", label(a), label(s)),
            (Some(a), None)
                if !self.subtitle_from_server
                    && !self.sub_streams.is_empty()
                    && !self.is_english(item, a) =>
            {
                format!("heuristic: {} (no English subtitles)", label(a))
            }
            (Some(a), None) => format!("heuristic: {} (subs off)", label(a)),
            (None, _) => "heuristic: default tracks".into(),
        };
        TrackDecision {
            item_id: item.id.clone(),
            series_id: item.series_id.clone(),
            audio_index: self.audio.map(|s| s.index),
            subtitle_index: self.subtitle.map(|s| s.index),
            secondary_subtitle_index: None,
            reason: reason + &note,
            source: "heuristic".into(),
            confidence: 0.85,
            stream_signature: sig.to_string(),
        }
    }
}

// ---- Jellyfin defaults ----

fn resuming(item: &MediaItem) -> bool {
    item.position_secs > RESUME_AFTER_SECS
}

/// On resume a valid server default counts, dubs included, unless [`flags_hide_original`].
/// Before that, Jellyfin's default may just echo container flags, so it only counts when the flags
/// could not have produced it.
fn server_audio<'a>(item: &MediaItem, streams: &[&'a MediaStream]) -> Option<&'a MediaStream> {
    let index = item.default_audio_index?;
    let s = streams.iter().copied().find(|s| s.index == index)?;
    let automatic = if streams.iter().any(|s| s.is_default) {
        s.is_default
    } else {
        streams.iter().map(|s| s.index).min() == Some(index)
    };
    (resuming(item) || !automatic).then_some(s)
}

/// Whether a resumed default is as likely to be a container flag as a choice, while an original
/// Korean, Japanese or Chinese track is available. That is the case when several tracks are
/// flagged, or when the only flag sits on the first audio track, where muxers put it by habit.
fn flags_hide_original(
    server: &MediaStream,
    streams: &[&MediaStream],
    original: Option<&Original>,
) -> bool {
    let Some(original) = original.filter(|o| matches!(o.family.as_str(), "ko" | "ja" | "zh"))
    else {
        return false;
    };
    let is_original = |s: &MediaStream| stream_lang(s).as_ref() == Some(&original.family);
    let flagged = streams.iter().filter(|s| s.is_default).count();
    let first = streams.iter().map(|s| s.index).min() == Some(server.index);
    server.is_default
        && (flagged > 1 || first)
        // Unlabelled audio may well be the original.
        && stream_lang(server).is_some()
        && !is_original(server)
        && streams
            .iter()
            .any(|s| is_original(s) && !is_secondary_audio(s) && !has(s, &["dub", "dubbed"]))
}

/// Same evidence rule as [`server_audio`]; `trust_flags` also accepts flagged tracks.
/// `Some(None)` is a remembered Off: Jellyfin sends `-1` only for that, and omits the field when
/// it has nothing to select.
fn server_subtitle<'a>(
    item: &MediaItem,
    streams: &[&'a MediaStream],
    trust_flags: bool,
) -> Option<Option<&'a MediaStream>> {
    let index = item.default_subtitle_index?;
    if index == -1 {
        return Some(None);
    }
    let s = streams.iter().copied().find(|s| s.index == index)?;
    let automatic = s.is_default || s.is_forced || s.is_external;
    (trust_flags || !automatic).then_some(Some(s))
}

// ---- Languages ----

#[derive(Clone, Debug, PartialEq, Eq)]
struct Original {
    family: String,
    /// TMDB's `cn`; plain `zh` says nothing about dialect.
    cantonese: bool,
}

impl Original {
    fn new(family: &str) -> Self {
        Self {
            family: family.into(),
            cantonese: false,
        }
    }
}

/// Collapses ISO 639-1/2 and regional tags; Chinese dialects share `zh`. Undetermined is `None`.
fn lang_family(tag: &str) -> Option<String> {
    let low = tag.trim().to_ascii_lowercase();
    let primary = low.split(['-', '_']).next().unwrap_or_default();
    Some(
        match primary {
            "" | "und" | "unk" | "mul" | "mis" | "zxx" | "xx" | "undefined" | "unknown" => {
                return None;
            }
            "eng" | "english" => "en",
            "jpn" | "jp" | "jap" | "japanese" => "ja",
            "kor" | "kr" | "korean" => "ko",
            "zho" | "chi" | "cmn" | "yue" | "cn" | "chinese" | "mandarin" | "cantonese" => "zh",
            "fra" | "fre" | "french" => "fr",
            "deu" | "ger" | "german" => "de",
            "spa" | "spanish" => "es",
            "ita" | "italian" => "it",
            "por" | "portuguese" => "pt",
            "rus" | "russian" => "ru",
            "ara" | "arabic" => "ar",
            "hin" | "hindi" => "hi",
            "tha" | "thai" => "th",
            "nld" | "dut" | "dutch" => "nl",
            "swe" | "swedish" => "sv",
            "dan" | "danish" => "da",
            "nor" | "nob" | "nb" | "norwegian" => "no",
            "fin" | "finnish" => "fi",
            "pol" | "polish" => "pl",
            "tur" | "turkish" => "tr",
            other => other,
        }
        .to_string(),
    )
}

/// The language tag, or a language named in the title when the tag is missing.
fn stream_lang(s: &MediaStream) -> Option<String> {
    if let Some(l) = s.language.as_deref().and_then(lang_family) {
        return Some(l);
    }
    const NAMES: [&str; 13] = [
        "english",
        "japanese",
        "korean",
        "chinese",
        "mandarin",
        "cantonese",
        "french",
        "german",
        "spanish",
        "italian",
        "portuguese",
        "russian",
        "arabic",
    ];
    tokens(s.title.as_deref().unwrap_or(&s.display_title))
        .iter()
        .find(|t| NAMES.contains(&t.as_str()))
        .and_then(|t| lang_family(t))
}

fn is_cantonese_tag(tag: &str) -> bool {
    let low = tag.trim().to_ascii_lowercase().replace('_', "-");
    matches!(low.split('-').next(), Some("yue" | "cn"))
        || matches!(low.as_str(), "zh-hk" | "zh-yue")
}

/// `Some(true)` for Cantonese, `Some(false)` for Mandarin, `None` when the file doesn't say.
fn cantonese(s: &MediaStream) -> Option<bool> {
    let tag = s.language.as_deref().unwrap_or_default();
    if is_cantonese_tag(tag)
        || has(s, &["cantonese"])
        || s.display_title.contains('粤')
        || s.display_title.contains('粵')
    {
        Some(true)
    } else if tag.eq_ignore_ascii_case("cmn") || has(s, &["mandarin", "putonghua"]) {
        Some(false)
    } else {
        None
    }
}

fn original_language(item: &MediaItem, audio: &[&MediaStream]) -> Option<Original> {
    if let Some(tag) = item.original_language.as_deref()
        && let Some(family) = lang_family(tag)
    {
        return Some(Original {
            family,
            cantonese: is_cantonese_tag(tag),
        });
    }
    let main: Vec<_> = audio.iter().filter(|s| !is_secondary_audio(s)).collect();
    if let Some(family) = main
        .iter()
        .find(|s| is_flagged_original(s))
        .and_then(|s| stream_lang(s))
    {
        return Some(Original::new(&family));
    }
    let mut langs: Vec<String> = main.iter().filter_map(|s| stream_lang(s)).collect();
    langs.sort();
    langs.dedup();
    let has_lang = |l: &str| langs.iter().any(|x| x == l);

    if let Some(family) = script_language(
        item.original_title.as_deref().unwrap_or_default(),
        has_lang("ja") && !has_lang("zh"),
    ) {
        return Some(Original::new(family));
    }
    if latin_original_title(item) {
        return None;
    }
    let labels: Vec<String> = item
        .genres
        .iter()
        .chain(&item.tags)
        .chain(item.library_name.as_ref())
        .map(|g| g.to_ascii_lowercase())
        .collect();
    let labelled = |needles: &[&str]| labels.iter().any(|l| needles.iter().any(|n| l.contains(n)));
    if has_lang("ko") && labelled(&["korean", "k-drama", "kdrama"]) {
        return Some(Original::new("ko"));
    }
    if has_lang("ja") && labelled(&["anime"]) {
        return Some(Original::new("ja"));
    }
    // Donghua also ships Japanese dubs, so a Chinese track rules this out.
    if has_lang("ja") && !has_lang("zh") && labelled(&["animation"]) {
        return Some(Original::new("ja"));
    }
    // English originals rarely carry exactly one Asian dub; the reverse is the usual dual-audio release.
    match langs.as_slice() {
        [a, b] if a == "en" && matches!(b.as_str(), "ja" | "ko" | "zh") => Some(Original::new(b)),
        _ => None,
    }
}

fn script_language(title: &str, han_is_japanese: bool) -> Option<&'static str> {
    let any = |lo: char, hi: char| title.chars().any(|c| (lo..=hi).contains(&c));
    if any('\u{ac00}', '\u{d7a3}') {
        Some("ko")
    } else if any('\u{3041}', '\u{30ff}') {
        Some("ja")
    } else if any('\u{4e00}', '\u{9fff}') {
        Some(if han_is_japanese { "ja" } else { "zh" })
    } else {
        None
    }
}

/// An original title identical to the English one. Weak, but it does rule out CJK inference.
fn latin_original_title(item: &MediaItem) -> bool {
    item.original_title
        .as_deref()
        .is_some_and(|t| !t.is_empty() && t.is_ascii() && t.eq_ignore_ascii_case(&item.name))
}

// ---- Track roles and ranking ----

fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whole-word match on the raw title, or on the display title when there is none. Jellyfin adds
/// its own words ("Forced", "Default") to display titles, so they are only a fallback.
fn has(s: &MediaStream, words: &[&str]) -> bool {
    let title = s.title.as_deref().filter(|t| !t.trim().is_empty());
    tokens(title.unwrap_or(&s.display_title))
        .iter()
        .any(|t| words.contains(&t.as_str()))
}

/// Items cached before `is_original` existed only carry it as a display-title segment.
fn is_flagged_original(s: &MediaStream) -> bool {
    s.is_original
        || s.display_title
            .split(" - ")
            .any(|p| p.trim().eq_ignore_ascii_case("original"))
}

fn is_secondary_audio(s: &MediaStream) -> bool {
    has(
        s,
        &[
            "commentary",
            "commentaries",
            "description",
            "descriptive",
            "dvs",
        ],
    )
}

/// Highest wins; the last field prefers the lowest index.
type AudioRank = (bool, i32, i32, bool, bool, Reverse<i32>);

fn audio_rank(s: &MediaStream, original: Option<&Original>) -> AudioRank {
    let lang = stream_lang(s);
    let language = match original {
        Some(o) if lang.as_deref() == Some(o.family.as_str()) => {
            match (o.cantonese, cantonese(s)) {
                (true, Some(true)) => 7,
                (true, Some(false)) => 5,
                _ => 6,
            }
        }
        // Unlabelled main audio is usually the original.
        Some(_) if lang.is_none() => 4,
        Some(_) if lang.as_deref() == Some("en") => 3,
        Some(_) => i32::from(s.is_default),
        None if s.is_default => 2,
        None => i32::from(lang.as_deref() == Some("en")),
    };
    let language = language * 2 - i32::from(has(s, &["dub", "dubbed"]));
    (
        !is_secondary_audio(s),
        language,
        s.channels.unwrap_or(2),
        is_lossless(s),
        s.is_default,
        Reverse(s.index),
    )
}

fn is_lossless(s: &MediaStream) -> bool {
    let codec = s.codec.to_ascii_lowercase();
    let display = s.display_title.to_ascii_lowercase();
    matches!(codec.as_str(), "flac" | "truehd" | "alac" | "mlp" | "pcm")
        || codec.starts_with("pcm_")
        || (codec.starts_with("dts")
            && (display.contains("hd ma") || display.contains("master audio")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Full,
    /// Titled as forced or foreign parts. The flag alone is unreliable and only lowers the score.
    Forced,
    Signs,
    Commentary,
}

fn subtitle_role(s: &MediaStream) -> Role {
    let titled_forced = s.title.is_some() && has(s, &["forced"]);
    if has(s, &["commentary", "commentaries"]) {
        Role::Commentary
    } else if has(s, &["full", "dialogue", "dialogues", "dialog"]) {
        Role::Full
    } else if has(
        s,
        &[
            "sign", "signs", "song", "songs", "sings", "lyrics", "karaoke",
        ],
    ) {
        Role::Signs
    } else if titled_forced || (has(s, &["foreign"]) && has(s, &["part", "parts", "only"])) {
        Role::Forced
    } else {
        Role::Full
    }
}

fn subtitle_score(s: &MediaStream) -> i32 {
    let mut score = match s.codec.to_ascii_lowercase().as_str() {
        // A sidecar's extension doesn't prove typesetting.
        "ass" | "ssa" if !s.is_external => 30,
        "ass" | "ssa" | "subrip" | "srt" | "webvtt" | "vtt" | "mov_text" => 20,
        _ => 10,
    };
    if s.is_forced {
        score -= 100;
    }
    // Transcribes the dub, so it won't match the original audio.
    if has(s, &["dub", "dubbed", "dubbing", "dubtitle", "dubtitles"]) {
        score -= 60;
    }
    if s.is_hearing_impaired || has(s, &["sdh", "cc"]) {
        score -= 15;
    }
    if has(s, &["full", "dialogue", "dialogues", "dialog"]) {
        score += 5;
    }
    if has(s, &["secondary"]) {
        score -= 5;
    }
    score
}

fn subtitle_rank(s: &MediaStream) -> (i32, bool, bool, Reverse<i32>) {
    (
        subtitle_score(s),
        s.is_default,
        !s.is_external,
        Reverse(s.index),
    )
}

// ---- Model tie-break ----

fn track_key(s: &MediaStream) -> String {
    format!("t_{}", s.index)
}

fn question(slot: Slot, offered: &[&MediaStream]) -> Value {
    let criteria: serde_json::Map<String, Value> = offered
        .iter()
        .map(|s| {
            let desc = format!(
                "language={}, codec={}, channels={}, default={}, forced={}, sdh={}, external={}, title='{}'",
                s.language.as_deref().unwrap_or("unknown"),
                s.codec,
                s.channels.map_or_else(|| "n/a".into(), |c| c.to_string()),
                s.is_default,
                s.is_forced,
                s.is_hearing_impaired,
                s.is_external,
                s.display_title
            );
            (track_key(s), Value::String(desc))
        })
        .collect();
    let instructions = match slot {
        Slot::Audio => {
            "Which audio track is in the language this title was originally made in? Never a dub or commentary."
        }
        Slot::Subtitle => {
            "Which track is the cleanest full English dialogue translation for a viewer listening to the original audio? Avoid signs-only, dub transcripts and captions for the deaf."
        }
    };
    json!({ "track": { "type": "choice", "instructions": instructions, "criteria": criteria } })
}

async fn ask_pplx_decider(
    item: &MediaItem,
    slot: Slot,
    offered: &[&MediaStream],
    api_key: &str,
    model: Option<&str>,
) -> anyhow::Result<Option<(i32, f64)>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let body = json!({
        "model": model.unwrap_or(DEFAULT_MODEL),
        "questions": question(slot, offered),
        "state": {
            "title": item.series_name.as_deref().unwrap_or(&item.name),
            "episode": item.name,
            "original_title": item.original_title,
            "original_language": item.original_language,
            "item_type": item.item_type,
            "library": item.library_name,
            "genres": item.genres,
            "studios": item.studios,
            "year": item.production_year,
        },
    });
    let val: Value = client
        .post(ENDPOINT)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(read_answer(&val, offered))
}

/// `None` unless the answer names an offered track with a sane probability.
fn read_answer(val: &Value, offered: &[&MediaStream]) -> Option<(i32, f64)> {
    let answer = val.get("answers")?.get("track")?;
    let choice = answer.get("choice")?.as_str()?;
    let stream = offered.iter().find(|s| track_key(s) == choice)?;
    let p = answer.get("probabilities")?.get(choice)?.as_f64()?;
    (p > 0.0 && p <= 1.0).then_some((stream.index, p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(index: i32, codec: &str, lang: &str, ch: i32, display: &str) -> MediaStream {
        MediaStream {
            index,
            stream_type: "Audio".into(),
            codec: codec.into(),
            language: (!lang.is_empty()).then(|| lang.into()),
            channels: Some(ch),
            is_default: display.contains("Default"),
            display_title: display.into(),
            ..Default::default()
        }
    }

    /// Flags are read off the Jellyfin-style display title.
    fn sub(index: i32, codec: &str, lang: &str, title: &str, display: &str) -> MediaStream {
        MediaStream {
            index,
            stream_type: "Subtitle".into(),
            codec: codec.into(),
            language: (!lang.is_empty()).then(|| lang.into()),
            title: (!title.is_empty()).then(|| title.into()),
            is_default: display.contains("Default"),
            is_forced: display.contains("Forced"),
            is_external: display.contains("External"),
            is_hearing_impaired: display.contains("Hearing Impaired"),
            display_title: display.into(),
            ..Default::default()
        }
    }

    fn item(name: &str, original_language: Option<&str>, streams: Vec<MediaStream>) -> MediaItem {
        MediaItem {
            id: name.into(),
            name: name.into(),
            original_language: original_language.map(Into::into),
            streams,
            ..Default::default()
        }
    }

    #[track_caller]
    fn check(item: &MediaItem, audio: i32, subtitle: Option<i32>) {
        let d = plan(item).into_decision(item, "");
        assert_eq!(
            (d.audio_index, d.subtitle_index),
            (Some(audio), subtitle),
            "{}",
            d.reason
        );
    }

    // Layouts below are copied from the live catalogue.

    fn nichijou() -> MediaItem {
        let mut i = item(
            "Nichijou",
            Some("ja"),
            vec![
                sub(0, "ass", "eng", "", "English - ASS - External"),
                sub(
                    1,
                    "subrip",
                    "eng",
                    "",
                    "English - Hearing Impaired - SUBRIP - External",
                ),
                sub(2, "subrip", "eng", "", "English - SUBRIP - External"),
                audio(4, "pcm_s16le", "jpn", 2, "JAP PCM 2.0 - Japanese - Default"),
                audio(5, "aac", "jpn", 2, "JAP AAC 2.0 - Japanese - Stereo"),
                sub(
                    6,
                    "ass",
                    "fra",
                    "FR full ASS",
                    "FR full ASS - French - Default",
                ),
            ],
        );
        i.position_secs = 426.0;
        i
    }

    fn kung_fu_hustle() -> MediaItem {
        item(
            "Kung Fu Hustle",
            Some("cn"),
            vec![
                sub(0, "ass", "eng", "", "English - ASS - External"),
                audio(2, "ac3", "zho", 6, "Chinese - Dolby Digital - 5.1"),
                audio(
                    3,
                    "ac3",
                    "eng",
                    6,
                    "English - Dolby Digital - 5.1 - Default",
                ),
                sub(4, "subrip", "eng", "", "English - SUBRIP"),
            ],
        )
    }

    fn lovely_runner() -> MediaItem {
        item(
            "Lovely Runner",
            Some("ko"),
            vec![
                audio(1, "aac", "fra", 2, "French - HE-AAC - Stereo - Default"),
                audio(
                    2,
                    "aac",
                    "kor",
                    2,
                    "Korean - HE-AAC - Stereo - Default - Original",
                ),
                sub(3, "ass", "fra", "Forced", "Forced - French - ASS"),
                sub(4, "ass", "fra", "", "French - Default - ASS"),
                sub(5, "ass", "fra", "Dubbing", "Dubbing - French - ASS"),
            ],
        )
    }

    fn mr_robot() -> MediaItem {
        item(
            "Mr. Robot",
            Some("en"),
            vec![
                sub(0, "subrip", "eng", "", "English - SUBRIP - External"),
                audio(2, "aac", "", 6, "HE-AAC - 5.1 - Default"),
                sub(3, "subrip", "", "", "Undefined - Default - SUBRIP"),
            ],
        )
    }

    fn evangelion() -> MediaItem {
        // The live item has no genres, original title or language.
        item(
            "Neon Genesis Evangelion",
            None,
            vec![
                audio(1, "aac", "eng", 6, "English - AAC - 5.1 - Default"),
                audio(2, "aac", "jpn", 6, "Japanese - AAC - 5.1"),
                audio(3, "aac", "jpn", 2, "Japanese - AAC - Stereo"),
                sub(
                    4,
                    "ass",
                    "",
                    "English Sings/Songs",
                    "English Sings/Songs - Undefined - Default - ASS",
                ),
                sub(
                    5,
                    "ass",
                    "eng",
                    "English Subtitles (2D4U TS/ADV Translation)",
                    "English Subtitles (2D4U TS/ADV Translation) - ASS",
                ),
                sub(6, "ass", "por", "Português", "Português - Portuguese - ASS"),
                sub(
                    10,
                    "ass",
                    "eng",
                    "English secondary (Central Anime)",
                    "English secondary (Central Anime) - ASS",
                ),
            ],
        )
    }

    fn blade_runner() -> MediaItem {
        item(
            "Blade Runner 2049",
            Some("en"),
            vec![
                sub(0, "subrip", "eng", "", "English - SUBRIP - External"),
                audio(
                    2,
                    "eac3",
                    "eng",
                    6,
                    "GalaxyRG265 - English - Dolby Digital+ - Default",
                ),
                sub(
                    3,
                    "PGSSUB",
                    "eng",
                    "GalaxyRG265",
                    "GalaxyRG265 - English - Default - PGSSUB",
                ),
            ],
        )
    }

    #[test]
    fn nichijou_never_falls_to_french() {
        check(&nichijou(), 4, Some(0));
    }

    #[test]
    fn kung_fu_hustle_prefers_cantonese_family_over_flagged_dub() {
        let mut i = kung_fu_hustle();
        check(&i, 2, Some(4));
        // Mandarin first, distinguishable by title only.
        i.streams[1].display_title = "Mandarin - Dolby Digital - 5.1".into();
        i.streams
            .push(audio(9, "ac3", "chi", 2, "Cantonese - Stereo"));
        check(&i, 9, Some(4));
        // Without a language, the title script or the lone Asian track still decides.
        let mut i = kung_fu_hustle();
        i.original_language = None;
        check(&i, 2, Some(4));
        i.original_title = Some("功夫".into());
        check(&i, 2, Some(4));
    }

    #[test]
    fn lovely_runner_keeps_korean_without_forcing_french_subs() {
        let mut i = lovely_runner();
        check(&i, 2, None);
        i.original_language = None;
        check(&i, 2, None);
        assert!(
            plan(&i)
                .into_decision(&i, "")
                .reason
                .contains("no English subtitles")
        );
    }

    #[test]
    fn mr_robot_untagged_english_audio_needs_no_subs() {
        check(&mr_robot(), 2, None);
    }

    #[test]
    fn evangelion_picks_japanese_surround_and_full_translation() {
        check(&evangelion(), 2, Some(5));
    }

    #[test]
    fn blade_runner_subs_stay_off_unless_forced() {
        let mut i = blade_runner();
        check(&i, 2, None);
        i.streams
            .push(sub(4, "PGSSUB", "eng", "", "English - Forced - PGSSUB"));
        check(&i, 2, Some(4));
        i.streams[3] = sub(
            4,
            "PGSSUB",
            "eng",
            "English foreign parts",
            "English foreign parts - PGSSUB",
        );
        check(&i, 2, Some(4));
    }

    #[test]
    fn other_catalogue_layouts() {
        let pgs = |n, title: &str, display: &str| sub(n, "PGSSUB", "eng", title, display);
        let parasite = vec![
            audio(
                1,
                "truehd",
                "kor",
                8,
                "Korean - Dolby TrueHD - 7.1 - Default",
            ),
            audio(3, "dts", "fra", 6, "French - DTS - 5.1"),
            pgs(4, "", "English - Default - PGSSUB"),
            pgs(5, "", "English - PGSSUB"),
        ];
        check(&item("Parasite", Some("ko"), parasite), 1, Some(4));

        let geass = vec![
            audio(1, "ac3", "eng", 2, "English - Default"),
            audio(2, "ac3", "jpn", 6, "Japanese - 5.1"),
            pgs(3, "", "English - PGSSUB"),
            pgs(4, "", "English - PGSSUB"),
            pgs(
                5,
                "Signs & Songs",
                "Signs & Songs - English - Default - PGSSUB",
            ),
        ];
        check(&item("Code Geass", None, geass), 2, Some(3));

        let mood = vec![
            sub(0, "subrip", "eng", "", "English - SUBRIP - External"),
            audio(2, "aac", "zho", 6, "Surround - Chinese - Default"),
            sub(3, "ass", "eng", "", "English - Default - Forced - ASS"),
        ];
        check(&item("In the Mood for Love", Some("cn"), mood), 2, Some(0));

        let chungking = vec![
            audio(1, "eac3", "zho", 6, "Chinese - Default - Original"),
            audio(
                2,
                "aac",
                "",
                2,
                "Commentary by Asian cinema critic Tony Rayns",
            ),
            sub(3, "subrip", "eng", "SRT", "SRT - English - SUBRIP"),
            pgs(4, "PGS", "PGS - English - PGSSUB"),
        ];
        check(
            &item("Chungking Express", Some("cn"), chungking),
            1,
            Some(3),
        );

        // Chinese original, but this episode only ships dubs.
        let scissor = vec![
            audio(1, "eac3", "eng", 2, "English - Default"),
            audio(3, "eac3", "jpn", 2, "Japanese"),
            sub(5, "subrip", "eng", "English", "English - Default - SUBRIP"),
        ];
        check(&item("Scissor Seven", Some("zh"), scissor), 1, None);

        let grogu = vec![
            sub(0, "ass", "eng", "", "English - ASS - External"),
            audio(3, "eac3", "", 6, "English - Dolby Digital+ - Default"),
            pgs(5, "English commentary", "English commentary - PGSSUB"),
            pgs(6, "English foreign parts", "English foreign parts - PGSSUB"),
        ];
        check(&item("The Mandalorian and Grogu", None, grogu), 3, Some(6));

        let mut maguire = item(
            "Jerry Maguire",
            None,
            vec![
                sub(0, "subrip", "eng", "", "English - SUBRIP - External"),
                audio(2, "aac", "und", 2, "AAC - Stereo - Default"),
            ],
        );
        maguire.original_title = Some("Jerry Maguire".into());
        check(&maguire, 2, None);
    }

    #[test]
    fn a_japanese_dub_is_not_evidence_of_anime() {
        let mut i = item(
            "How to Train Your Dragon 2",
            None,
            vec![
                audio(1, "aac", "eng", 6, "English - Default"),
                audio(2, "aac", "jpn", 6, "Japanese"),
            ],
        );
        i.genres = vec!["Animation".into()];
        i.original_title = Some(i.name.clone());
        check(&i, 1, None);
    }

    #[test]
    fn flag_derived_defaults_do_not_steer_a_fresh_start() {
        for (mut i, dub) in [(kung_fu_hustle(), 3), (lovely_runner(), 1)] {
            i.default_audio_index = Some(dub);
            i.position_secs = 10.0;
            assert_eq!(plan(&i).audio.map(|s| s.index), Some(2), "{}", i.name);
        }
        let mut i = nichijou();
        i.position_secs = 0.0;
        for flagged in [2, 6] {
            i.default_subtitle_index = Some(flagged);
            check(&i, 4, Some(0));
        }
    }

    #[test]
    fn credible_defaults_win_on_resume() {
        // Flagged dub, external, forced and other-language tracks alike.
        for (mut i, audio, subtitle) in [
            (kung_fu_hustle(), 3, 0),
            (nichijou(), 5, 6),
            (nichijou(), 4, 2),
            (mr_robot(), 2, 0),
        ] {
            i.default_audio_index = Some(audio);
            i.default_subtitle_index = Some(subtitle);
            i.position_secs = 10.1;
            check(&i, audio, Some(subtitle));
        }
        // Each slot stands alone, and an invalid index still falls back.
        let mut i = kung_fu_hustle();
        i.position_secs = 2000.0;
        i.default_subtitle_index = Some(0);
        check(&i, 2, Some(0));
        i.default_audio_index = Some(4);
        i.default_subtitle_index = Some(3);
        check(&i, 2, Some(4));
    }

    #[test]
    fn resumed_flags_do_not_hide_the_original_language() {
        // Live: French and Korean both flagged, server default 1/4, resumed at 300 s.
        let mut i = lovely_runner();
        i.position_secs = 300.0;
        i.default_audio_index = Some(1);
        i.default_subtitle_index = Some(4);
        check(&i, 2, None);
        i.original_language = None;
        check(&i, 2, None);
        let reason = plan(&i).into_decision(&i, "").reason;
        assert!(
            reason.contains("original audio preferred over server default fra"),
            "{reason}"
        );

        // The only flag sits on the first track, a dub.
        let mut i = evangelion();
        i.position_secs = 300.0;
        i.default_audio_index = Some(1);
        i.default_subtitle_index = Some(4);
        check(&i, 2, Some(5));
        // An unflagged subtitle or Off is still a choice.
        i.default_subtitle_index = Some(6);
        check(&i, 2, Some(6));
        i.default_subtitle_index = Some(-1);
        check(&i, 2, None);
    }

    #[test]
    fn resume_keeps_defaults_that_flags_do_not_explain() {
        let resumed = |mut i: MediaItem, audio| {
            i.position_secs = 300.0;
            i.default_audio_index = Some(audio);
            i
        };
        // Unflagged dub.
        let mut i = resumed(lovely_runner(), 1);
        i.streams[0].is_default = false;
        check(&i, 1, None);
        // Flagged alone, but not first.
        check(&resumed(kung_fu_hustle(), 3), 3, None);
        // Already the original language, though not the best-ranked track.
        let mut i = resumed(nichijou(), 5);
        i.streams[4].is_default = true;
        check(&i, 5, Some(0));
        // The original is only present as commentary.
        let mut i = resumed(lovely_runner(), 1);
        i.streams[1].title = Some("Commentary".into());
        check(&i, 1, None);
        // Outside Korean, Japanese and Chinese the server default stands.
        let mut i = resumed(lovely_runner(), 1);
        i.original_language = Some("de".into());
        i.streams[1].language = Some("deu".into());
        check(&i, 1, None);
        let reason = plan(&i).into_decision(&i, "").reason;
        assert!(reason.contains("audio from server default"), "{reason}");
        assert!(!reason.contains("remembered"), "{reason}");
    }

    #[test]
    fn policy_changes_drop_inferences_but_not_overrides() {
        let mut i = lovely_runner();
        // Overrides are stored under this prefix.
        assert!(stream_signature(&i.streams).starts_with("v2|"));
        assert!(!stream_signature(&i.streams).contains("policy="));
        let fresh = decision_signature(&i);
        assert!(fresh.contains("|policy=3"));
        // Same tracks, different rationale.
        i.position_secs = 300.0;
        i.default_audio_index = Some(1);
        assert_ne!(decision_signature(&i), fresh);
    }

    #[test]
    fn original_flag_decides_without_other_metadata() {
        let mut i = lovely_runner();
        i.original_language = None;
        i.streams[1].display_title = "Korean - HE-AAC - Stereo - Default".into();
        check(&i, 1, None);
        let before = stream_signature(&i.streams);
        i.streams[1].is_original = true;
        check(&i, 2, None);
        assert_ne!(stream_signature(&i.streams), before);
    }

    #[test]
    fn explicit_server_choices_win_per_slot() {
        // Audio 5 carries no default flag, so the server can only have remembered it.
        let mut i = nichijou();
        i.position_secs = 0.0;
        i.default_audio_index = Some(5);
        check(&i, 5, Some(0));
        i.default_subtitle_index = Some(-1);
        check(&i, 5, None);
        i.default_audio_index = None;
        check(&i, 4, None);
        // Stale or wrong-kind indexes are ignored.
        i.default_audio_index = Some(2);
        i.default_subtitle_index = Some(99);
        check(&i, 4, Some(0));
        i.default_audio_index = Some(-1);
        i.default_subtitle_index = Some(4);
        check(&i, 4, Some(0));
        // Choosing a dub changes which subtitles make sense.
        let mut i = evangelion();
        i.streams[0].is_default = false;
        i.streams[1].is_default = true;
        i.default_audio_index = Some(1);
        check(&i, 1, Some(4));
    }

    #[test]
    fn signature_tracks_policy_and_remembered_choices() {
        let mut i = nichijou();
        i.position_secs = 0.0;
        let base = decision_signature(&i);
        assert!(base.starts_with(&stream_signature(&i.streams)));
        i.default_subtitle_index = Some(6);
        assert_eq!(
            decision_signature(&i),
            base,
            "ignored defaults must not split the cache"
        );
        i.default_subtitle_index = Some(-1);
        assert_ne!(decision_signature(&i), base);
    }

    #[test]
    fn model_is_only_offered_real_ties() {
        let indexes = |i: &MediaItem| {
            plan(i)
                .tie()
                .map(|(slot, s)| (slot, s.iter().map(|s| s.index).collect::<Vec<_>>()))
        };
        assert_eq!(indexes(&nichijou()), Some((Slot::Subtitle, vec![0, 2])));
        for i in [evangelion(), blade_runner(), mr_robot(), lovely_runner()] {
            assert_eq!(indexes(&i), None, "{}", i.name);
        }
        let mut off = nichijou();
        off.default_subtitle_index = Some(-1);
        assert_eq!(indexes(&off), None);
    }

    #[test]
    fn malformed_model_answers_are_rejected() {
        let i = nichijou();
        let offered = [&i.streams[0], &i.streams[2]];
        let answer = |choice: &str, p: Value| json!({ "answers": { "track": { "choice": choice, "probabilities": { choice: p } } } });
        assert_eq!(
            read_answer(&answer("t_2", json!(0.9)), &offered),
            Some((2, 0.9))
        );
        for bad in [
            json!({}),
            answer("t_6", json!(0.9)),
            answer("s_none", json!(0.9)),
            answer("t_2", json!(1.5)),
            answer("t_2", Value::Null),
        ] {
            assert_eq!(read_answer(&bad, &offered), None);
        }
    }
}
