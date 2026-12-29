//! Playback telemetry: position, buffering, cues, measured stats and end of file.
//!
//! One `Telemetry` lives per load. The caller matches events to the playlist
//! entry. Track ids belong to the track binder and are never written here.

use std::ffi::{CStr, c_int};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use runefin_core::config::PlaybackConfig;
use runefin_core::models::{PlaybackSnapshot, PlaybackStats};
use serde_json::Value;

use crate::{
    RenderBackend, ffi, mpv_get_f64, mpv_get_flag, mpv_get_i64, mpv_get_json, mpv_get_str,
    mpv_set_opt,
};

/// The entry was replaced by the entries it points to.
const END_FILE_REDIRECT: c_int = 5;

/// Stats read about a dozen extra properties, so sample them slower than the HUD.
const STATS_INTERVAL: Duration = Duration::from_millis(500);
/// A command that never raised `SEEK` (such as `sub-seek` with no earlier line).
const NO_SEEK_TIMEOUT: Duration = Duration::from_millis(600);
/// A `SEEK` whose `PLAYBACK_RESTART` was lost.
const RESTART_TIMEOUT: Duration = Duration::from_millis(1500);
/// Playback needed after a (re)start before EOF counts as finishing. Scrubbing
/// onto the last frame reaches EOF without playing anything.
const MIN_PLAYED_SECS: f64 = 0.5;

/// Call before `mpv_initialize`.
pub(super) fn configure_cache(
    mpv: *mut ffi::mpv_handle,
    config: &PlaybackConfig,
) -> Result<(), String> {
    let readahead = if config.buffer_on_pause { "3600" } else { "60" };
    mpv_set_opt(mpv, "cache", "yes")?;
    // Rebuffer on underrun; `paused-for-cache` then feeds `buffering`.
    mpv_set_opt(mpv, "cache-pause", "yes")?;
    mpv_set_opt(
        mpv,
        "demuxer-max-bytes",
        &format!("{}MiB", config.demuxer_max_mib.max(128)),
    )?;
    mpv_set_opt(mpv, "demuxer-readahead-secs", readahead)?;
    // With the cache on, mpv uses the larger of the two and cache-secs defaults
    // to 1000 hours, so readahead alone bounds nothing.
    mpv_set_opt(mpv, "cache-secs", readahead)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    /// Until the first restart, properties may still describe the previous file.
    #[default]
    Opening,
    Playing,
    /// The file was unloaded. The last published values stand.
    Ended,
}

#[derive(Clone, Copy, Debug)]
struct Seek {
    since: Instant,
    /// `SEEK` arrived, so the next `PLAYBACK_RESTART` completes this seek.
    started: bool,
}

impl Seek {
    fn expired(&self, now: Instant, seeking: bool) -> bool {
        let limit = if self.started {
            RESTART_TIMEOUT
        } else {
            NO_SEEK_TIMEOUT
        };
        !seeking && now.duration_since(self.since) >= limit
    }
}

#[derive(Debug, Default)]
pub(super) struct Telemetry {
    phase: Phase,
    seek: Option<Seek>,
    /// Where continuous playback last (re)started.
    played_from: Option<f64>,
    stats_at: Option<Instant>,
}

impl Telemetry {
    /// Call with every seek command, including `sub-seek`.
    pub(super) fn seek(&mut self, state: &Mutex<PlaybackSnapshot>) {
        if self.phase == Phase::Ended {
            return;
        }
        self.seek = Some(Seek {
            since: Instant::now(),
            started: false,
        });
        clear_for_seek(state);
    }

    /// Call for `SEEK` and `PLAYBACK_RESTART` of the current playlist entry.
    pub(super) fn event(
        &mut self,
        mpv: *mut ffi::mpv_handle,
        state: &Mutex<PlaybackSnapshot>,
        id: c_int,
    ) {
        if self.phase == Phase::Ended {
            return;
        }
        if id == ffi::MPV_EVENT_SEEK {
            self.seek_started();
            clear_for_seek(state);
            if let Ok(mut s) = state.lock() {
                s.buffering = true;
            }
        } else if id == ffi::MPV_EVENT_PLAYBACK_RESTART && self.restarted() {
            let pos = time_pos(mpv);
            let cue = mpv_get_str(mpv, "sub-text");
            self.played_from = pos;
            if let Ok(mut s) = state.lock() {
                if let Some(pos) = pos {
                    s.position_secs = pos;
                }
                s.active_sub_text = cue;
                s.buffering = false;
                s.updated_at_ms = chrono::Utc::now().timestamp_millis();
            }
        }
    }

    fn seek_started(&mut self) {
        self.played_from = None;
        self.seek = Some(Seek {
            since: Instant::now(),
            started: true,
        });
    }

    /// Returns whether playback has settled. A restart that arrives before our
    /// own `SEEK` belongs to an older seek.
    fn restarted(&mut self) -> bool {
        self.phase = Phase::Playing;
        if self.seek.is_some_and(|seek| !seek.started) {
            return false;
        }
        self.seek = None;
        true
    }

    /// Call for `END_FILE` of the current playlist entry. Only a natural EOF
    /// near the end sets `eof_reached`; everything else goes inactive with the
    /// last good position kept.
    pub(super) fn end(&mut self, state: &Mutex<PlaybackSnapshot>, end: &ffi::mpv_event_end_file) {
        if end.reason == END_FILE_REDIRECT {
            // Replaced by the entries it points to, which open from scratch.
            *self = Self::default();
            return;
        }
        if end.reason == ffi::MPV_END_FILE_REASON_ERROR {
            let error = unsafe { CStr::from_ptr(ffi::mpv_error_string(end.error)) };
            tracing::warn!(error = %error.to_string_lossy(), "playback failed");
        }
        if let Ok(mut s) = state.lock() {
            let finished = end.reason == ffi::MPV_END_FILE_REASON_EOF
                && self.finished(s.position_secs, s.duration_secs);
            s.eof_reached = finished;
            s.active = finished;
            s.paused = true;
            s.buffering = false;
            s.cache_ahead_secs = 0.0;
            s.active_sub_text.clear();
            s.updated_at_ms = chrono::Utc::now().timestamp_millis();
        }
        self.phase = Phase::Ended;
        self.seek = None;
    }

    /// Whether an EOF at `pos` means the file was watched to its end. mpv
    /// reports the same EOF when a stream is cut short.
    fn finished(&self, pos: f64, duration: f64) -> bool {
        self.phase == Phase::Playing
            && self.seek.is_none()
            && near_end(pos, duration)
            && self
                .played_from
                .is_some_and(|from| pos - from >= MIN_PLAYED_SECS)
    }

    /// Samples mpv into the snapshot. Only measured fields are written; the
    /// engine's accepted `shader_preset` and `hdr_tone_mapping` are preserved.
    pub(super) fn poll(
        &mut self,
        mpv: *mut ffi::mpv_handle,
        state: &Mutex<PlaybackSnapshot>,
        gpu_us: u64,
        backend: &RenderBackend,
    ) {
        if !state.lock().is_ok_and(|s| s.active) {
            return;
        }

        // Query mpv before locking the snapshot: each read can wait on its core.
        let speed = mpv_get_f64(mpv, "speed");
        let volume = mpv_get_f64(mpv, "volume");
        let muted = mpv_get_flag(mpv, "mute");
        let audio_device = mpv_get_str(mpv, "audio-device");
        let file = (self.phase == Phase::Playing).then(|| self.read_file(mpv, backend));

        let Ok(mut s) = state.lock() else { return };
        s.speed = speed.unwrap_or(s.speed);
        s.volume = volume.unwrap_or(s.volume);
        s.muted = muted.unwrap_or(s.muted);
        s.audio_device = audio_device;
        s.gpu_pass_us = gpu_us;
        s.updated_at_ms = chrono::Utc::now().timestamp_millis();

        let Some(file) = file else {
            s.buffering = self.phase == Phase::Opening;
            return;
        };
        s.duration_secs = file.duration.unwrap_or(s.duration_secs);
        s.paused = file.paused.unwrap_or(s.paused);
        s.sub_delay_secs = file.sub_delay.unwrap_or(s.sub_delay_secs);
        s.cache_ahead_secs = file.cache_ahead;
        s.buffering = file.buffering;
        // Mid-seek these mix the old and new positions.
        if self.seek.is_none() {
            s.position_secs = file.position.unwrap_or(s.position_secs);
            s.active_sub_text = file.cue;
            if self.played_from.is_none() {
                self.played_from = file.position;
            }
        }
        s.eof_reached = file.held_eof && self.finished(s.position_secs, s.duration_secs);
        if let Some(stats) = file.stats {
            s.hwdec.clone_from(&stats.hwdec);
            s.stats = stats;
        }
        s.stats.gpu_pass_us = gpu_us;
    }

    fn read_file(&mut self, mpv: *mut ffi::mpv_handle, backend: &RenderBackend) -> FileState {
        let now = Instant::now();
        // True until playback has restarted.
        let seeking = mpv_get_flag(mpv, "seeking").unwrap_or(false);
        if self.seek.is_some_and(|seek| seek.expired(now, seeking)) {
            self.seek = None;
        }
        let stats_due = self
            .stats_at
            .is_none_or(|at| now.duration_since(at) >= STATS_INTERVAL);
        if stats_due {
            self.stats_at = Some(now);
        }
        FileState {
            position: time_pos(mpv),
            duration: mpv_get_f64(mpv, "duration").filter(|d| d.is_finite() && *d > 0.0),
            paused: mpv_get_flag(mpv, "pause"),
            buffering: seeking
                || self.seek.is_some_and(|seek| seek.started)
                || mpv_get_flag(mpv, "paused-for-cache").unwrap_or(false),
            cache_ahead: mpv_get_f64(mpv, "demuxer-cache-duration").unwrap_or(0.0),
            sub_delay: mpv_get_f64(mpv, "sub-delay"),
            cue: mpv_get_str(mpv, "sub-text"),
            // keep-open holds the last frame without raising END_FILE.
            held_eof: !seeking && mpv_get_flag(mpv, "eof-reached").unwrap_or(false),
            stats: stats_due.then(|| read_stats(mpv, backend)),
        }
    }
}

struct FileState {
    position: Option<f64>,
    duration: Option<f64>,
    paused: Option<bool>,
    buffering: bool,
    cache_ahead: f64,
    sub_delay: Option<f64>,
    cue: String,
    held_eof: bool,
    stats: Option<PlaybackStats>,
}

fn clear_for_seek(state: &Mutex<PlaybackSnapshot>) {
    if let Ok(mut s) = state.lock() {
        s.eof_reached = false;
        s.active_sub_text.clear();
    }
}

fn time_pos(mpv: *mut ffi::mpv_handle) -> Option<f64> {
    mpv_get_f64(mpv, "time-pos")
        .filter(|pos| pos.is_finite())
        .map(|pos| pos.max(0.0))
}

fn near_end(pos: f64, duration: f64) -> bool {
    pos.is_finite()
        && duration.is_finite()
        && duration > 0.0
        && duration - pos <= (duration * 0.02).min(5.0)
}

/// Zero or empty means mpv has no measurement.
fn read_stats(mpv: *mut ffi::mpv_handle, backend: &RenderBackend) -> PlaybackStats {
    let mut video_codec = mpv_get_str(mpv, "video-codec");
    if video_codec.is_empty() {
        let codec = mpv_get_str(mpv, "current-tracks/video/codec");
        let profile = mpv_get_str(mpv, "current-tracks/video/codec-profile");
        video_codec = format!("{codec} {profile}").trim().to_owned();
    }
    let (target, dmabuf_format) = match backend {
        RenderBackend::Dmabuf { pool, .. } => (
            pool.info.size,
            format!(
                "{} 0x{:x} {}",
                pool.info.fourcc_name,
                pool.info.modifier,
                if pool.info.native_fence {
                    "fence"
                } else {
                    "finish"
                }
            ),
        ),
        RenderBackend::Sw { size, .. } => (*size, String::new()),
    };
    let source = mpv_get_i64(mpv, "video-params/w").zip(mpv_get_i64(mpv, "video-params/h"));
    PlaybackStats {
        video_codec,
        video_dims: source.map_or_else(String::new, |(w, h)| {
            format!("{w}×{h} → {}×{}", target[0], target[1])
        }),
        fps: mpv_get_f64(mpv, "estimated-vf-fps")
            .filter(|fps| fps.is_finite() && *fps > 0.0)
            .or_else(|| mpv_get_f64(mpv, "container-fps"))
            .unwrap_or(0.0),
        bitrate_kbps: mpv_get_f64(mpv, "video-bitrate").map_or(0, |bits| (bits / 1000.0) as u64),
        // Late frames skipped by the output plus frames the decoder skipped.
        dropped_frames: mpv_get_i64(mpv, "frame-drop-count").unwrap_or(0)
            + mpv_get_i64(mpv, "decoder-frame-drop-count").unwrap_or(0),
        hwdec: mpv_get_str(mpv, "hwdec-current"),
        dmabuf_format,
        gpu_pass_us: 0, // poll fills this in on every tick
        cache_mib: mpv_get_json(mpv, "demuxer-cache-state")
            .as_ref()
            .and_then(forward_cache_mib)
            .unwrap_or(0.0),
    }
}

/// Bytes buffered ahead of playback, to match `cache_ahead_secs`.
fn forward_cache_mib(cache: &Value) -> Option<f64> {
    Some(cache.get("fw-bytes")?.as_f64()? / (1024.0 * 1024.0))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;

    use super::*;
    use crate::{mpv_cmd, mpv_set_prop};

    const END_FILE_QUIT: c_int = 3;

    fn playing(from: f64) -> Telemetry {
        Telemetry {
            phase: Phase::Playing,
            played_from: Some(from),
            ..Telemetry::default()
        }
    }

    fn snapshot(pos: f64, duration: f64) -> Mutex<PlaybackSnapshot> {
        Mutex::new(PlaybackSnapshot {
            active: true,
            position_secs: pos,
            duration_secs: duration,
            ..PlaybackSnapshot::default()
        })
    }

    fn end_file(reason: c_int) -> ffi::mpv_event_end_file {
        ffi::mpv_event_end_file {
            reason,
            error: if reason == ffi::MPV_END_FILE_REASON_ERROR {
                -13
            } else {
                0
            },
            playlist_entry_id: 1,
            playlist_insert_id: 0,
            playlist_insert_num_entries: 0,
        }
    }

    #[test]
    fn near_end_scales_with_duration_and_rejects_unknowns() {
        assert!(near_end(29.5, 30.0));
        assert!(!near_end(29.0, 30.0));
        assert!(near_end(3595.0, 3600.0));
        assert!(!near_end(3590.0, 3600.0));
        assert!(!near_end(11.6, 30.0));
        assert!(!near_end(0.0, 0.0));
        assert!(!near_end(f64::NAN, 30.0));
        assert!(!near_end(30.0, f64::INFINITY));
    }

    #[test]
    fn finishing_needs_settled_natural_playback() {
        assert!(playing(0.0).finished(29.9, 30.0));
        // Scrubbed onto the last frame.
        assert!(!playing(29.9).finished(29.9, 30.0));
        assert!(!Telemetry::default().finished(29.9, 30.0));

        let mut seeking = playing(0.0);
        seeking.seek(&snapshot(29.9, 30.0));
        assert!(!seeking.finished(29.9, 30.0));
    }

    #[test]
    fn only_natural_eof_near_the_end_finishes() {
        for (reason, pos, finished) in [
            (ffi::MPV_END_FILE_REASON_EOF, 29.9, true),
            (ffi::MPV_END_FILE_REASON_EOF, 11.6, false),
            (ffi::MPV_END_FILE_REASON_STOP, 29.9, false),
            (END_FILE_QUIT, 29.9, false),
            (ffi::MPV_END_FILE_REASON_ERROR, 29.9, false),
        ] {
            let state = snapshot(pos, 30.0);
            playing(0.0).end(&state, &end_file(reason));
            let s = state.lock().unwrap();
            assert_eq!(s.eof_reached, finished, "reason {reason} at {pos}");
            assert_eq!(s.active, finished);
            assert_eq!(s.position_secs, pos);
        }
    }

    #[test]
    fn restart_only_completes_a_seek_that_started() {
        let state = snapshot(10.0, 30.0);
        state.lock().unwrap().active_sub_text = "old line".into();
        let mut t = playing(0.0);
        t.seek(&state);
        assert!(state.lock().unwrap().active_sub_text.is_empty());
        assert!(!t.restarted(), "restart of an older seek");
        assert!(t.seek.is_some());
        t.seek_started();
        assert!(t.restarted());
        assert!(t.seek.is_none());
    }

    #[test]
    fn lost_seek_events_expire_unless_mpv_is_still_seeking() {
        let since = Instant::now();
        let seek = |started| Seek { since, started };
        assert!(!seek(false).expired(since + Duration::from_millis(599), false));
        assert!(seek(false).expired(since + NO_SEEK_TIMEOUT, false));
        assert!(!seek(true).expired(since + NO_SEEK_TIMEOUT, false));
        assert!(seek(true).expired(since + RESTART_TIMEOUT, false));
        assert!(!seek(true).expired(since + RESTART_TIMEOUT, true));
    }

    #[test]
    fn cache_size_comes_from_forward_bytes() {
        let cache = serde_json::json!({"fw-bytes": 3_145_728, "total-bytes": 9_000_000});
        assert_eq!(forward_cache_mib(&cache), Some(3.0));
        assert_eq!(forward_cache_mib(&serde_json::json!({})), None);
    }

    /// Promises all of `body`, writes `cut` bytes, then drops the connection once `release` fires.
    fn serve_cut(body: Vec<u8>, cut: usize) -> (String, std::sync::mpsc::SyncSender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/audio.wav", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        let released = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = released.clone();
        std::thread::spawn(move || {
            let _ = rx.recv();
            flag.store(true, std::sync::atomic::Ordering::Release);
        });
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut req = [0u8; 4096];
                let n = stream.read(&mut req).unwrap_or(0);
                let head = std::str::from_utf8(&req[..n]).unwrap_or("");
                let start = head
                    .lines()
                    .find_map(|l| {
                        let v = l
                            .strip_prefix("Range:")
                            .or_else(|| l.strip_prefix("range:"))?;
                        let bytes = v.trim().strip_prefix("bytes=")?;
                        bytes.split('-').next()?.parse::<usize>().ok()
                    })
                    .unwrap_or(0);
                if start >= cut {
                    continue;
                }
                let status = if start > 0 {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\n",
                        body.len() - 1,
                        body.len(),
                        body.len() - start
                    )
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n", body.len())
                };
                let _ = write!(
                    stream,
                    "{status}Accept-Ranges: bytes\r\nContent-Type: audio/wav\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(&body[start..cut]);
                let _ = stream.flush();
                while !released.load(std::sync::atomic::Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        (url, tx)
    }

    /// Headless libmpv on a generated silent WAV, driven like the engine loop.
    struct Player {
        mpv: *mut ffi::mpv_handle,
        state: Mutex<PlaybackSnapshot>,
        telemetry: Telemetry,
        dir: PathBuf,
        cut_release: Option<std::sync::mpsc::SyncSender<()>>,
    }

    impl Player {
        /// Opens `secs` of audio. With `cut`, it streams over HTTP and the
        /// connection drops after that many seconds of the promised length.
        /// (For a short local file ffmpeg derives the duration from its size.)
        fn open(name: &str, secs: u32, cut: Option<u32>) -> Self {
            const RATE: u32 = 8000;
            let dir = std::env::temp_dir()
                .join(format!("runefin-telemetry-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let bytes = secs * RATE * 2;
            let mut wav = Vec::new();
            wav.extend(b"RIFF");
            wav.extend((36 + bytes).to_le_bytes());
            wav.extend(b"WAVEfmt ");
            wav.extend(16u32.to_le_bytes());
            wav.extend(1u16.to_le_bytes());
            wav.extend(1u16.to_le_bytes());
            wav.extend(RATE.to_le_bytes());
            wav.extend((RATE * 2).to_le_bytes());
            wav.extend(2u16.to_le_bytes());
            wav.extend(16u16.to_le_bytes());
            wav.extend(b"data");
            wav.extend(bytes.to_le_bytes());
            wav.resize(wav.len() + bytes as usize, 0);
            let (source, cut_release) = if let Some(cut) = cut {
                let (url, tx) = serve_cut(wav, (44 + cut * RATE * 2) as usize);
                (url, Some(tx))
            } else {
                let audio = dir.join("audio.wav");
                std::fs::write(&audio, wav).unwrap();
                (audio.to_str().unwrap().to_owned(), None)
            };
            let subs = dir.join("subs.srt");
            std::fs::write(
                &subs,
                "1\n00:00:01,000 --> 00:00:04,000\nfirst\n\n\
                 2\n00:00:10,000 --> 00:00:14,000\nsecond\n",
            )
            .unwrap();

            let mpv = unsafe { ffi::mpv_create() };
            assert!(!mpv.is_null());
            for (key, value) in [
                ("config", "no"),
                ("vo", "null"),
                ("ao", "null"),
                ("keep-open", "yes"),
                ("idle", "yes"),
                ("pause", "yes"),
                ("sub-files", subs.to_str().unwrap()),
            ] {
                mpv_set_opt(mpv, key, value).unwrap();
            }
            configure_cache(
                mpv,
                &PlaybackConfig {
                    buffer_on_pause: false,
                    ..PlaybackConfig::default()
                },
            )
            .unwrap();
            assert!(unsafe { ffi::mpv_initialize(mpv) } >= 0);
            assert_eq!(mpv_get_f64(mpv, "cache-secs"), Some(60.0));
            assert_eq!(mpv_get_flag(mpv, "cache-pause"), Some(true));
            mpv_cmd(mpv, &["loadfile", &source, "replace"]).unwrap();
            Self {
                mpv,
                state: snapshot(0.0, 0.0),
                telemetry: Telemetry::default(),
                dir,
                cut_release,
            }
        }

        /// Runs events and polls until `done`, or fails after ten seconds.
        fn until(&mut self, what: &str, done: impl Fn(&PlaybackSnapshot) -> bool) {
            let backend = RenderBackend::Sw {
                size: [1280, 720],
                buf: Vec::new(),
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let ev = unsafe { &*ffi::mpv_wait_event(self.mpv, 0.02) };
                if ev.event_id == ffi::MPV_EVENT_SEEK
                    || ev.event_id == ffi::MPV_EVENT_PLAYBACK_RESTART
                {
                    self.telemetry.event(self.mpv, &self.state, ev.event_id);
                }
                self.telemetry.poll(self.mpv, &self.state, 7, &backend);
                let s = self.state.lock().unwrap().clone();
                if done(&s) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out: {what}: {s:?}");
            }
        }

        fn seek(&mut self, secs: &str) {
            self.telemetry.seek(&self.state);
            mpv_cmd(self.mpv, &["seek", secs, "absolute+exact"]).unwrap();
        }

        fn held(&self) -> bool {
            mpv_get_flag(self.mpv, "eof-reached") == Some(true)
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            unsafe { ffi::mpv_terminate_destroy(self.mpv) };
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn seeking_refreshes_the_cue_while_paused() {
        let mut p = Player::open("cue", 30, None);
        p.until("open", |s| !s.buffering && s.duration_secs > 0.0);
        p.seek("2");
        p.until("first cue", |s| s.active_sub_text == "first");
        p.telemetry.seek(&p.state);
        assert!(p.state.lock().unwrap().active_sub_text.is_empty());
        mpv_cmd(p.mpv, &["sub-seek", "1"]).unwrap();
        p.until("second cue", |s| s.active_sub_text == "second");
        let s = p.state.lock().unwrap();
        assert!((s.position_secs - 10.0).abs() < 0.5, "{}", s.position_secs);
        assert!(s.paused && !s.buffering);
        assert_eq!(s.stats.gpu_pass_us, 7);
    }

    #[test]
    fn held_eof_finishes_only_after_playing_there() {
        let mut p = Player::open("eof", 30, None);
        p.until("open", |s| !s.buffering && s.duration_secs > 0.0);

        // Scrubbing past the end holds EOF without finishing.
        mpv_set_prop(p.mpv, "pause", "no").unwrap();
        p.seek("40");
        let mpv = p.mpv;
        p.until("held after scrub", |_| {
            mpv_get_flag(mpv, "eof-reached") == Some(true)
        });
        let settle = Instant::now() + RESTART_TIMEOUT + Duration::from_millis(300);
        p.until("settle", |s| {
            assert!(!s.eof_reached);
            Instant::now() > settle
        });
        assert!(p.held() && !p.state.lock().unwrap().buffering);

        // Seeking back and playing the ending does.
        p.seek("28");
        mpv_set_prop(p.mpv, "pause", "no").unwrap();
        p.until("finished", |s| s.eof_reached);
        assert!(p.held());

        p.seek("5");
        assert!(!p.state.lock().unwrap().eof_reached);
        p.until("back", |s| !s.buffering && s.position_secs < 10.0);
        assert!(!p.state.lock().unwrap().eof_reached);
    }

    #[test]
    fn truncated_stream_does_not_finish() {
        let mut p = Player::open("cut", 30, Some(6));
        p.until("open", |s| !s.buffering && s.duration_secs > 0.0);
        let duration = p.state.lock().unwrap().duration_secs;
        assert!((duration - 30.0).abs() < 0.5, "{duration}");
        drop(p.cut_release.take());
        mpv_set_prop(p.mpv, "speed", "4.0").unwrap();
        mpv_set_prop(p.mpv, "pause", "no").unwrap();
        let mpv = p.mpv;
        p.until("held", |_| mpv_get_flag(mpv, "eof-reached") == Some(true));
        let settle = Instant::now() + Duration::from_millis(300);
        p.until("settle", |s| {
            assert!(!s.eof_reached);
            Instant::now() > settle
        });
        assert!(p.state.lock().unwrap().position_secs > 1.0);
    }
}
