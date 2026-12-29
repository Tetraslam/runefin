use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// How Runefin chooses the audio output device when playback starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioDefaultPolicy {
    /// Always follow the system/PipeWire default sink on each new play;
    /// manual switches in the player apply to the current session only.
    #[default]
    SystemDefault,
    /// Remember the last manually selected output device across plays.
    RememberLastManual,
    /// Always prefer a specific pinned PipeWire/mpv audio device id (falls back to system default if absent).
    PinnedDevice,
}

/// Video shader preset applied in the mpv pipeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderPreset {
    #[default]
    Reference,
    Anime4kA,
    Anime4kB,
    Anime4kC,
}

impl ShaderPreset {
    pub const ALL: [Self; 4] = [
        Self::Reference,
        Self::Anime4kA,
        Self::Anime4kB,
        Self::Anime4kC,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Reference => "Reference (Spline36)",
            Self::Anime4kA => "Anime4K Mode A",
            Self::Anime4kB => "Anime4K Mode B",
            Self::Anime4kC => "Anime4K Mode C",
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Reference => "Ref",
            Self::Anime4kA => "A",
            Self::Anime4kB => "B",
            Self::Anime4kC => "C",
        }
    }
}

/// HDR tone-mapping curve passed to mpv when tone mapping is needed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToneMapping {
    #[default]
    Auto,
    Bt2446a,
    Spline,
    Reinhard,
    Clip,
}

impl ToneMapping {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Bt2446a,
        Self::Spline,
        Self::Reinhard,
        Self::Clip,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Bt2446a => "BT.2446a",
            Self::Spline => "Spline",
            Self::Reinhard => "Reinhard",
            Self::Clip => "Clip",
        }
    }

    pub fn mpv_value(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bt2446a => "bt.2446a",
            Self::Spline => "spline",
            Self::Reinhard => "reinhard",
            Self::Clip => "clip",
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeciderConfig {
    pub enabled: bool,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubtitleStyleConfig {
    /// Scale factor for plain SRT/VTT subtitles (ASS/SSA typesetting is left untouched).
    pub srt_scale: f32,
    /// Bottom margin in pixels (at 1080p reference) for SRT/VTT subtitles.
    pub srt_margin_y: u32,
    /// Font family for SRT/VTT subtitles.
    pub srt_font: String,
    /// Leave ASS/SSA override styles untouched.
    pub respect_ass_typesetting: bool,
}

impl Default for SubtitleStyleConfig {
    fn default() -> Self {
        Self {
            srt_scale: 0.85,
            srt_margin_y: 42,
            srt_font: "Inter".into(),
            respect_ass_typesetting: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaybackConfig {
    /// Keep pulling ahead into cache while paused.
    pub buffer_on_pause: bool,
    /// Maximum demuxer forward cache in MiB (e.g. 512–4096 MiB).
    pub demuxer_max_mib: u32,
    /// Pre-warm first N MiB (headers/fonts/cues) of hovered & next-up items.
    pub prewarm_mib: u32,
    /// Auto-skip intro segments (MediaSegments / MKV OP chapters).
    pub auto_skip_intro: bool,
    /// Auto-skip credits/outro segments.
    pub auto_skip_outro: bool,
    /// Auto-skip SponsorBlock segments on YouTube/Pinchflat items.
    pub sponsorblock_enabled: bool,
    /// Audio output device policy on play start.
    pub audio_policy: AudioDefaultPolicy,
    /// Pinned or last-manual PipeWire/mpv audio device name.
    #[serde(default)]
    pub audio_device: Option<String>,
    /// Prefer 10-bit zero-copy DMA-BUF (`ABGR2101010`) output when available.
    pub prefer_10bit: bool,
    /// Keep video playing in corner picture-in-picture when leaving playback via Back/Esc.
    /// Off by default; press `P` or click PiP in the player to enter PiP explicitly.
    #[serde(default)]
    pub pip_on_leave: bool,
    /// Subtitle normalization settings.
    #[serde(default)]
    pub subtitles: SubtitleStyleConfig,
    /// Show chapter markers on the playback timeline.
    #[serde(default = "default_true")]
    pub show_chapter_markers: bool,
    /// Video shader preset.
    #[serde(default)]
    pub shader_preset: ShaderPreset,
    /// Automatically pick an Anime4K preset for anime content.
    #[serde(default)]
    pub auto_anime4k: bool,
    /// HDR tone-mapping curve.
    #[serde(default)]
    pub hdr_tone_mapping: ToneMapping,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            buffer_on_pause: true,
            demuxer_max_mib: 1024,
            prewarm_mib: 16,
            auto_skip_intro: false,
            auto_skip_outro: false,
            sponsorblock_enabled: true,
            audio_policy: AudioDefaultPolicy::SystemDefault,
            audio_device: None,
            prefer_10bit: true,
            pip_on_leave: false,
            subtitles: SubtitleStyleConfig::default(),
            show_chapter_markers: true,
            shader_preset: ShaderPreset::Reference,
            auto_anime4k: false,
            hdr_tone_mapping: ToneMapping::Auto,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EcosystemConfig {
    #[serde(default)]
    pub seerr_url: Option<String>,
    #[serde(default)]
    pub seerr_api_key: Option<String>,
    #[serde(default)]
    pub bazarr_url: Option<String>,
    #[serde(default)]
    pub bazarr_api_key: Option<String>,
    #[serde(default)]
    pub mal_sync_dir: Option<PathBuf>,
    #[serde(default)]
    pub zipline_cmd: Option<String>,
}

impl std::fmt::Debug for EcosystemConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EcosystemConfig")
            .field("seerr_configured", &self.seerr_api_key.is_some())
            .field("bazarr_configured", &self.bazarr_api_key.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for EcosystemConfig {
    fn default() -> Self {
        Self {
            seerr_url: Some("https://seerr.tetraslam.world".into()),
            seerr_api_key: None,
            bazarr_url: Some("https://bazarr.tetraslam.world".into()),
            bazarr_api_key: None,
            mal_sync_dir: Some(home_dir().join("Programming/mal-sync")),
            zipline_cmd: Some("zipline".into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub jellyfin_url: String,
    pub jellyfin_user: String,
    /// Optional explicit API key; if absent, resolved from `JELLYFIN_API_KEY` env or `opa read op://Agents/JELLYFIN_API_KEY/credential`.
    #[serde(default)]
    pub jellyfin_api_key: Option<String>,
    /// Local `runefind` HTTP bind address.
    pub daemon_addr: String,
    /// Default dark mode (`true` = Screening Room dark, `false` = cinema program paper light).
    pub dark_mode: bool,
    /// Optional override direction theme name (`"screening-room"` by default).
    pub theme: String,
    #[serde(default)]
    pub decider: DeciderConfig,
    #[serde(default)]
    pub playback: PlaybackConfig,
    #[serde(default)]
    pub ecosystem: EcosystemConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            jellyfin_url: "https://jellyfin.tetraslam.world".into(),
            jellyfin_user: "tetraslam".into(),
            jellyfin_api_key: None,
            daemon_addr: "127.0.0.1:7878".into(),
            dark_mode: true,
            theme: "screening-room".into(),
            decider: DeciderConfig {
                enabled: true,
                key: None,
                model: None,
            },
            playback: PlaybackConfig::default(),
            ecosystem: EcosystemConfig::default(),
        }
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("runefin")
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"))
        .join("runefin")
}

pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"))
        .join("runefin")
}

pub fn runtime_socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/opencode"))
        .join("runefin.sock")
}

impl Config {
    pub fn path() -> PathBuf {
        config_dir().join("config.json")
    }

    pub fn load_or_default() -> Self {
        let p = Self::path();
        if let Ok(raw) = std::fs::read_to_string(&p)
            && let Ok(mut cfg) = serde_json::from_str::<Config>(&raw)
        {
            cfg.apply_env_overrides();
            return cfg;
        }
        let mut cfg = Config::default();
        cfg.apply_env_overrides();
        cfg
    }

    pub fn save(&self) -> Result<()> {
        let dir = config_dir();
        self.save_in(&dir)
    }

    fn save_in(&self, dir: &Path) -> Result<()> {
        // A legacy key remains readable until its owner migrates it. Never silently drop
        // it from disk, or copy it into a fresh plaintext file on a settings change.
        let path = dir.join("config.json");
        let has_key = |key: Option<&str>| key.is_some_and(|k| !k.trim().is_empty());
        let stored_key = if path.try_exists()? {
            let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)
                .map_err(|_| anyhow::anyhow!("Could not check existing config for a Seerr key"))?;
            has_key(stored["ecosystem"]["seerr_api_key"].as_str())
        } else {
            false
        };
        anyhow::ensure!(
            !stored_key && !has_key(self.ecosystem.seerr_api_key.as_deref()),
            "Move the Seerr key to SEERR_API_KEY or opa and remove it from config.json before saving"
        );
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let raw = serde_json::to_string_pretty(self)?;
        let tmp = dir.join("config.json.tmp");
        std::fs::write(&tmp, raw)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    fn apply_env_overrides(&mut self) {
        if let Ok(v) =
            std::env::var("RUNEFIN_JELLYFIN_URL").or_else(|_| std::env::var("JELLYFIN_URL"))
            && !v.trim().is_empty()
        {
            self.jellyfin_url = v.trim().trim_end_matches('/').to_string();
        }
        if let Ok(v) =
            std::env::var("RUNEFIN_JELLYFIN_USER").or_else(|_| std::env::var("JELLYFIN_USER"))
            && !v.trim().is_empty()
        {
            self.jellyfin_user = v.trim().to_string();
        }
        if let Ok(v) =
            std::env::var("RUNEFIN_API_KEY").or_else(|_| std::env::var("JELLYFIN_API_KEY"))
            && !v.trim().is_empty()
        {
            self.jellyfin_api_key = Some(v.trim().to_string());
        }
        if let Ok(v) = std::env::var("RUNEFIN_DAEMON_ADDR")
            && !v.trim().is_empty()
        {
            self.daemon_addr = v.trim().to_string();
        }
    }

    pub fn daemon_base_url(&self) -> String {
        if self.daemon_addr.starts_with("http://") || self.daemon_addr.starts_with("https://") {
            self.daemon_addr.trim_end_matches('/').to_string()
        } else {
            format!("http://{}", self.daemon_addr)
        }
    }

    /// Resolves the Jellyfin API key from config, env, or `opa read op://Agents/JELLYFIN_API_KEY/credential`.
    pub fn resolve_jellyfin_api_key(&self) -> Result<String> {
        if let Some(ref k) = self.jellyfin_api_key
            && !k.trim().is_empty()
        {
            return Ok(k.trim().to_string());
        }
        if let Ok(v) =
            std::env::var("RUNEFIN_API_KEY").or_else(|_| std::env::var("JELLYFIN_API_KEY"))
            && !v.trim().is_empty()
        {
            return Ok(v.trim().to_string());
        }
        if let Ok(key) = read_opa_secret("op://Agents/JELLYFIN_API_KEY/credential") {
            return Ok(key);
        }
        anyhow::bail!("no Jellyfin API key found (set JELLYFIN_API_KEY, config.json, or opa)")
    }

    /// Resolves the OpenRouter key for `pplx-decider` from config, `~/.config/runefin/decider.json`,
    /// `~/.config/post/decider.json`, or `OPENROUTER_API_KEY`.
    pub fn resolve_decider_key(&self) -> Option<String> {
        if !self.decider.enabled {
            return None;
        }
        if let Some(ref k) = self.decider.key
            && !k.trim().is_empty()
        {
            return Some(k.trim().to_string());
        }
        for path in [
            config_dir().join("decider.json"),
            home_dir().join(".config/post/decider.json"),
        ] {
            if let Some(k) = read_decider_json_key(&path) {
                return Some(k);
            }
        }
        std::env::var("OPENROUTER_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

fn read_decider_json_key(path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Raw {
        key: String,
        #[serde(default = "yes")]
        enabled: bool,
    }
    fn yes() -> bool {
        true
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let parsed: Raw = serde_json::from_str(&raw).ok()?;
    if parsed.enabled && !parsed.key.trim().is_empty() {
        Some(parsed.key.trim().to_string())
    } else {
        None
    }
}

pub fn read_opa_secret(reference: &str) -> Result<String> {
    let out = Command::new("opa")
        .args(["read", reference])
        .output()
        .with_context(|| format!("invoke opa read {reference}"))?;
    if !out.status.success() {
        anyhow::bail!(
            "opa read {reference} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        anyhow::bail!("opa read {reference} returned empty secret");
    }
    Ok(s)
}

const REDACTED: &str = "REDACTED";

/// Redacts `api_key` and `Token` values from URLs, auth headers, JSON and debug output
/// so the text can be logged or shown.
///
/// Names match case-insensitively, as do names ending in them (`X-Emby-Token`,
/// `access_token`). Percent-encoded `name%3Dvalue` pairs are covered too. An
/// unterminated quoted value is redacted to the end of the input.
pub fn sanitize_url_secrets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut copied = 0;
    let mut i = 0;
    while i < s.len() {
        let Some((start, end)) = secret_value_at(s.as_bytes(), i) else {
            i += 1;
            continue;
        };
        // Both bounds sit next to ASCII delimiters, so they are char boundaries.
        out.push_str(&s[copied..start]);
        out.push_str(REDACTED);
        copied = end;
        i = end;
    }
    out.push_str(&s[copied..]);
    out
}

fn starts_with_ignore_case(b: &[u8], prefix: &str) -> bool {
    b.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn skip_blanks(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    i
}

/// Parses an optionally backslash-escaped quote, returning `(quote, backslashes, next index)`.
fn quote_at(b: &[u8], i: usize) -> Option<(u8, usize, usize)> {
    let escapes = b[i..].iter().take_while(|&&c| c == b'\\').count();
    match b.get(i + escapes) {
        Some(&q @ (b'"' | b'\'')) => Some((q, escapes, i + escapes + 1)),
        _ => None,
    }
}

/// If a secret's name starts at `at`, returns the byte range of its non-empty value.
fn secret_value_at(b: &[u8], at: usize) -> Option<(usize, usize)> {
    let name = ["api_key", "api-key", "apikey", "token", "authorization"]
        .into_iter()
        .find(|name| starts_with_ignore_case(&b[at..], name))?;
    let mut i = at + name.len();

    // Closing quote of a JSON key.
    if let Some((_, _, next)) = quote_at(b, i) {
        i = next;
    }
    i = skip_blanks(b, i);
    let encoded = if matches!(b.get(i), Some(b'=' | b':')) {
        i += 1;
        false
    } else if starts_with_ignore_case(&b[i..], "%3D") {
        i += 3;
        true
    } else {
        return None;
    };
    i = skip_blanks(b, i);
    if name == "authorization" && !starts_with_ignore_case(&b[i..], "Bearer ") {
        // Leave MediaBrowser's individual fields to the Token parser.
        return None;
    }
    // `Option` debug output.
    if b[i..].starts_with(b"Some(") {
        i += 5;
    }

    let (start, end) = if let Some((quote, escapes, start)) = quote_at(b, i) {
        (start, quoted_end(b, start, quote, escapes))
    } else if encoded && starts_with_ignore_case(&b[i..], "%22") {
        let start = i + 3;
        let len = b[start..].windows(3).position(|w| w == b"%22");
        (start, len.map_or(b.len(), |len| start + len))
    } else {
        if starts_with_ignore_case(&b[i..], "Bearer ") {
            i = skip_blanks(b, i + 7);
        }
        let end = unquoted_end(b, i, encoded);
        if matches!(&b[i..end], b"null" | b"None") {
            return None;
        }
        (i, end)
    };
    (start < end).then_some((start, end))
}

/// End of a value opened by `quote` behind `escapes` backslashes.
fn quoted_end(b: &[u8], start: usize, quote: u8, escapes: usize) -> usize {
    let mut run = 0;
    for (i, &c) in b.iter().enumerate().skip(start) {
        if c == b'\\' {
            run += 1;
            continue;
        }
        // At the outer level an odd run escapes the quote; nested levels need a matching run.
        if c == quote && (run <= escapes || (escapes == 0 && run % 2 == 0)) {
            return i - run.min(escapes);
        }
        run = 0;
    }
    b.len()
}

fn unquoted_end(b: &[u8], start: usize, encoded: bool) -> usize {
    (start..b.len())
        .find(|&i| {
            b[i].is_ascii_whitespace()
                || b"&#,;\"'<>()[]{}\\".contains(&b[i])
                || (encoded
                    && ["%26", "%23", "%2C", "%20"]
                        .into_iter()
                        .any(|sep| starts_with_ignore_case(&b[i..], sep)))
        })
        .unwrap_or(b.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seerr_secrets_are_neither_copied_nor_silently_lost() {
        let dir = std::env::temp_dir().join(format!("runefin-test-{}", uuid::Uuid::new_v4()));
        let mut cfg = Config::default();
        cfg.save_in(&dir).unwrap();
        let path = dir.join("config.json");
        cfg.ecosystem.seerr_api_key = Some("sentinel".into());
        assert!(!format!("{cfg:?}").contains("sentinel"));
        assert!(cfg.save_in(&dir).is_err());
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sentinel"));
        let legacy = serde_json::to_vec(&cfg).unwrap();
        std::fs::write(&path, &legacy).unwrap();
        assert!(Config::default().save_in(&dir).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), legacy);
        std::fs::remove_dir_all(dir).unwrap();
        check(
            r#"{"JellyseerrApiKey":"sentinel"}"#,
            r#"{"JellyseerrApiKey":"REDACTED"}"#,
        );
        check("X-Api-Key: sentinel", "X-Api-Key: REDACTED");
    }

    #[test]
    fn shader_and_tone_mapping_parse_and_label_every_variant() {
        for (preset, wire) in [
            (ShaderPreset::Reference, "reference"),
            (ShaderPreset::Anime4kA, "anime4k_a"),
            (ShaderPreset::Anime4kB, "anime4k_b"),
            (ShaderPreset::Anime4kC, "anime4k_c"),
        ] {
            assert!(ShaderPreset::ALL.contains(&preset));
            assert_eq!(serde_json::to_value(preset).unwrap(), wire);
            let back: ShaderPreset = serde_json::from_value(wire.into()).unwrap();
            assert_eq!(back, preset);
            assert!(!preset.label().is_empty());
            assert!(!preset.short_label().is_empty());
        }
        for (curve, wire) in [
            (ToneMapping::Auto, "auto"),
            (ToneMapping::Bt2446a, "bt2446a"),
            (ToneMapping::Spline, "spline"),
            (ToneMapping::Reinhard, "reinhard"),
            (ToneMapping::Clip, "clip"),
        ] {
            assert!(ToneMapping::ALL.contains(&curve));
            assert_eq!(serde_json::to_value(curve).unwrap(), wire);
            let back: ToneMapping = serde_json::from_value(wire.into()).unwrap();
            assert_eq!(back, curve);
            assert!(!curve.label().is_empty());
            assert!(!curve.mpv_value().is_empty());
        }
        assert_eq!(ShaderPreset::default(), ShaderPreset::Reference);
        assert_eq!(ToneMapping::default(), ToneMapping::Auto);
        assert_eq!(ShaderPreset::Anime4kC.short_label(), "C");
        assert_eq!(ToneMapping::Bt2446a.mpv_value(), "bt.2446a");
    }

    #[test]
    fn legacy_playback_config_uses_new_defaults() {
        let mut raw = serde_json::to_value(PlaybackConfig::default()).unwrap();
        let map = raw.as_object_mut().unwrap();
        for field in [
            "show_chapter_markers",
            "shader_preset",
            "auto_anime4k",
            "hdr_tone_mapping",
        ] {
            assert!(map.remove(field).is_some(), "missing field {field}");
        }
        let cfg: PlaybackConfig = serde_json::from_value(raw).unwrap();
        assert!(cfg.show_chapter_markers);
        assert_eq!(cfg.shader_preset, ShaderPreset::Reference);
        assert!(!cfg.auto_anime4k);
        assert_eq!(cfg.hdr_tone_mapping, ToneMapping::Auto);
    }

    #[track_caller]
    fn check(input: &str, expected: &str) {
        let clean = sanitize_url_secrets(input);
        assert_eq!(clean, expected);
        assert_eq!(sanitize_url_secrets(&clean), expected, "not idempotent");
    }

    #[test]
    fn redacts_query_parameters() {
        check(
            "http://h/v/stream.mkv?static=true&api_key=s3cret&x=1#t",
            "http://h/v/stream.mkv?static=true&api_key=REDACTED&x=1#t",
        );
        check("http://h/?API_KEY=s3cret", "http://h/?API_KEY=REDACTED");
        check(
            "/a?ApiKey=one&api_key=two",
            "/a?ApiKey=REDACTED&api_key=REDACTED",
        );
        check("/a?token=s%26t%3D1&b=2", "/a?token=REDACTED&b=2");
        check(
            "(http://h/?api_key=s3cret) failed",
            "(http://h/?api_key=REDACTED) failed",
        );
    }

    #[test]
    fn redacts_headers() {
        check(
            r#"MediaBrowser Client="Runefin", Token="s3 cr,et", Version="1""#,
            r#"MediaBrowser Client="Runefin", Token="REDACTED", Version="1""#,
        );
        check(
            "MediaBrowser TOKEN=s3cret, Client=x",
            "MediaBrowser TOKEN=REDACTED, Client=x",
        );
        check(
            "X-Emby-Token: s3cret\r\nHost: h",
            "X-Emby-Token: REDACTED\r\nHost: h",
        );
        check("token: Bearer s3cret", "token: Bearer REDACTED");
        check(
            "Authorization: Bearer s3cret",
            "Authorization: Bearer REDACTED",
        );
        check(r#"Token = 's3cret'"#, r#"Token = 'REDACTED'"#);
    }

    #[test]
    fn redacts_json_and_debug_output() {
        check(
            r#"{"access_token": "s3\"cret", "app": "Seerr"}"#,
            r#"{"access_token": "REDACTED", "app": "Seerr"}"#,
        );
        check(
            r#""MediaBrowser Token=\"s3cret\", Client=\"x\"""#,
            r#""MediaBrowser Token=\"REDACTED\", Client=\"x\"""#,
        );
        check(
            r#"jellyfin_api_key: Some("s3cret"), dark: true"#,
            r#"jellyfin_api_key: Some("REDACTED"), dark: true"#,
        );
    }

    #[test]
    fn redacts_percent_encoded_pairs() {
        check(
            "/p?url=http%3A%2F%2Fh%3Fapi_key%3Ds3cret%26x%3D1",
            "/p?url=http%3A%2F%2Fh%3Fapi_key%3DREDACTED%26x%3D1",
        );
        check("Token%3d%22s3cret%22%2C", "Token%3d%22REDACTED%22%2C");
    }

    #[test]
    fn redacts_unterminated_and_non_ascii_values() {
        check(r#"Token="s3cret, Client"#, r#"Token="REDACTED"#);
        check("日常 ?api_key=秘密&t=日常", "日常 ?api_key=REDACTED&t=日常");
    }

    #[test]
    fn leaves_text_without_secrets_alone() {
        for input in [
            "",
            "token",
            "api_key=",
            "/a?api_key=&x=1",
            r#"Token="""#,
            r#"{"api_key":null}"#,
            "jellyfin_api_key: None",
            "no Jellyfin API key found",
            "tokens=5 tokenizer: fast",
            "http://h/Videos/1/stream.mkv?static=true",
        ] {
            check(input, input);
        }
    }
}
