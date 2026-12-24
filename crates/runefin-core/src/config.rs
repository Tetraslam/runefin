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
    /// Subtitle normalization settings.
    #[serde(default)]
    pub subtitles: SubtitleStyleConfig,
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
            subtitles: SubtitleStyleConfig::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let raw = serde_json::to_string_pretty(self)?;
        let tmp = dir.join("config.json.tmp");
        std::fs::write(&tmp, raw)?;
        std::fs::rename(&tmp, Self::path())?;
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
