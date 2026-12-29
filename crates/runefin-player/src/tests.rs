use std::ffi::{CStr, CString, c_char, c_int};
use std::mem::{MaybeUninit, offset_of, size_of};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::native_surface::linux::{DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR};

use crate::dmabuf_pool::{
    DmabufPool, EglGbmContext, SLOT_COUNT, SlotLease, SlotTracker, is_intel_ccs_modifier,
    preferred_modifiers,
};
use crate::ffi;
use crate::playback::LoadGate;
use crate::select_hwdec;

// ---- hardware decode & modifier safety ----

#[test]
fn select_hwdec_matches_active_gpu_without_waking_dgpu_or_direct_vaapi() {
    assert_eq!(select_hwdec("Mesa Intel(R) Graphics (ARL)"), "vaapi-copy");
    assert_eq!(select_hwdec("AMD Radeon 890M"), "vaapi-copy");
    assert_eq!(
        select_hwdec("NVIDIA GeForce RTX 5070 Ti Laptop GPU"),
        "nvdec-copy,vaapi-copy"
    );
}

#[test]
fn preferred_modifiers_excludes_intel_ccs_and_prefers_4_tiled() {
    const X_TILED: u64 = 0x0100_0000_0000_0001;
    const FOUR_TILED: u64 = 0x0100_0000_0000_0009;
    const MTL_RC_CCS: u64 = 0x0100_0000_0000_000d;
    const MTL_RC_CCS_CC: u64 = 0x0100_0000_0000_000f;

    assert!(!is_intel_ccs_modifier(DRM_FORMAT_MOD_LINEAR));
    assert!(!is_intel_ccs_modifier(X_TILED));
    assert!(!is_intel_ccs_modifier(FOUR_TILED));
    assert!(is_intel_ccs_modifier(MTL_RC_CCS));
    assert!(is_intel_ccs_modifier(MTL_RC_CCS_CC));

    let chosen = preferred_modifiers(&[
        DRM_FORMAT_MOD_LINEAR,
        X_TILED,
        FOUR_TILED,
        MTL_RC_CCS,
        MTL_RC_CCS_CC,
    ]);
    assert_eq!(chosen, vec![FOUR_TILED, X_TILED, DRM_FORMAT_MOD_LINEAR]);
}

// ---- load gate ----

#[test]
fn load_gate_is_closed_by_default() {
    let mut gate = LoadGate::default();
    assert!(!gate.ready());
    assert!(!gate.matches(0));
    assert!(!gate.loaded());
    gate.start(0);
    assert!(!gate.loaded());
    assert!(!gate.ready());
}

#[test]
fn load_gate_opens_once_per_load() {
    let mut gate = LoadGate::default();
    gate.begin(7);
    assert!(gate.matches(7));
    assert!(!gate.matches(8));
    assert!(!gate.loaded(), "FILE_LOADED before START_FILE");
    gate.start(7);
    assert!(!gate.ready(), "started is not loaded");
    assert!(gate.loaded());
    assert!(gate.ready());
    assert!(
        !gate.loaded(),
        "a repeated FILE_LOADED must not re-apply tracks"
    );
    assert!(gate.ready());
}

#[test]
fn load_gate_ignores_the_replaced_files_events() {
    let mut gate = LoadGate::default();
    gate.begin(1);
    gate.start(1);
    // B replaces A while A's FILE_LOADED is still queued.
    gate.begin(2);
    assert!(!gate.loaded());
    assert!(!gate.matches(1));
    gate.start(1);
    assert!(!gate.loaded());
    assert!(!gate.ready());
    gate.start(2);
    assert!(gate.loaded());
    assert!(gate.ready());
}

#[test]
fn load_gate_begin_retires_a_ready_load() {
    let mut gate = LoadGate::default();
    gate.begin(1);
    let first = gate.generation;
    gate.start(1);
    assert!(gate.loaded());
    gate.begin(2);
    assert!(gate.generation > first);
    assert!(!gate.ready());
}

#[test]
fn load_gate_stop_closes_until_the_next_load() {
    let mut gate = LoadGate::default();
    gate.begin(3);
    let before = gate.generation;
    gate.start(3);
    gate.stop();
    assert!(!gate.loaded(), "FILE_LOADED queued before stop");
    assert!(!gate.ready());
    assert!(!gate.matches(3));
    gate.begin(4);
    assert!(gate.generation > before);
    gate.start(4);
    assert!(gate.loaded());
}

// ---- slot leases ----

fn exhaust(tracker: &Arc<SlotTracker>) -> Vec<SlotLease> {
    (0..SLOT_COUNT)
        .map(|_| tracker.acquire().expect("free slot"))
        .collect()
}

#[test]
fn leases_are_distinct_and_exhaustion_times_out() {
    let tracker = Arc::new(SlotTracker::new());
    let mut leases = exhaust(&tracker);
    let mut slots: Vec<_> = leases.iter().map(SlotLease::index).collect();
    slots.sort_unstable();
    assert_eq!(slots, (0..SLOT_COUNT).collect::<Vec<_>>());

    let start = Instant::now();
    assert!(tracker.acquire().is_none());
    assert!(start.elapsed() >= Duration::from_millis(40));

    let freed = leases.remove(1);
    let idx = freed.index();
    drop(freed);
    assert_eq!(tracker.acquire().expect("released slot").index(), idx);
}

#[test]
fn a_dropped_frame_callback_releases_its_lease() {
    let tracker = Arc::new(SlotTracker::new());
    let mut leases = exhaust(&tracker);
    let lease = leases.pop().expect("lease");
    let idx = lease.index();
    // Rune drops `on_read` without calling it for frames it never drew.
    let on_read: Box<dyn FnOnce() + Send> = Box::new(move || drop(lease));
    drop(on_read);
    assert_eq!(tracker.acquire().expect("released slot").index(), idx);
}

#[test]
fn old_pool_leases_never_free_slots_in_a_replacement_pool() {
    let old = Arc::new(SlotTracker::new());
    let old_leases = exhaust(&old);
    let new = Arc::new(SlotTracker::new());
    let new_leases = exhaust(&new);

    // Rune retires the old pool's frames after the resize, from another thread.
    std::thread::spawn(move || drop(old_leases))
        .join()
        .expect("release thread");
    assert!(new.acquire().is_none(), "old lease freed a live new slot");
    assert_eq!(exhaust(&old).len(), SLOT_COUNT);

    drop(new_leases);
    assert_eq!(exhaust(&new).len(), SLOT_COUNT);
}

#[test]
fn a_lease_outlives_its_pool() {
    let tracker = Arc::new(SlotTracker::new());
    let weak = Arc::downgrade(&tracker);
    let lease = tracker.acquire().expect("free slot");
    drop(tracker);
    assert!(weak.upgrade().is_some());
    drop(lease);
    assert!(weak.upgrade().is_none());
}

// ---- EGL init (hardware) ----

fn fds_open_on(prefix: &str) -> usize {
    std::fs::read_dir("/proc/self/fd")
        .expect("/proc/self/fd")
        .flatten()
        .filter(|e| {
            std::fs::read_link(e.path()).is_ok_and(|t| t.to_string_lossy().starts_with(prefix))
        })
        .count()
}

/// `cargo test -p runefin-player -- --ignored egl_init`
#[test]
#[ignore = "needs a DRM render node"]
fn egl_init_and_pool_teardown_close_every_fd() {
    let mut tested = 0;
    let mut pools = 0;
    for n in 128..136 {
        let node = format!("/dev/dri/renderD{n}");
        // The first context also warms per-process driver state.
        match EglGbmContext::new(&node) {
            Ok(ctx) => drop(ctx),
            Err(e) => {
                eprintln!("skipping {node}: {e}");
                continue;
            }
        }
        let baseline = fds_open_on(&node);
        for missing in [
            "eglCreateImageKHR",
            "eglDestroyImageKHR",
            "glEGLImageTargetTexture2DOES",
        ] {
            for _ in 0..8 {
                let err = EglGbmContext::with_proc_loader(&node, |name| {
                    let cname = CString::new(name).expect("cstr");
                    let ptr = unsafe { ffi::eglGetProcAddress(cname.as_ptr()) };
                    (name != missing && !ptr.is_null()).then_some(ptr)
                })
                .err()
                .expect("init must fail");
                assert_eq!(err, format!("missing {missing}"));
            }
            assert_eq!(fds_open_on(&node), baseline, "{node}: leak at {missing}");
        }
        for _ in 0..8 {
            drop(EglGbmContext::new(&node).expect("init after failures"));
        }
        assert_eq!(fds_open_on(&node), baseline, "{node}: leak on drop");

        let ctx = EglGbmContext::new(&node).expect("init");
        let formats = [(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR)];
        match DmabufPool::new(&ctx, [640, 360], &formats, false) {
            Ok(mut pool) => {
                assert_eq!(pool.slots.len(), SLOT_COUNT);
                let held = pool.slots[0].buffer.clone();
                pool.destroy(&ctx);
                assert!(pool.slots.is_empty());
                pool.destroy(&ctx);
                assert_eq!(fds_open_on("/dmabuf"), held.plane_count());
                drop(held);
                assert_eq!(fds_open_on("/dmabuf"), 0, "{node}: dma-buf leak");
                pools += 1;
            }
            Err(e) => eprintln!("{node}: no linear pool: {e}"),
        }
        tested += 1;
    }
    assert!(tested > 0, "no usable render node");
    assert!(pools > 0, "no node could allocate a pool");
}

// ---- libmpv ABI ----

#[test]
fn mpv_structs_match_the_c_layout() {
    assert_eq!(size_of::<ffi::mpv_event_start_file>(), 8);
    assert_eq!(size_of::<ffi::mpv_event_end_file>(), 32);
    assert_eq!(offset_of!(ffi::mpv_event_end_file, playlist_entry_id), 8);
    assert_eq!(offset_of!(ffi::mpv_event_end_file, playlist_insert_id), 16);
    assert_eq!(
        offset_of!(ffi::mpv_event_end_file, playlist_insert_num_entries),
        24
    );
    assert_eq!(size_of::<ffi::mpv_node>(), 16);
    assert_eq!(offset_of!(ffi::mpv_node, format), 8);
    assert_eq!(size_of::<ffi::mpv_node_list>(), 24);
    assert_eq!(offset_of!(ffi::mpv_node_list, values), 8);
    assert_eq!(offset_of!(ffi::mpv_node_list, keys), 16);
}

pub(super) struct Mpv(pub(super) *mut ffi::mpv_handle);

impl Mpv {
    pub(super) fn headless() -> Self {
        let mpv = Self(unsafe { ffi::mpv_create() });
        assert!(!mpv.0.is_null());
        for (k, v) in [("vo", c"null"), ("ao", c"null"), ("idle", c"yes")] {
            let k = CString::new(k).expect("cstr");
            assert!(unsafe { ffi::mpv_set_option_string(mpv.0, k.as_ptr(), v.as_ptr()) } >= 0);
        }
        assert!(unsafe { ffi::mpv_initialize(mpv.0) } >= 0);
        mpv
    }

    fn command_async(&self, id: u64, args: &[&CStr]) {
        let mut ptrs: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        assert!(unsafe { ffi::mpv_command_async(self.0, id, ptrs.as_ptr()) } >= 0);
    }

    /// Waits for `event_id` and reads it before the next wait invalidates it.
    fn wait_for<T>(&self, event_id: c_int, read: impl Fn(&ffi::mpv_event) -> T) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let ev = unsafe { &*ffi::mpv_wait_event(self.0, 0.1) };
            if ev.event_id == event_id {
                return read(ev);
            }
        }
        panic!("mpv event {event_id} never arrived");
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe { ffi::mpv_terminate_destroy(self.0) };
    }
}

#[test]
fn mpv_failed_load_reports_the_started_entry() {
    let mpv = Mpv::headless();
    mpv.command_async(41, &[c"loadfile", c"/nonexistent/runefin-test.mkv"]);
    let started = mpv.wait_for(ffi::MPV_EVENT_START_FILE, |ev| unsafe {
        *ev.data.cast::<ffi::mpv_event_start_file>()
    });
    let ended = mpv.wait_for(ffi::MPV_EVENT_END_FILE, |ev| unsafe {
        *ev.data.cast::<ffi::mpv_event_end_file>()
    });
    assert!(started.playlist_entry_id > 0);
    assert_eq!(ended.playlist_entry_id, started.playlist_entry_id);
    assert_eq!(ended.reason, ffi::MPV_END_FILE_REASON_ERROR);
    assert!(ended.error < 0);
}

#[test]
fn tone_mapping_mpv_values_are_accepted_by_mpv() {
    use runefin_core::ToneMapping;

    let mpv = Mpv::headless();
    let state = std::sync::Mutex::new(runefin_core::PlaybackSnapshot::default());
    for (curve, value) in ToneMapping::ALL
        .into_iter()
        .zip(["auto", "bt.2446a", "spline", "reinhard", "clip"])
    {
        crate::apply_tone_mapping(mpv.0, &state, true, curve);
        assert_eq!(state.lock().unwrap().hdr_tone_mapping, curve);
        assert_eq!(
            crate::mpv_get_str(mpv.0, "tone-mapping"),
            value,
            "{curve:?}"
        );
    }
}

#[test]
fn mpv_async_reply_carries_its_userdata() {
    let mpv = Mpv::headless();
    mpv.command_async(0xfeed, &[c"set", c"volume", c"50"]);
    let (id, error) = mpv.wait_for(ffi::MPV_EVENT_COMMAND_REPLY, |ev| {
        (ev.reply_userdata, ev.error)
    });
    assert_eq!(id, 0xfeed);
    assert!(error >= 0);
    // Aborting a finished or unknown request is a no-op.
    unsafe { ffi::mpv_abort_async_command(mpv.0, 0xfeed) };
}

#[test]
fn mpv_nodes_read_as_arrays_of_maps() {
    let mpv = Mpv::headless();
    let mut node = MaybeUninit::<ffi::mpv_node>::uninit();
    let rc = unsafe {
        ffi::mpv_get_property(
            mpv.0,
            c"command-list".as_ptr(),
            ffi::MPV_FORMAT_NODE,
            node.as_mut_ptr().cast(),
        )
    };
    assert!(rc >= 0, "command-list: {rc}");
    let mut node = unsafe { node.assume_init() };
    assert_eq!(node.format, ffi::MPV_FORMAT_NODE_ARRAY);
    let mut names = Vec::new();
    unsafe {
        let list = &*node.u.list;
        for item in std::slice::from_raw_parts(list.values, list.num as usize) {
            assert_eq!(item.format, ffi::MPV_FORMAT_NODE_MAP);
            let map = &*item.u.list;
            for i in 0..map.num as usize {
                if CStr::from_ptr(*map.keys.add(i)) == c"name" {
                    let value = &*map.values.add(i);
                    assert_eq!(value.format, ffi::MPV_FORMAT_STRING);
                    names.push(CStr::from_ptr(value.u.string).to_owned());
                }
            }
        }
        ffi::mpv_free_node_contents(&mut node);
    }
    assert!(names.iter().any(|n| n.as_c_str() == c"sub-add"));
    let decoded = crate::mpv_get_json(mpv.0, "command-list").unwrap();
    assert_eq!(decoded.as_array().unwrap().len(), names.len());
    for (entry, name) in decoded.as_array().unwrap().iter().zip(names) {
        assert_eq!(entry["name"], name.to_str().unwrap());
    }
}

#[test]
fn engine_replays_same_path_with_new_sidecars_and_rewinds_while_paused() {
    use crate::{LoadRequest, PlayerCmd, PlayerEngine};
    use runefin_core::config::PlaybackConfig;
    use runefin_core::{
        ExternalSubtitle, MediaStream, PlaybackSnapshot, ShaderPreset, ToneMapping,
    };
    use std::io::Write;

    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = std::env::temp_dir().join(format!("runefin-mpv-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let fixture = Fixture(dir);
    let video = fixture.0.join("synthetic.y4m");
    let mut file = std::fs::File::create(&video).unwrap();
    file.write_all(b"YUV4MPEG2 W64 H64 F25:1 Ip A1:1 C420jpeg\n")
        .unwrap();
    for _ in 0..150 {
        file.write_all(b"FRAME\n").unwrap();
        file.write_all(&[128; 64 * 64 * 3 / 2]).unwrap();
    }
    drop(file);
    let mut req = LoadRequest {
        item_id: "first".into(),
        url: video.to_string_lossy().into_owned(),
        title: String::new(),
        subtitle_line: String::new(),
        series_id: None,
        start_secs: 0.0,
        jellyfin_streams: vec![],
        external_subtitles: vec![],
        jellyfin_audio_index: None,
        jellyfin_sub_index: Some(0),
        jellyfin_secondary_sub_index: None,
        sub_delay_secs: 0.0,
        speed: 1.0,
        audio_device_override: None,
    };
    for jf_index in 0..2 {
        let path = fixture.0.join(format!("sidecar-{jf_index}.srt"));
        std::fs::write(&path, format!(
            "1\n00:00:00,200 --> 00:00:01,900\nearly {jf_index}\n\n2\n00:00:02,000 --> 00:00:05,900\nlate {jf_index}\n"
        )).unwrap();
        req.external_subtitles.push(ExternalSubtitle {
            jf_index,
            url: path.to_string_lossy().into_owned(),
            title: format!("track {jf_index}"),
            codec: "srt".into(),
            ..Default::default()
        });
        req.jellyfin_streams.push(MediaStream {
            index: jf_index,
            stream_type: "Subtitle".into(),
            is_external: true,
            codec: "srt".into(),
            ..Default::default()
        });
    }
    let config = PlaybackConfig {
        shader_preset: ShaderPreset::Anime4kB,
        hdr_tone_mapping: ToneMapping::Bt2446a,
        ..PlaybackConfig::default()
    };
    let player = PlayerEngine::spawn(rune::NativeSurface::new(), config);
    let wait = |predicate: fn(&PlaybackSnapshot) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            let snap = player.snapshot();
            if predicate(&snap) {
                break snap;
            }
            assert!(Instant::now() < deadline, "unexpected snapshot: {snap:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    player.send(PlayerCmd::Resize([320, 180]));
    player.send(PlayerCmd::Load(req.clone()));
    req.item_id = "second".into();
    req.jellyfin_sub_index = Some(1);
    req.jellyfin_secondary_sub_index = Some(0);
    req.external_subtitles
        .push(req.external_subtitles[0].clone());
    player.send(PlayerCmd::Load(req.clone()));
    player.send(PlayerCmd::SetPaused(true));
    let snap = wait(|s| {
        s.load_gen == 2
            && s.paused
            && s.active_sub_jf_index == Some(1)
            && s.secondary_subtitle_index.is_some()
            && !s.stats.video_dims.is_empty()
    });
    assert_eq!(snap.tracks.iter().filter(|t| t.external).count(), 2);
    assert_ne!(snap.subtitle_index, snap.secondary_subtitle_index);
    assert_eq!(snap.shader_preset, ShaderPreset::Anime4kB);
    assert_eq!(snap.hdr_tone_mapping, ToneMapping::Bt2446a);

    player.send(PlayerCmd::SetShaderPreset(ShaderPreset::Anime4kC));
    player.send(PlayerCmd::SetToneMapping(ToneMapping::Spline));
    // Volume is read only by poll, so this proves at least one subsequent poll.
    player.send(PlayerCmd::SetVolume(67.0));
    let live = wait(|s| s.volume == 67.0);
    assert_eq!(live.shader_preset, ShaderPreset::Anime4kC);
    assert_eq!(live.hdr_tone_mapping, ToneMapping::Spline);

    player.send(PlayerCmd::SeekAbsolute(2.5));
    let cue = wait(|s| s.active_sub_text.contains("late 1"));
    assert_eq!(cue.shader_preset, ShaderPreset::Anime4kC);
    assert_eq!(cue.hdr_tone_mapping, ToneMapping::Spline);
    player.send(PlayerCmd::SubSeek(-1));
    wait(|s| s.active_sub_text.contains("early 1") && s.position_secs < 1.9);
    player.send(PlayerCmd::SetSubTrack(snap.secondary_subtitle_index));
    wait(|s| s.active_sub_jf_index == Some(0) && s.secondary_subtitle_index.is_none());
    player.send(PlayerCmd::SetSecondarySubTrack(
        snap.secondary_subtitle_index,
    ));
    wait(|s| s.subtitle_index.is_none() && s.secondary_subtitle_index.is_some());
    player.send(PlayerCmd::SetSpeed(4.0));
    player.send(PlayerCmd::SetPaused(false));
    wait(|s| s.eof_reached);
    player.send(PlayerCmd::SeekAbsolute(1.0));
    wait(|s| !s.eof_reached && s.position_secs < 2.0);
    player.send(PlayerCmd::StopPlayback);
    let stopped = wait(|s| !s.active && s.tracks.is_empty() && !s.eof_reached);
    assert_eq!(stopped.shader_preset, ShaderPreset::Anime4kC);
    assert_eq!(stopped.hdr_tone_mapping, ToneMapping::Spline);
    req.url = fixture.0.join("missing.mkv").to_string_lossy().into_owned();
    req.start_secs = 2400.0;
    player.send(PlayerCmd::Load(req.clone()));
    let failed = wait(|s| s.load_gen == 3 && !s.active);
    assert!(!failed.eof_reached && failed.tracks.is_empty());
    assert_eq!(failed.position_secs, 2400.0);
    assert_eq!(failed.duration_secs, 0.0);
    assert_eq!(failed.shader_preset, ShaderPreset::Anime4kC);
    assert_eq!(failed.hdr_tone_mapping, ToneMapping::Spline);
    req.url = video.to_string_lossy().into_owned();
    req.start_secs = 0.0;
    req.jellyfin_secondary_sub_index = None;
    for i in 0..25 {
        req.item_id = format!("replay-{i}");
        req.jellyfin_sub_index = Some(i % 2);
        req.sub_delay_secs = if i == 24 { 0.0 } else { 2.5 };
        player.send(PlayerCmd::Resize([320 + i as u32 * 2, 180]));
        player.send(PlayerCmd::Load(req.clone()));
        if i % 4 == 3 {
            player.send(PlayerCmd::StopPlayback);
        }
    }
    let reloaded = wait(|s| {
        s.load_gen == 28
            && s.item_id.as_deref() == Some("replay-24")
            && s.active_sub_jf_index == Some(0)
            && s.secondary_subtitle_index.is_none()
            && s.sub_delay_secs == 0.0
            && !s.buffering
            && !s.eof_reached
    });
    assert_eq!(reloaded.shader_preset, ShaderPreset::Anime4kC);
    assert_eq!(reloaded.hdr_tone_mapping, ToneMapping::Spline);
    player.shutdown();
}
