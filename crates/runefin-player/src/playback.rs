use std::sync::Mutex;

use runefin_core::PlaybackSnapshot;

use crate::{
    LoadRequest, ffi, mpv_cmd, mpv_get_i64, mpv_set_prop, telemetry::Telemetry, tracks::Tracks,
};

/// `FILE_LOADED` has no payload. Pair it with the preceding `START_FILE`,
/// not the most recent command (which can already be several files ahead).
#[derive(Default)]
pub(super) struct LoadGate {
    pub(super) generation: u64,
    expected: Option<i64>,
    started: Option<i64>,
    loaded: bool,
}

impl LoadGate {
    pub(super) fn begin(&mut self, entry: i64) {
        self.stop();
        self.generation += 1;
        self.expected = (entry >= 0).then_some(entry);
    }

    pub(super) fn start(&mut self, entry: i64) {
        self.started = Some(entry);
    }

    pub(super) fn loaded(&mut self) -> bool {
        if self.loaded || self.expected.is_none() || self.started != self.expected {
            return false;
        }
        self.loaded = true;
        true
    }

    pub(super) fn matches(&self, entry: i64) -> bool {
        self.expected == Some(entry)
    }

    pub(super) fn ready(&self) -> bool {
        self.loaded && self.expected == self.started
    }

    pub(super) fn stop(&mut self) {
        self.started = None;
        self.expected = None;
        self.loaded = false;
    }
}

#[derive(Default)]
pub(super) struct Playback {
    pub gate: LoadGate,
    pub telemetry: Telemetry,
    tracks: Option<Tracks>,
    paused: bool,
    delay: f64,
}

type Handle = *mut ffi::mpv_handle;
type State = Mutex<PlaybackSnapshot>;

impl Playback {
    fn retire(&mut self, mpv: Handle) {
        self.gate.stop();
        if let Some(mut tracks) = self.tracks.take() {
            tracks.cancel(mpv);
        }
        self.telemetry = Telemetry::default();
        self.paused = false;
    }

    pub fn stop(&mut self, mpv: Handle, state: &State) {
        self.retire(mpv);
        if let Ok(mut s) = state.lock() {
            *s = PlaybackSnapshot {
                load_gen: self.gate.generation,
                paused: true,
                backend: std::mem::take(&mut s.backend),
                audio_device: std::mem::take(&mut s.audio_device),
                volume: s.volume,
                muted: s.muted,
                speed: s.speed,
                shader_preset: s.shader_preset,
                hdr_tone_mapping: s.hdr_tone_mapping,
                ..Default::default()
            };
        }
    }

    pub fn load(&mut self, mpv: Handle, state: &State, req: LoadRequest) {
        self.retire(mpv);
        // The engine only uses single-entry `replace`. An unavailable id
        // cannot safely be inferred from the URL (including on replay).
        let entry = mpv_cmd(mpv, &["loadfile", &req.url, "replace"])
            .ok()
            .and_then(|()| mpv_get_i64(mpv, "playlist/0/id"));
        self.gate.begin(entry.unwrap_or(-1));
        if self.gate.expected.is_none() {
            tracing::warn!("mpv failed to bind load to playlist entry");
            let _ = mpv_cmd(mpv, &["stop"]);
            self.stop(mpv, state);
            return;
        }
        self.tracks = Some(Tracks::new(&req, self.gate.generation));
        self.delay = req.sub_delay_secs;
        if let Ok(mut s) = state.lock() {
            *s = PlaybackSnapshot {
                load_gen: self.gate.generation,
                active: true,
                item_id: Some(req.item_id),
                title: req.title,
                subtitle_line: req.subtitle_line,
                series_id: req.series_id,
                position_secs: req.start_secs.max(0.0),
                buffering: true,
                speed: req.speed.clamp(0.25, 4.0),
                sub_delay_secs: self.delay,
                backend: std::mem::take(&mut s.backend),
                audio_device: std::mem::take(&mut s.audio_device),
                volume: s.volume,
                muted: s.muted,
                shader_preset: s.shader_preset,
                hdr_tone_mapping: s.hdr_tone_mapping,
                ..Default::default()
            };
        }
    }

    pub fn pause(&mut self, mpv: Handle, paused: Option<bool>) {
        if self.gate.ready() {
            match paused {
                None => {
                    let _ = mpv_cmd(mpv, &["cycle", "pause"]);
                }
                Some(value) => {
                    let _ = mpv_set_prop(mpv, "pause", if value { "yes" } else { "no" });
                }
            }
        } else {
            self.paused = paused.unwrap_or(!self.paused);
        }
    }

    pub fn delay(&mut self, mpv: Handle, secs: f64) {
        self.delay = secs;
        if self.gate.ready() {
            for prop in ["sub-delay", "secondary-sub-delay"] {
                let _ = mpv_set_prop(mpv, prop, &format!("{secs:.3}"));
            }
        }
    }

    pub fn select(&mut self, mpv: Handle, state: &State, prop: &str, id: Option<i32>) {
        if self.gate.ready()
            && let Some(tracks) = &mut self.tracks
        {
            tracks.select(mpv, state, prop, id);
        }
    }

    pub fn refresh(&mut self, mpv: Handle, state: &State) {
        if let Some(tracks) = &mut self.tracks {
            tracks.refresh(mpv, state);
        }
    }

    pub fn seek(&mut self, mpv: Handle, state: &State, args: &[&str]) {
        if self.gate.ready() && mpv_cmd(mpv, args).is_ok() {
            self.telemetry.seek(state);
        }
    }

    /// Called synchronously before the next mpv_wait_event invalidates data.
    pub fn event(&mut self, mpv: Handle, state: &State, ev: &ffi::mpv_event) {
        match ev.event_id {
            ffi::MPV_EVENT_START_FILE => {
                if let Some(start) = unsafe { ev.data.cast::<ffi::mpv_event_start_file>().as_ref() }
                {
                    self.gate.start(start.playlist_entry_id);
                }
            }
            ffi::MPV_EVENT_FILE_LOADED if self.gate.loaded() => {
                self.delay(mpv, self.delay);
                if let Some(tracks) = &mut self.tracks {
                    tracks.loaded(mpv, state);
                }
                self.pause(mpv, Some(self.paused));
            }
            ffi::MPV_EVENT_COMMAND_REPLY if self.gate.ready() => {
                if let Some(tracks) = &mut self.tracks {
                    tracks.reply(mpv, state, ev.reply_userdata, ev.error);
                }
            }
            ffi::MPV_EVENT_SEEK | ffi::MPV_EVENT_PLAYBACK_RESTART if self.gate.ready() => {
                self.telemetry.event(mpv, state, ev.event_id);
            }
            ffi::MPV_EVENT_END_FILE => {
                if let Some(end) = unsafe { ev.data.cast::<ffi::mpv_event_end_file>().as_ref() }
                    && self.gate.matches(end.playlist_entry_id)
                {
                    if self.gate.ready() && end.reason == ffi::MPV_END_FILE_REASON_EOF
                        || end.reason == ffi::MPV_END_FILE_REASON_ERROR
                    {
                        self.telemetry.end(state, end);
                        self.retire(mpv);
                    } else {
                        self.stop(mpv, state);
                    }
                }
            }
            ffi::MPV_EVENT_QUEUE_OVERFLOW => {
                // A missing START_FILE breaks the only safe load binding.
                self.stop(mpv, state);
                let _ = mpv_cmd(mpv, &["stop"]);
            }
            _ => {}
        }
    }
}
