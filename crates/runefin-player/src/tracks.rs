//! Track selection for a single load. Intent is held as Jellyfin indexes until
//! mpv lists a matching row; only selections read back from mpv are published.
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use runefin_core::{ExternalSubtitle, MediaStream, MpvTrack, PlaybackSnapshot, TrackMap};
use serde_json::Value;

use crate::{LoadRequest, ffi};

/// Longer than the daemon's own 15 s sidecar fetch limit.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(20);
const READ_ATTEMPTS: usize = 3;

type State = Mutex<PlaybackSnapshot>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Audio,
    Sub,
    Secondary,
}

impl Slot {
    const ALL: [Self; 3] = [Self::Audio, Self::Sub, Self::Secondary];

    fn from_prop(prop: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.prop() == prop)
    }

    fn prop(self) -> &'static str {
        match self {
            Self::Audio => "aid",
            Self::Sub => "sid",
            Self::Secondary => "secondary-sid",
        }
    }

    /// The slot that competes for the same tracks.
    fn other(self) -> Option<Self> {
        match self {
            Self::Audio => None,
            Self::Sub => Some(Self::Secondary),
            Self::Secondary => Some(Self::Sub),
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Sub | Self::Secondary => "sub",
        }
    }
}

/// One value per [`Slot`], in `Slot::ALL` order.
type PerSlot = [Option<i32>; 3];

/// The mpv calls used here, so tests can script replies and refusals.
trait Port {
    fn get(&self, prop: &str) -> Option<Value>;
    fn set(&self, prop: &str, value: &str) -> Result<(), String>;
    fn run(&self, userdata: u64, args: &[&str]) -> Result<(), String>;
    fn abort(&self, userdata: u64);
}

struct Native(*mut ffi::mpv_handle);

impl Port for Native {
    fn get(&self, prop: &str) -> Option<Value> {
        crate::mpv_get_json(self.0, prop)
    }

    fn set(&self, prop: &str, value: &str) -> Result<(), String> {
        crate::mpv_set_prop(self.0, prop, value)
    }

    fn run(&self, userdata: u64, args: &[&str]) -> Result<(), String> {
        crate::mpv_cmd_async(self.0, userdata, args)
    }

    fn abort(&self, userdata: u64) {
        unsafe { ffi::mpv_abort_async_command(self.0, userdata) };
    }
}

/// One `track-list` read that agrees with `aid`, `sid` and `secondary-sid`.
struct View {
    tracks: Vec<MpvTrack>,
    selected: PerSlot,
}

impl View {
    /// `None` means unavailable, malformed or caught mid-switch. An empty list is valid.
    fn read(port: &impl Port) -> Option<Self> {
        (0..READ_ATTEMPTS).find_map(|_| Self::parse(port, &port.get("track-list")?))
    }

    fn parse(port: &impl Port, raw: &Value) -> Option<Self> {
        let mut view = Self {
            tracks: Vec::new(),
            selected: [None; 3],
        };
        let live = Slot::ALL.map(|slot| port.get(slot.prop()));
        for row in raw.as_array()? {
            let track = parse_row(row)?;
            if view
                .tracks
                .iter()
                .any(|t| t.kind == track.kind && t.id == track.id)
            {
                return None;
            }
            if track.selected && track.kind != "video" {
                let slot = slot_of(&live, row, &track)?;
                if view.selected[slot as usize].replace(track.id).is_some() {
                    return None;
                }
            }
            view.tracks.push(track);
        }
        // "no" reads as `false` or not at all; only the former is evidence.
        let agrees = live
            .iter()
            .zip(view.selected)
            .all(|(live, listed)| match live {
                Some(Value::Number(id)) => id.as_i64() == listed.map(i64::from),
                Some(Value::Bool(false)) => listed.is_none(),
                _ => true,
            });
        agrees.then_some(view)
    }

    fn has(&self, slot: Slot, id: i32) -> bool {
        self.tracks
            .iter()
            .any(|t| t.kind == slot.kind() && t.id == id)
    }
}

fn parse_row(row: &Value) -> Option<MpvTrack> {
    // `MpvTrack` defaults missing fields, so check the identity explicitly.
    let id = row.get("id")?.as_i64()?;
    let kind = row.get("type")?.as_str()?;
    if id <= 0 || !matches!(kind, "audio" | "video" | "sub") {
        return None;
    }
    serde_json::from_value(row.clone()).ok()
}

/// Both subtitle slots report `selected`, so `main-selection` tells them apart.
fn slot_of(live: &[Option<Value>; 3], row: &Value, track: &MpvTrack) -> Option<Slot> {
    if track.kind == "audio" {
        return Some(Slot::Audio);
    }
    match row.get("main-selection") {
        Some(order) => match order.as_i64()? {
            0 => Some(Slot::Sub),
            1 => Some(Slot::Secondary),
            _ => None,
        },
        None => [Slot::Sub, Slot::Secondary].into_iter().find(|slot| {
            live[*slot as usize].as_ref().and_then(Value::as_i64) == Some(track.id.into())
        }),
    }
}

struct Attachment {
    userdata: u64,
    jf_index: i32,
    since: Instant,
}

pub(crate) struct Tracks {
    generation: u64,
    streams: Vec<MediaStream>,
    /// Sidecars registered for this load, each with a distinct index and URL.
    sidecars: Vec<ExternalSubtitle>,
    /// Startup choices not applied yet, as Jellyfin indexes.
    want: PerSlot,
    /// Last confirmed subtitle selection, restored if `sub-add` disturbs it.
    confirmed: PerSlot,
    restore: bool,
    queue: VecDeque<ExternalSubtitle>,
    in_flight: Option<Attachment>,
    sequence: u16,
    live: bool,
    retired: bool,
}

impl Tracks {
    pub(crate) fn new(req: &LoadRequest, generation: u64) -> Self {
        let index = |i: Option<i32>| i.filter(|i| *i >= 0);
        let sub = index(req.jellyfin_sub_index);
        let want = [
            index(req.jellyfin_audio_index),
            sub,
            index(req.jellyfin_secondary_sub_index).filter(|i| Some(*i) != sub),
        ];

        let mut sidecars: Vec<ExternalSubtitle> = Vec::new();
        for sidecar in &req.external_subtitles {
            if sidecar.jf_index >= 0
                && !sidecar.url.is_empty()
                && !sidecars
                    .iter()
                    .any(|s| s.jf_index == sidecar.jf_index || s.url == sidecar.url)
            {
                sidecars.push(sidecar.clone());
            }
        }
        // Fetch what the viewer is waiting for first. The sort is stable.
        let mut queue = sidecars.clone();
        queue.sort_by_key(|s| match Some(s.jf_index) {
            i if i == want[Slot::Sub as usize] => 0,
            i if i == want[Slot::Secondary as usize] => 1,
            _ => 2,
        });

        Self {
            generation,
            streams: req.jellyfin_streams.clone(),
            sidecars,
            want,
            confirmed: [None; 3],
            restore: false,
            queue: queue.into(),
            in_flight: None,
            sequence: 0,
            live: false,
            retired: false,
        }
    }

    /// Call once, on the `FILE_LOADED` that belongs to this load.
    pub(crate) fn loaded(&mut self, mpv: *mut ffi::mpv_handle, state: &State) {
        self.on_loaded(&Native(mpv), state);
    }

    /// Selects a live mpv ID; `None` is Off. A rejected or failed switch keeps
    /// the previous selection.
    pub(crate) fn select(
        &mut self,
        mpv: *mut ffi::mpv_handle,
        state: &State,
        prop: &str,
        id: Option<i32>,
    ) {
        if let Err(error) = self.on_select(&Native(mpv), state, prop, id) {
            tracing::warn!(prop, ?id, error, "track switch failed");
        }
    }

    /// Re-reads mpv. Call on track property changes and from the periodic poll,
    /// which also drives the attachment timeout.
    pub(crate) fn refresh(&mut self, mpv: *mut ffi::mpv_handle, state: &State) {
        self.on_refresh(&Native(mpv), state);
    }

    /// Handles a `COMMAND_REPLY`. Replies to other commands or loads are ignored.
    pub(crate) fn reply(
        &mut self,
        mpv: *mut ffi::mpv_handle,
        state: &State,
        userdata: u64,
        error: i32,
    ) {
        self.on_reply(&Native(mpv), state, userdata, error);
    }

    /// Retires this load. Every later call is a no-op.
    pub(crate) fn cancel(&mut self, mpv: *mut ffi::mpv_handle) {
        self.on_cancel(&Native(mpv));
    }

    fn on_loaded(&mut self, port: &impl Port, state: &State) {
        if self.live || self.retired {
            return;
        }
        self.live = true;
        // mpv carries selections across files. Start from known values, and show
        // no subtitle rather than a wrong language while a sidecar loads.
        for (slot, value) in [
            (Slot::Secondary, "no"),
            (Slot::Sub, "no"),
            (Slot::Audio, "auto"),
        ] {
            if let Err(error) = port.set(slot.prop(), value) {
                tracing::warn!(error, "track reset failed");
            }
        }
        self.sync(port, state);
        self.pump(port);
    }

    fn on_refresh(&mut self, port: &impl Port, state: &State) {
        if !self.live {
            return;
        }
        if let Some(late) = self
            .in_flight
            .take_if(|op| op.since.elapsed() >= ATTACH_TIMEOUT)
        {
            port.abort(late.userdata);
            self.attach_failed(late.jf_index, "timed out");
        }
        self.sync(port, state);
        self.pump(port);
    }

    fn on_reply(&mut self, port: &impl Port, state: &State, userdata: u64, error: i32) {
        let Some(done) = self.in_flight.take_if(|op| op.userdata == userdata) else {
            return;
        };
        if error < 0 {
            self.attach_failed(done.jf_index, &format!("mpv error {error}"));
        }
        self.restore = true;
        self.sync(port, state);
        self.pump(port);
    }

    fn on_cancel(&mut self, port: &impl Port) {
        if let Some(op) = self.in_flight.take() {
            port.abort(op.userdata);
        }
        self.queue.clear();
        self.want = [None; 3];
        self.live = false;
        self.retired = true;
    }

    fn on_select(
        &mut self,
        port: &impl Port,
        state: &State,
        prop: &str,
        id: Option<i32>,
    ) -> Result<(), String> {
        let slot = Slot::from_prop(prop).ok_or("not a track property")?;
        if !self.live {
            return Err("no file is loaded".into());
        }
        let view = View::read(port).ok_or("track list unavailable")?;
        let target = plan(&view, slot, id)?;
        // The user's choice outranks whatever startup still had queued.
        self.want[slot as usize] = None;
        if let Some(other) = slot.other()
            && ((slot == Slot::Sub && id.is_none())
                || (id.is_some() && self.bound(&view, other) == id))
        {
            self.want[other as usize] = None;
        }
        let (view, result) = self.apply(port, view, target);
        if let Some(view) = view {
            self.publish(state, view);
        }
        result
    }

    /// Reads mpv, applies any startup choice that can now be bound, publishes.
    fn sync(&mut self, port: &impl Port, state: &State) {
        let Some(mut view) = View::read(port) else {
            return;
        };
        if std::mem::take(&mut self.restore) {
            let mut target = view.selected;
            for slot in [Slot::Sub, Slot::Secondary] {
                let id = self.confirmed[slot as usize];
                if id.is_none_or(|id| view.has(slot, id)) {
                    target[slot as usize] = id;
                }
            }
            let (next, result) = self.apply(port, view, target);
            if let Err(error) = result {
                tracing::warn!(error, "could not restore subtitles after sub-add");
            }
            let Some(next) = next else { return };
            view = next;
        }
        for slot in Slot::ALL {
            let Some(id) = self.bound(&view, slot) else {
                continue;
            };
            let index = self.want[slot as usize].take();
            // Startup slots never share a track, so the user put it there.
            if slot
                .other()
                .is_some_and(|other| view.selected[other as usize] == Some(id))
            {
                continue;
            }
            let result = match plan(&view, slot, Some(id)) {
                Ok(target) => {
                    let (next, result) = self.apply(port, view, target);
                    let Some(next) = next else { return };
                    view = next;
                    result
                }
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::warn!(prop = slot.prop(), ?index, error, "saved track not applied");
            }
        }
        self.publish(state, view);
    }

    fn map(&self, view: &View) -> TrackMap {
        TrackMap::resolve(&self.streams, &view.tracks, &self.sidecars)
    }

    /// Live ID of the startup choice for `slot`, if it is pending and listed.
    fn bound(&self, view: &View, slot: Slot) -> Option<i32> {
        let index = self.want[slot as usize]?;
        let map = self.map(view);
        let id = map.mpv_id(index)?;
        // mpv IDs repeat across kinds; a stale index may now name a video stream.
        (map.jf_index(slot.kind(), id) == Some(index)).then_some(id)
    }

    /// Moves mpv to `target` and verifies it, or puts the touched slots back.
    /// The returned view is the latest read, `None` if mpv became unreadable.
    fn apply(
        &mut self,
        port: &impl Port,
        before: View,
        target: PerSlot,
    ) -> (Option<View>, Result<(), String>) {
        let prior = before.selected;
        let touched: Vec<Slot> = Slot::ALL
            .into_iter()
            .filter(|s| prior[*s as usize] != target[*s as usize])
            .collect();
        let settled = |view: &View, want: &PerSlot| {
            touched
                .iter()
                .all(|s| view.selected[*s as usize] == want[*s as usize])
        };
        if touched.is_empty() {
            self.confirmed = target;
            return (Some(before), Ok(()));
        }

        let written = write(port, &touched, &target);
        let after = View::read(port);
        if after.as_ref().is_some_and(|view| settled(view, &target)) {
            self.confirmed = target;
            return (after, Ok(()));
        }

        let error = written
            .err()
            .unwrap_or_else(|| "mpv did not keep the selection".into());
        let undone = write(port, &touched, &prior);
        let after = View::read(port);
        self.confirmed = prior;
        let error = if undone.is_ok() && after.as_ref().is_some_and(|v| settled(v, &prior)) {
            error
        } else {
            format!("{error}; the previous selection could not be verified")
        };
        (after, Err(error))
    }

    /// Starts the next sidecar. One at a time: mpv runs `sub-add` on threads, so
    /// parallel adds would finish, and be numbered, in any order.
    fn pump(&mut self, port: &impl Port) {
        while self.live && self.in_flight.is_none() {
            let Some(sidecar) = self.queue.pop_front() else {
                return;
            };
            let hearing_impaired = self
                .streams
                .iter()
                .any(|s| s.index == sidecar.jf_index && s.is_hearing_impaired);
            let mut flags = String::from("auto");
            if hearing_impaired {
                flags.push_str("+hearing-impaired");
            }
            if sidecar.is_forced {
                flags.push_str("+forced");
            }
            // Without a title mpv shows the URL's file name.
            let title = if sidecar.title.is_empty() {
                "External subtitle"
            } else {
                &sidecar.title
            };
            let mut args = vec!["sub-add", &sidecar.url, &flags, title];
            args.extend(sidecar.language.as_deref().filter(|l| !l.is_empty()));

            self.sequence = self.sequence.wrapping_add(1);
            let userdata = userdata(self.generation, self.sequence);
            match port.run(userdata, &args) {
                Ok(()) => {
                    self.in_flight = Some(Attachment {
                        userdata,
                        jf_index: sidecar.jf_index,
                        since: Instant::now(),
                    });
                }
                // The error text can quote the command, so keep it out of logs.
                Err(_) => self.attach_failed(sidecar.jf_index, "command rejected"),
            }
        }
    }

    /// Drops the startup choice that needed this sidecar. Off is not inferred.
    fn attach_failed(&mut self, jf_index: i32, reason: &str) {
        tracing::warn!(jf_index, reason, "sidecar subtitle unavailable");
        for slot in [Slot::Sub, Slot::Secondary] {
            if self.want[slot as usize] == Some(jf_index) {
                self.want[slot as usize] = None;
            }
        }
    }

    fn publish(&self, state: &State, view: View) {
        let map = self.map(&view);
        let [audio, sub, secondary] = view.selected;
        let mut tracks = view.tracks;
        for track in &mut tracks {
            track.external_filename = None;
        }
        let Ok(mut s) = state.lock() else { return };
        if !s.active || s.load_gen != self.generation {
            return;
        }
        s.tracks = tracks;
        s.audio_index = audio;
        s.subtitle_index = sub;
        s.secondary_subtitle_index = secondary;
        s.active_audio_jf_index = audio.and_then(|id| map.jf_index("audio", id));
        s.active_sub_jf_index = sub.and_then(|id| map.jf_index("sub", id));
    }
}

/// The full selection after putting `id` in `slot`. One subtitle never fills both
/// slots: choosing it for the other slot moves it. Primary Off clears both.
fn plan(view: &View, slot: Slot, id: Option<i32>) -> Result<PerSlot, String> {
    const SUB: usize = Slot::Sub as usize;
    const SECONDARY: usize = Slot::Secondary as usize;
    let mut target = view.selected;
    if id.is_some_and(|id| !view.has(slot, id)) {
        return Err("no such track in this file".into());
    }
    if slot == Slot::Secondary && id.is_some() && target[SUB] == id {
        target[SUB] = None;
    }
    if slot == Slot::Sub && (id.is_none() || target[SECONDARY] == id) {
        target[SECONDARY] = None;
    }
    target[slot as usize] = id;
    Ok(target)
}

/// Writes every touched slot, even after an error, and returns the first error.
/// mpv ignores a track that the other subtitle slot holds, so clear before setting.
fn write(port: &impl Port, touched: &[Slot], target: &PerSlot) -> Result<(), String> {
    let mut result = Ok(());
    let clears = touched.iter().filter(|s| s.kind() == "sub");
    let sets = touched
        .iter()
        .filter(|s| **s == Slot::Audio || target[**s as usize].is_some());
    for (slot, id) in clears
        .map(|s| (s, None))
        .chain(sets.map(|s| (s, target[*s as usize])))
    {
        let value = id.map_or_else(|| "no".into(), |id| id.to_string());
        result = result.and(port.set(slot.prop(), &value));
    }
    result
}

/// Unique per load and command. The top bit keeps clear of small observer IDs.
fn userdata(generation: u64, sequence: u16) -> u64 {
    (1 << 63) | ((generation & ((1 << 47) - 1)) << 16) | u64::from(sequence)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use serde_json::json;

    use super::*;

    const GENERATION: u64 = 7;

    /// Enough of mpv to list, select, refuse and attach tracks.
    #[derive(Default)]
    struct Fake {
        rows: RefCell<Vec<Value>>,
        selected: Cell<PerSlot>,
        unreadable: Cell<bool>,
        /// Makes this slot's property disagree with the list.
        stale: Cell<Option<(Slot, i32)>>,
        /// Accept this write but select nothing, as mpv does for bad IDs.
        refuse: Cell<&'static str>,
        sets: RefCell<Vec<String>>,
        runs: RefCell<Vec<(u64, Vec<String>)>>,
        aborts: RefCell<Vec<u64>>,
    }

    impl Port for Fake {
        fn get(&self, prop: &str) -> Option<Value> {
            if self.unreadable.get() {
                return None;
            }
            if let Some(slot) = Slot::from_prop(prop) {
                let id = self.selected.get()[slot as usize];
                let stale = self.stale.get().filter(|(s, _)| *s == slot);
                return stale.map(|(_, id)| id).or(id).map(Value::from);
            }
            assert_eq!(prop, "track-list");
            let rows = self.rows.borrow();
            let rows = rows.iter().cloned().map(|mut row| {
                for slot in Slot::ALL {
                    if row["type"] == slot.kind()
                        && row["id"].as_i64() == self.selected.get()[slot as usize].map(i64::from)
                    {
                        row["selected"] = true.into();
                        row["main-selection"] = i32::from(slot == Slot::Secondary).into();
                    }
                }
                row
            });
            Some(rows.collect())
        }

        fn set(&self, prop: &str, value: &str) -> Result<(), String> {
            let write = format!("{prop}={value}");
            let refused = self.refuse.get() == write;
            self.sets.borrow_mut().push(write);
            let slot = Slot::from_prop(prop).unwrap();
            let id = match value {
                "auto" => Some(1),
                other => other.parse().ok(),
            };
            let listed = |id: &i32| {
                let mut rows = self.rows.borrow().clone().into_iter();
                rows.any(|r| r["type"] == slot.kind() && r["id"] == *id)
            };
            let mut selected = self.selected.get();
            let id = id.filter(|id| !refused && listed(id));
            let other = match slot {
                Slot::Audio => None,
                Slot::Sub => selected[2],
                Slot::Secondary => selected[1],
            };
            if id.is_none() || id != other {
                selected[slot as usize] = id;
            }
            self.selected.set(selected);
            Ok(())
        }

        fn run(&self, userdata: u64, args: &[&str]) -> Result<(), String> {
            let args = args.iter().map(|a| a.to_string()).collect();
            self.runs.borrow_mut().push((userdata, args));
            Ok(())
        }

        fn abort(&self, userdata: u64) {
            self.aborts.borrow_mut().push(userdata);
        }
    }

    impl Fake {
        /// Nichijou S1E2: sidecars 0-2 are prepended, French ASS is embedded.
        fn nichijou() -> Self {
            let fake = Self::default();
            *fake.rows.borrow_mut() = vec![
                json!({"id":1,"type":"video","ff-index":0,"codec":"h264"}),
                json!({"id":1,"type":"audio","ff-index":1,"codec":"aac","lang":"jpn"}),
                json!({"id":2,"type":"audio","ff-index":2,"codec":"aac","lang":"eng"}),
                json!({"id":1,"type":"sub","ff-index":3,"codec":"ass","lang":"fre"}),
            ];
            fake
        }

        fn url(&self) -> String {
            self.runs.borrow().last().unwrap().1[1].clone()
        }

        /// Lists the sidecar mpv was last asked for.
        fn attach(&self, id: i32) {
            let url = self.url();
            self.rows.borrow_mut().push(json!({
                "id":id,"type":"sub","external":true,"external-filename":url,"ff-index":0
            }));
        }

        fn last_userdata(&self) -> u64 {
            self.runs.borrow().last().unwrap().0
        }
    }

    fn sidecar(jf_index: i32) -> ExternalSubtitle {
        ExternalSubtitle {
            jf_index,
            url: format!("http://127.0.0.1/proxy/sub/{jf_index}"),
            language: Some("eng".into()),
            ..Default::default()
        }
    }

    fn request(audio: Option<i32>, sub: Option<i32>, secondary: Option<i32>) -> LoadRequest {
        let rows = [
            ("Subtitle", "ass", "eng"),
            ("Subtitle", "srt", "eng"),
            ("Subtitle", "srt", "eng"),
            ("Video", "h264", ""),
            ("Audio", "aac", "jpn"),
            ("Audio", "aac", "eng"),
            ("Subtitle", "ass", "fre"),
        ];
        let streams = rows
            .iter()
            .enumerate()
            .map(|(i, (kind, codec, lang))| MediaStream {
                index: i as i32,
                stream_type: kind.to_string(),
                codec: codec.to_string(),
                language: (!lang.is_empty()).then(|| lang.to_string()),
                is_external: i < 3,
                is_hearing_impaired: i == 1,
                ..Default::default()
            });
        LoadRequest {
            item_id: "episode".into(),
            url: String::new(),
            title: String::new(),
            subtitle_line: String::new(),
            series_id: None,
            start_secs: 0.0,
            jellyfin_audio_index: audio,
            jellyfin_sub_index: sub,
            jellyfin_secondary_sub_index: secondary,
            jellyfin_streams: streams.collect(),
            external_subtitles: (0..3).map(sidecar).collect(),
            sub_delay_secs: 0.0,
            speed: 1.0,
            audio_device_override: None,
        }
    }

    fn state() -> State {
        Mutex::new(PlaybackSnapshot {
            active: true,
            load_gen: GENERATION,
            ..Default::default()
        })
    }

    fn start(fake: &Fake, req: &LoadRequest) -> (Tracks, State) {
        let (mut tracks, state) = (Tracks::new(req, GENERATION), state());
        tracks.on_loaded(fake, &state);
        (tracks, state)
    }

    fn ids(state: &State) -> PerSlot {
        let s = state.lock().unwrap();
        [s.audio_index, s.subtitle_index, s.secondary_subtitle_index]
    }

    fn jellyfin(state: &State) -> (Option<i32>, Option<i32>) {
        let s = state.lock().unwrap();
        (s.active_audio_jf_index, s.active_sub_jf_index)
    }

    #[test]
    fn saved_sidecar_is_fetched_first_and_bound_by_url() {
        let fake = Fake::nichijou();
        let (mut tracks, state) = start(&fake, &request(Some(5), Some(2), None));
        assert_eq!(ids(&state), [Some(2), None, None], "French must not show");
        assert_eq!(fake.url(), sidecar(2).url);
        assert_eq!(fake.runs.borrow().len(), 1, "adds are serialized");

        fake.attach(9);
        tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
        assert_eq!(ids(&state), [Some(2), Some(9), None]);
        assert_eq!(jellyfin(&state), (Some(5), Some(2)));
        assert_eq!(fake.url(), sidecar(0).url);
        let s = state.lock().unwrap();
        assert!(s.tracks.iter().all(|t| t.external_filename.is_none()));
    }

    #[test]
    fn each_sidecar_is_added_once_whichever_event_comes_first() {
        let fake = Fake::nichijou();
        let mut req = request(None, Some(0), Some(1));
        req.external_subtitles.push(sidecar(1));
        req.external_subtitles.push(ExternalSubtitle {
            jf_index: 8,
            ..sidecar(2)
        });
        let (mut tracks, state) = start(&fake, &req);
        fake.attach(5);
        // The property change beats the reply.
        tracks.on_refresh(&fake, &state);
        assert_eq!(ids(&state), [Some(1), Some(5), None]);
        assert_eq!(fake.runs.borrow().len(), 1);
        tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
        let hearing_impaired = fake.runs.borrow()[1].1[2].clone();
        assert_eq!(hearing_impaired, "auto+hearing-impaired");
        // The reply beats the row.
        tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
        assert_eq!(ids(&state)[2], None);
        fake.rows.borrow_mut().push(json!({
            "id":6,"type":"sub","external":true,"external-filename":sidecar(1).url
        }));
        tracks.on_refresh(&fake, &state);
        assert_eq!(ids(&state), [Some(1), Some(5), Some(6)]);
        tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
        tracks.on_loaded(&fake, &state);
        assert_eq!(fake.runs.borrow().len(), 3);
    }

    #[test]
    fn user_choice_beats_the_pending_startup_choice() {
        let fake = Fake::nichijou();
        let (mut tracks, state) = start(&fake, &request(None, Some(2), None));
        tracks.on_select(&fake, &state, "sid", Some(1)).unwrap();
        assert_eq!(jellyfin(&state).1, Some(6));
        fake.attach(2);
        tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
        assert_eq!(ids(&state)[1], Some(1));

        tracks.on_select(&fake, &state, "sid", None).unwrap();
        fake.attach(3);
        // `auto` let mpv pick something by itself.
        fake.selected.set([Some(1), Some(3), None]);
        tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
        assert_eq!(ids(&state)[1], None);
    }

    #[test]
    fn failed_or_stuck_sidecars_do_not_block_the_rest() {
        let fake = Fake::nichijou();
        let (mut tracks, state) = start(&fake, &request(None, Some(2), None));
        let first = fake.last_userdata();
        tracks.on_reply(&fake, &state, first, -13);
        assert_eq!(tracks.want, [None; 3]);
        assert_eq!(fake.runs.borrow().len(), 2);

        let stuck = fake.last_userdata();
        tracks.in_flight.as_mut().unwrap().since -= ATTACH_TIMEOUT;
        tracks.on_refresh(&fake, &state);
        assert_eq!(*fake.aborts.borrow(), [stuck]);
        assert_eq!(fake.runs.borrow().len(), 3);
        tracks.on_reply(&fake, &state, stuck, -20);
        assert!(
            tracks.in_flight.is_some(),
            "late reply hit the wrong command"
        );
    }

    #[test]
    fn one_subtitle_never_fills_both_slots() {
        let fake = Fake::nichijou();
        let (mut tracks, state) = start(&fake, &request(None, Some(6), Some(0)));
        fake.attach(4);
        tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
        assert_eq!(ids(&state)[1..], [Some(1), Some(4)]);

        // Choosing either one for the other slot moves it.
        tracks
            .on_select(&fake, &state, "secondary-sid", Some(1))
            .unwrap();
        assert_eq!(ids(&state)[1..], [None, Some(1)]);
        tracks.on_select(&fake, &state, "sid", Some(1)).unwrap();
        assert_eq!(ids(&state)[1..], [Some(1), None]);
        tracks
            .on_select(&fake, &state, "secondary-sid", Some(4))
            .unwrap();
        tracks.on_select(&fake, &state, "sid", Some(4)).unwrap();
        assert_eq!(ids(&state)[1..], [Some(4), None]);
        tracks
            .on_select(&fake, &state, "secondary-sid", Some(1))
            .unwrap();
        tracks.on_select(&fake, &state, "sid", None).unwrap();
        assert_eq!(ids(&state)[1..], [None, None]);

        let same = Tracks::new(&request(None, Some(2), Some(2)), GENERATION);
        assert_eq!(same.want, [None, Some(2), None]);
    }

    #[test]
    fn pending_startup_choice_does_not_take_the_users_track() {
        for (prop, saved, expected) in [
            ("sid", [None, Some(2)], [Some(4), None]),
            ("secondary-sid", [Some(2), None], [None, Some(4)]),
        ] {
            let fake = Fake::nichijou();
            let (mut tracks, state) = start(&fake, &request(None, saved[0], saved[1]));
            // The user picks the row before its add is acknowledged.
            fake.attach(4);
            tracks.on_select(&fake, &state, prop, Some(4)).unwrap();
            assert_eq!(tracks.want, [None; 3]);
            tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
            assert_eq!(ids(&state)[1..], expected);

            // Same collision, but only recognised once the row binds.
            tracks.want = [None, saved[0], saved[1]];
            tracks.on_refresh(&fake, &state);
            assert_eq!(tracks.want, [None; 3]);
            assert_eq!(ids(&state)[1..], expected);
        }
    }

    #[test]
    fn refused_switch_restores_both_subtitles() {
        let fake = Fake::nichijou();
        let (mut tracks, state) = start(&fake, &request(None, Some(6), Some(0)));
        fake.attach(4);
        tracks.on_reply(&fake, &state, fake.last_userdata(), 0);
        fake.refuse.set("sid=4");
        let error = tracks.on_select(&fake, &state, "sid", Some(4)).unwrap_err();
        assert_eq!(error, "mpv did not keep the selection");
        assert_eq!(ids(&state)[1..], [Some(1), Some(4)]);

        let before = fake.sets.borrow().len();
        assert!(tracks.on_select(&fake, &state, "sid", Some(99)).is_err());
        assert!(tracks.on_select(&fake, &state, "volume", Some(1)).is_err());
        assert_eq!(fake.sets.borrow().len(), before);
    }

    #[test]
    fn malformed_lists_are_not_published_as_off() {
        let fake = Fake::nichijou();
        let (mut tracks, state) = start(&fake, &request(Some(4), Some(6), None));
        assert_eq!(jellyfin(&state), (Some(4), Some(6)));
        let bad = [
            json!({"id":0,"type":"sub"}),
            json!({"id":3}),
            json!({"id":"3","type":"sub"}),
            json!({"id":1,"type":"sub"}),
            json!({"id":5_000_000_000_i64,"type":"sub"}),
            json!({"id":3,"type":"sub","selected":true,"main-selection":7}),
            json!({"id":3,"type":"sub","selected":true,"main-selection":0}),
        ];
        for row in bad {
            fake.rows.borrow_mut().push(row.clone());
            assert!(View::read(&fake).is_none(), "{row}");
            tracks.on_refresh(&fake, &state);
            assert_eq!(ids(&state), [Some(1), Some(1), None]);
            fake.rows.borrow_mut().pop();
        }
        for slot in Slot::ALL {
            fake.stale.set(Some((slot, 9)));
            assert!(View::read(&fake).is_none(), "{slot:?} disagrees");
        }
        fake.stale.set(None);
        assert!(View::read(&fake).is_some());
        fake.unreadable.set(true);
        assert!(tracks.on_select(&fake, &state, "sid", None).is_err());
        assert_eq!(ids(&state)[1], Some(1));
        assert!(View::parse(&fake, &json!([])).is_some());
        assert!(View::parse(&fake, &json!({})).is_none());
    }

    #[test]
    fn an_index_of_another_kind_is_never_selected() {
        let fake = Fake::nichijou();
        // Index 3 is the video in this episode's layout.
        let (_, state) = start(&fake, &request(Some(6), Some(3), None));
        assert_eq!(ids(&state), [Some(1), None, None]);
    }

    #[test]
    fn retired_loads_neither_act_nor_publish() {
        let fake = Fake::nichijou();
        let (mut tracks, state) = start(&fake, &request(None, Some(2), None));
        let pending = fake.last_userdata();
        state.lock().unwrap().load_gen += 1;
        state.lock().unwrap().tracks.clear();
        tracks.on_refresh(&fake, &state);
        assert!(state.lock().unwrap().tracks.is_empty());

        tracks.on_cancel(&fake);
        assert_eq!(*fake.aborts.borrow(), [pending]);
        let (sets, runs) = (fake.sets.borrow().len(), fake.runs.borrow().len());
        fake.attach(2);
        tracks.on_reply(&fake, &state, pending, 0);
        tracks.on_refresh(&fake, &state);
        tracks.on_loaded(&fake, &state);
        assert!(tracks.on_select(&fake, &state, "sid", Some(1)).is_err());
        assert_eq!(fake.sets.borrow().len(), sets);
        assert_eq!(fake.runs.borrow().len(), runs);
        assert_ne!(userdata(1, 1), userdata(2, 1));
        assert_ne!(userdata(1, 1), userdata(1, 2));
    }

    struct Handle(*mut ffi::mpv_handle);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { ffi::mpv_terminate_destroy(self.0) };
        }
    }

    impl Handle {
        fn wait(&self, mut done: impl FnMut(&ffi::mpv_event) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if done(unsafe { &*ffi::mpv_wait_event(self.0, 0.05) }) {
                    return;
                }
            }
            panic!("mpv did not get there in time");
        }
    }

    #[test]
    fn real_mpv_attaches_and_switches_sidecars() {
        let dir = std::env::temp_dir().join(format!("runefin-tracks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut req = request(Some(5), Some(2), Some(0));
        // The synthetic input below has raw video and two silent audio tracks.
        // Leave codec unspecified to exercise the video-anchored ff-index map.
        for stream in &mut req.jellyfin_streams[3..] {
            stream.codec.clear();
            stream.language = None;
        }
        // Index 1 stays missing, so its add fails between two good ones.
        for i in [0, 1, 2] {
            let path = dir.join(format!("{i}.srt"));
            if i != 1 {
                std::fs::write(
                    &path,
                    format!("1\n00:00:00,000 --> 00:00:30,000\nline {i}\n"),
                )
                .unwrap();
            }
            req.external_subtitles[i].url = path.to_str().unwrap().into();
        }

        let mpv = Handle(unsafe { ffi::mpv_create() });
        for (key, value) in [
            ("vo", "null"),
            ("ao", "null"),
            ("idle", "yes"),
            ("pause", "yes"),
        ] {
            crate::mpv_set_opt(mpv.0, key, value).unwrap();
        }
        assert!(unsafe { ffi::mpv_initialize(mpv.0) } >= 0);
        let source = "av://lavfi:testsrc=d=30[out0];anullsrc=d=30[out1];anullsrc=d=30[out2]";
        crate::mpv_cmd(mpv.0, &["loadfile", source, "replace"]).unwrap();
        mpv.wait(|ev| ev.event_id == ffi::MPV_EVENT_FILE_LOADED);

        let state = state();
        let mut tracks = Tracks::new(&req, GENERATION);
        tracks.loaded(mpv.0, &state);
        assert_eq!(ids(&state), [Some(2), None, None]);
        assert_eq!(jellyfin(&state).0, Some(5));
        tracks.select(mpv.0, &state, "aid", Some(1));
        assert_eq!(jellyfin(&state).0, Some(4));
        assert_eq!(ids(&state), [Some(1), None, None]);
        mpv.wait(|ev| {
            if ev.event_id == ffi::MPV_EVENT_COMMAND_REPLY {
                tracks.reply(mpv.0, &state, ev.reply_userdata, ev.error);
            }
            tracks.in_flight.is_none() && tracks.queue.is_empty()
        });
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(ids(&state), [Some(1), Some(1), Some(2)]);
        assert_eq!(jellyfin(&state).1, Some(2));
        let external = |s: &State| {
            s.lock()
                .unwrap()
                .tracks
                .iter()
                .filter(|t| t.external)
                .count()
        };
        assert_eq!(external(&state), 2);

        tracks.select(mpv.0, &state, "sid", Some(2));
        assert_eq!(ids(&state), [Some(1), Some(2), None]);
        assert_eq!(jellyfin(&state).1, Some(0));
        tracks.select(mpv.0, &state, "sid", Some(42));
        assert_eq!(ids(&state)[1], Some(2));
        tracks.select(mpv.0, &state, "secondary-sid", Some(2));
        assert_eq!(ids(&state)[1..], [None, Some(2)]);
        tracks.select(mpv.0, &state, "sid", Some(1));
        assert_eq!(ids(&state)[1..], [Some(1), Some(2)]);
        tracks.select(mpv.0, &state, "sid", None);
        tracks.select(mpv.0, &state, "aid", None);
        assert_eq!(ids(&state), [None; 3]);
        tracks.cancel(mpv.0);
    }
}
