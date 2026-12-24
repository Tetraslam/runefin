mod dmabuf_pool;
mod ffi;

use std::ffi::{CStr, CString, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rune::NativeSurface;
use rune::native_surface::{ByteFrame, ColorInfo, Format, linux};
use runefin_core::config::{AudioDefaultPolicy, PlaybackConfig};
use runefin_core::models::{AudioDeviceInfo, PlaybackSnapshot};

use dmabuf_pool::{DmabufPool, EglGbmContext, mpv_get_proc_address};

#[derive(Clone, Debug)]
pub struct LoadRequest {
    pub item_id: String,
    pub url: String,
    pub title: String,
    pub subtitle_line: String,
    pub series_id: Option<String>,
    pub start_secs: f64,
    pub audio_mpv_id: Option<i32>,
    pub sub_mpv_id: Option<i32>,
    pub secondary_sub_mpv_id: Option<i32>,
    pub sub_delay_secs: f64,
    pub speed: f64,
    pub audio_device_override: Option<String>,
}

#[derive(Clone, Debug)]
pub enum PlayerCmd {
    Load(LoadRequest),
    TogglePause,
    SetPaused(bool),
    SeekAbsolute(f64),
    SeekRelative(f64),
    /// Line-accurate subtitle seek (`-1` = previous subtitle line, `+1` = next subtitle line).
    SubSeek(i32),
    FrameStep,
    FrameBackStep,
    SetAudioTrack(Option<i32>),
    SetSubTrack(Option<i32>),
    SetSecondarySubTrack(Option<i32>),
    SetSubDelay(f64),
    SetSpeed(f64),
    SetVolume(f64),
    ToggleMute,
    SetAudioDevice(String),
    Screenshot {
        path: String,
        with_subs: bool,
    },
    Resize([u32; 2]),
    StopPlayback,
    Shutdown,
}

#[derive(Clone)]
pub struct PlayerEngine {
    tx: Sender<PlayerCmd>,
    wakeup: Arc<WakeSignal>,
    pub surface: NativeSurface,
    pub state: Arc<Mutex<PlaybackSnapshot>>,
    pub audio_devices: Arc<Mutex<Vec<AudioDeviceInfo>>>,
    running: Arc<AtomicBool>,
}

impl PlayerEngine {
    pub fn spawn(surface: NativeSurface, config: PlaybackConfig) -> Self {
        let (tx, rx) = mpsc::channel();
        let wakeup = Arc::new(WakeSignal::new());
        let state = Arc::new(Mutex::new(PlaybackSnapshot {
            speed: 1.0,
            volume: 100.0,
            ..PlaybackSnapshot::default()
        }));
        let audio_devices = Arc::new(Mutex::new(Vec::new()));
        let running = Arc::new(AtomicBool::new(true));
        let last_gpu_us = Arc::new(AtomicU64::new(0));

        // Observe real hardware GPU render-pass duration on Rune's NativeSurface.
        {
            let gpu_us = last_gpu_us.clone();
            surface.set_observer(Arc::new(move |timing| {
                if let (Some(s), Some(e)) = (timing.gpu_start_seconds, timing.gpu_end_seconds)
                    && e >= s
                {
                    gpu_us.store(((e - s) * 1_000_000.0) as u64, Ordering::Relaxed);
                }
            }));
        }

        let wake_t = wakeup.clone();
        let surf_t = surface.clone();
        let state_t = state.clone();
        let devs_t = audio_devices.clone();
        let run_t = running.clone();

        std::thread::Builder::new()
            .name("runefin-mpv".into())
            .spawn(move || {
                if let Err(e) = run_engine(
                    surf_t,
                    config,
                    rx,
                    wake_t,
                    state_t,
                    devs_t,
                    last_gpu_us,
                    run_t,
                ) {
                    tracing::error!(error = %e, "runefin-player engine exited with error");
                }
            })
            .expect("spawn runefin-mpv thread");

        Self {
            tx,
            wakeup,
            surface,
            state,
            audio_devices,
            running,
        }
    }

    pub fn send(&self, cmd: PlayerCmd) {
        let _ = self.tx.send(cmd);
        self.wakeup.notify();
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn list_audio_devices(&self) -> Vec<AudioDeviceInfo> {
        self.audio_devices
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn shutdown(&self) {
        self.running.store(false, Ordering::Relaxed);
        self.send(PlayerCmd::Shutdown);
    }
}

struct WakeSignal {
    flag: Mutex<bool>,
    cv: Condvar,
}

impl WakeSignal {
    fn new() -> Self {
        Self {
            flag: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    fn notify(&self) {
        if let Ok(mut f) = self.flag.lock() {
            *f = true;
            self.cv.notify_one();
        }
    }

    fn wait_timeout(&self, dur: Duration) {
        if let Ok(mut f) = self.flag.lock() {
            if !*f {
                let (mut g, _) = self
                    .cv
                    .wait_timeout(f, dur)
                    .unwrap_or_else(|e| e.into_inner());
                *g = false;
            } else {
                *f = false;
            }
        }
    }
}

unsafe extern "C" fn mpv_update_cb(ctx: *mut c_void) {
    let wake = unsafe { &*(ctx as *const WakeSignal) };
    wake.notify();
}

type PendingTracks = (Option<i32>, Option<i32>, Option<i32>, f64);

#[allow(clippy::large_enum_variant)]
enum RenderBackend {
    Dmabuf {
        egl: EglGbmContext,
        pool: DmabufPool,
        rune_formats: Vec<(u32, u64)>,
        prefer_10bit: bool,
    },
    Sw {
        size: [u32; 2],
        buf: Vec<u8>,
    },
}

#[allow(clippy::too_many_arguments)]
fn run_engine(
    surface: NativeSurface,
    config: PlaybackConfig,
    rx: Receiver<PlayerCmd>,
    wakeup: Arc<WakeSignal>,
    state: Arc<Mutex<PlaybackSnapshot>>,
    audio_devices: Arc<Mutex<Vec<AudioDeviceInfo>>>,
    last_gpu_us: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
) -> Result<(), String> {
    let initial_size = [1920u32, 1080u32];

    // Wait briefly for Rune's Vulkan device to publish its DRM render node.
    let mut backend = match wait_for_dmabuf_target(Duration::from_millis(800)) {
        Some((node, formats)) => match EglGbmContext::new(&node).and_then(|egl| {
            let pool = DmabufPool::new(&egl, initial_size, &formats, config.prefer_10bit)?;
            Ok((egl, pool))
        }) {
            Ok((egl, pool)) => {
                let label = format!(
                    "dmabuf · {} · {}",
                    pool.info.fourcc_name,
                    if pool.info.native_fence {
                        "fence"
                    } else {
                        "finish"
                    }
                );
                tracing::info!(
                    node = %pool.info.render_node,
                    fourcc = pool.info.fourcc_name,
                    modifier = format_args!("0x{:x}", pool.info.modifier),
                    "zero-copy DMA-BUF video backend ready"
                );
                if let Ok(mut s) = state.lock() {
                    s.backend = label;
                }
                RenderBackend::Dmabuf {
                    egl,
                    pool,
                    rune_formats: formats,
                    prefer_10bit: config.prefer_10bit,
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "dmabuf init failed; falling back to SW renderer");
                if let Ok(mut s) = state.lock() {
                    s.backend = "sw-fallback".into();
                }
                RenderBackend::Sw {
                    size: [1280, 720],
                    buf: vec![0u8; 1280 * 720 * 4],
                }
            }
        },
        None => {
            if let Ok(mut s) = state.lock() {
                s.backend = "sw-headless".into();
            }
            RenderBackend::Sw {
                size: [1280, 720],
                buf: vec![0u8; 1280 * 720 * 4],
            }
        }
    };

    let mpv = unsafe { ffi::mpv_create() };
    if mpv.is_null() {
        return Err("mpv_create returned null".into());
    }

    mpv_set_opt(mpv, "vo", "libmpv")?;
    mpv_set_opt(mpv, "terminal", "no")?;
    mpv_set_opt(mpv, "keep-open", "yes")?;
    mpv_set_opt(mpv, "idle", "yes")?;
    mpv_set_opt(mpv, "cache", "yes")?;
    mpv_set_opt(
        mpv,
        "demuxer-max-bytes",
        &format!("{}MiB", config.demuxer_max_mib.max(128)),
    )?;
    mpv_set_opt(
        mpv,
        "demuxer-readahead-secs",
        if config.buffer_on_pause { "3600" } else { "60" },
    )?;
    mpv_set_opt(mpv, "vd-lavc-dr", "yes")?;
    mpv_set_opt(mpv, "hr-seek", "yes")?;

    // Subtitle normalization: keep ASS/SSA typesetting untouched, normalize plain SRT/VTT cleanly.
    if config.subtitles.respect_ass_typesetting {
        mpv_set_opt(mpv, "sub-ass-override", "no")?;
    }
    mpv_set_opt(
        mpv,
        "sub-scale",
        &format!("{:.2}", config.subtitles.srt_scale),
    )?;
    mpv_set_opt(
        mpv,
        "sub-margin-y",
        &config.subtitles.srt_margin_y.to_string(),
    )?;
    mpv_set_opt(mpv, "sub-font", &config.subtitles.srt_font)?;
    mpv_set_opt(mpv, "sub-border-size", "2.4")?;
    mpv_set_opt(mpv, "sub-shadow-offset", "1.0")?;

    if let RenderBackend::Dmabuf { ref egl, .. } = backend {
        mpv_set_opt(mpv, "vaapi-device", &egl.render_node)?;
        mpv_set_opt(mpv, "hwdec", "vaapi-copy,nvdec-copy,auto-safe")?;
    } else {
        mpv_set_opt(mpv, "hwdec", "no")?;
    }

    if std::env::args().any(|a| a == "--snap" || a == "--out") {
        let _ = mpv_set_opt(mpv, "ao", "null");
    }

    let rc = unsafe { ffi::mpv_initialize(mpv) };
    if rc < 0 {
        unsafe { ffi::mpv_terminate_destroy(mpv) };
        return Err(format!("mpv_initialize failed: {rc}"));
    }

    // Populate initial PipeWire/ALSA audio device list.
    refresh_audio_devices(mpv, &audio_devices);

    let mut render_ctx: *mut ffi::mpv_render_context = std::ptr::null_mut();
    let api_gl = CString::new("opengl").expect("cstr");
    let api_sw = CString::new("sw").expect("cstr");
    let mut gl_init = ffi::mpv_opengl_init_params {
        get_proc_address: Some(mpv_get_proc_address),
        get_proc_address_ctx: std::ptr::null_mut(),
    };
    let mut advanced: c_int = 0;

    let rc = match &backend {
        RenderBackend::Dmabuf { egl, .. } => {
            let mut drm_params = ffi::mpv_opengl_drm_params_v2 {
                fd: -1,
                crtc_id: 0,
                connector_id: 0,
                atomic_request_ptr: std::ptr::null_mut(),
                render_fd: egl.drm_fd(),
            };
            let mut params = [
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_API_TYPE,
                    data: api_gl.as_ptr() as *mut c_void,
                },
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                    data: (&mut gl_init as *mut ffi::mpv_opengl_init_params).cast(),
                },
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_DRM_DISPLAY_V2,
                    data: (&mut drm_params as *mut ffi::mpv_opengl_drm_params_v2).cast(),
                },
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_ADVANCED_CONTROL,
                    data: (&mut advanced as *mut c_int).cast(),
                },
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];
            unsafe { ffi::mpv_render_context_create(&mut render_ctx, mpv, params.as_mut_ptr()) }
        }
        RenderBackend::Sw { .. } => {
            let mut params = [
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_API_TYPE,
                    data: api_sw.as_ptr() as *mut c_void,
                },
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];
            unsafe { ffi::mpv_render_context_create(&mut render_ctx, mpv, params.as_mut_ptr()) }
        }
    };
    if rc < 0 || render_ctx.is_null() {
        unsafe { ffi::mpv_terminate_destroy(mpv) };
        return Err(format!("mpv_render_context_create failed: {rc}"));
    }

    let wake_ptr = Arc::as_ptr(&wakeup) as *mut c_void;
    unsafe {
        ffi::mpv_render_context_set_update_callback(render_ctx, Some(mpv_update_cb), wake_ptr);
    }

    let mut frame_id = 1u64;
    let sw_fmt = CString::new("bgr0").expect("cstr");
    let mut last_poll = Instant::now();
    let mut pending_tracks: Option<PendingTracks> = None;

    'engine: while running.load(Ordering::Relaxed) {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                PlayerCmd::Shutdown => break 'engine,
                PlayerCmd::StopPlayback => {
                    let _ = mpv_cmd(mpv, &["stop"]);
                    surface.clear();
                    if let Ok(mut s) = state.lock() {
                        s.active = false;
                        s.paused = true;
                        s.item_id = None;
                        s.active_sub_text.clear();
                    }
                }
                PlayerCmd::Load(req) => {
                    // Apply audio output policy on play start.
                    let target_dev = match config.audio_policy {
                        AudioDefaultPolicy::SystemDefault => "auto".to_string(),
                        AudioDefaultPolicy::RememberLastManual
                        | AudioDefaultPolicy::PinnedDevice => req
                            .audio_device_override
                            .clone()
                            .or_else(|| config.audio_device.clone())
                            .unwrap_or_else(|| "auto".to_string()),
                    };
                    let _ = mpv_set_prop(mpv, "audio-device", &target_dev);
                    let _ =
                        mpv_set_prop(mpv, "speed", &format!("{:.2}", req.speed.clamp(0.25, 4.0)));
                    let _ = mpv_set_prop(
                        mpv,
                        "start",
                        &if req.start_secs > 1.0 {
                            format!("{:.2}", req.start_secs)
                        } else {
                            "none".into()
                        },
                    );
                    let _ = mpv_set_prop(mpv, "pause", "no");
                    pending_tracks = Some((
                        req.audio_mpv_id,
                        req.sub_mpv_id,
                        req.secondary_sub_mpv_id,
                        req.sub_delay_secs,
                    ));
                    let _ = mpv_cmd(mpv, &["loadfile", &req.url, "replace"]);
                    if let Ok(mut s) = state.lock() {
                        s.active = true;
                        s.item_id = Some(req.item_id);
                        s.title = req.title;
                        s.subtitle_line = req.subtitle_line;
                        s.series_id = req.series_id;
                        s.position_secs = req.start_secs;
                        s.paused = false;
                        s.buffering = true;
                        s.speed = req.speed;
                        s.sub_delay_secs = req.sub_delay_secs;
                        s.clip_mark_in = None;
                        s.clip_mark_out = None;
                    }
                }
                PlayerCmd::TogglePause => {
                    let _ = mpv_cmd(mpv, &["cycle", "pause"]);
                }
                PlayerCmd::SetPaused(p) => {
                    let _ = mpv_set_prop(mpv, "pause", if p { "yes" } else { "no" });
                }
                PlayerCmd::SeekAbsolute(secs) => {
                    let s = format!("{:.3}", secs.max(0.0));
                    let _ = mpv_cmd(mpv, &["seek", &s, "absolute+exact"]);
                }
                PlayerCmd::SeekRelative(delta) => {
                    let s = format!("{delta:.2}");
                    let _ = mpv_cmd(mpv, &["seek", &s, "relative"]);
                }
                PlayerCmd::SubSeek(dir) => {
                    // Intuitive line-accurate subtitle rewind/advance!
                    let d = dir.to_string();
                    let _ = mpv_cmd(mpv, &["sub-seek", &d]);
                }
                PlayerCmd::FrameStep => {
                    let _ = mpv_cmd(mpv, &["frame-step"]);
                }
                PlayerCmd::FrameBackStep => {
                    let _ = mpv_cmd(mpv, &["frame-back-step"]);
                }
                PlayerCmd::SetAudioTrack(id) => {
                    let val = id.map(|i| i.to_string()).unwrap_or_else(|| "no".into());
                    let _ = mpv_set_prop(mpv, "aid", &val);
                }
                PlayerCmd::SetSubTrack(id) => {
                    let val = id.map(|i| i.to_string()).unwrap_or_else(|| "no".into());
                    let _ = mpv_set_prop(mpv, "sid", &val);
                }
                PlayerCmd::SetSecondarySubTrack(id) => {
                    let val = id.map(|i| i.to_string()).unwrap_or_else(|| "no".into());
                    let _ = mpv_set_prop(mpv, "secondary-sid", &val);
                }
                PlayerCmd::SetSubDelay(secs) => {
                    let _ = mpv_set_prop(mpv, "sub-delay", &format!("{secs:.3}"));
                }
                PlayerCmd::SetSpeed(sp) => {
                    let _ = mpv_set_prop(mpv, "speed", &format!("{:.2}", sp.clamp(0.25, 4.0)));
                }
                PlayerCmd::SetVolume(vol) => {
                    let _ = mpv_set_prop(mpv, "volume", &format!("{:.0}", vol.clamp(0.0, 150.0)));
                }
                PlayerCmd::ToggleMute => {
                    let _ = mpv_cmd(mpv, &["cycle", "mute"]);
                }
                PlayerCmd::SetAudioDevice(dev) => {
                    let _ = mpv_set_prop(mpv, "audio-device", &dev);
                    refresh_audio_devices(mpv, &audio_devices);
                }
                PlayerCmd::Screenshot { path, with_subs } => {
                    let mode = if with_subs { "subtitles" } else { "video" };
                    let _ = mpv_cmd(mpv, &["screenshot-to-file", &path, mode]);
                }
                PlayerCmd::Resize(new_size) => {
                    if new_size[0] >= 160 && new_size[1] >= 90 {
                        match &mut backend {
                            RenderBackend::Dmabuf {
                                egl,
                                pool,
                                rune_formats,
                                prefer_10bit,
                            } => {
                                if pool.info.size != new_size
                                    && let Ok(new_pool) =
                                        DmabufPool::new(egl, new_size, rune_formats, *prefer_10bit)
                                {
                                    let old = std::mem::replace(pool, new_pool);
                                    old.destroy(egl);
                                }
                            }
                            RenderBackend::Sw { size, buf } => {
                                *size = new_size;
                                buf.resize((new_size[0] as usize) * (new_size[1] as usize) * 4, 0);
                            }
                        }
                    }
                }
            }
        }

        // Drain mpv events.
        loop {
            let ev = unsafe { ffi::mpv_wait_event(mpv, 0.0) };
            if ev.is_null() {
                break;
            }
            let id = unsafe { (*ev).event_id };
            if id == ffi::MPV_EVENT_NONE {
                break;
            }
            if id == ffi::MPV_EVENT_SHUTDOWN {
                break 'engine;
            }
            if id == ffi::MPV_EVENT_FILE_LOADED {
                if let Some((aid, sid, sec_sid, delay)) = pending_tracks.take() {
                    if let Some(a) = aid {
                        let _ = mpv_set_prop(mpv, "aid", &a.to_string());
                    }
                    match sid {
                        Some(s) => {
                            let _ = mpv_set_prop(mpv, "sid", &s.to_string());
                        }
                        None => {
                            let _ = mpv_set_prop(mpv, "sid", "no");
                        }
                    }
                    if let Some(ss) = sec_sid {
                        let _ = mpv_set_prop(mpv, "secondary-sid", &ss.to_string());
                    }
                    if delay.abs() > 0.001 {
                        let _ = mpv_set_prop(mpv, "sub-delay", &format!("{delay:.3}"));
                    }
                }
                refresh_audio_devices(mpv, &audio_devices);
            }
        }

        // Render any due frame into Rune's NativeSurface.
        let flags = unsafe { ffi::mpv_render_context_update(render_ctx) };
        if (flags & ffi::MPV_RENDER_UPDATE_FRAME) != 0 {
            match &mut backend {
                RenderBackend::Dmabuf { egl, pool, .. } => {
                    if let Some(lease) = pool.tracker.acquire() {
                        let slot_idx = lease.index();
                        let slot = &pool.slots[slot_idx];
                        let [w, h] = pool.info.size;
                        let mut fbo = ffi::mpv_opengl_fbo {
                            fbo: slot.fbo as c_int,
                            w: w as c_int,
                            h: h as c_int,
                            internal_format: slot.internal_format,
                        };
                        let mut flip_y: c_int = 0; // Empirically verified: 0 = Vulkan top-down!
                        let mut block: c_int = 0;
                        let mut params = [
                            ffi::mpv_render_param {
                                r#type: ffi::MPV_RENDER_PARAM_OPENGL_FBO,
                                data: (&mut fbo as *mut ffi::mpv_opengl_fbo).cast(),
                            },
                            ffi::mpv_render_param {
                                r#type: ffi::MPV_RENDER_PARAM_FLIP_Y,
                                data: (&mut flip_y as *mut c_int).cast(),
                            },
                            ffi::mpv_render_param {
                                r#type: ffi::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                                data: (&mut block as *mut c_int).cast(),
                            },
                            ffi::mpv_render_param {
                                r#type: ffi::MPV_RENDER_PARAM_INVALID,
                                data: std::ptr::null_mut(),
                            },
                        ];
                        let rrc = unsafe {
                            ffi::mpv_render_context_render(render_ctx, params.as_mut_ptr())
                        };
                        let fence_fd = egl.export_fence();
                        unsafe { ffi::mpv_render_context_report_swap(render_ctx) };
                        if rrc == 0 {
                            let mut dmabuf =
                                linux::Dmabuf::new(slot.buffer.clone()).on_read(move |_res| {
                                    let _lease = lease;
                                });
                            if let Some(fd) = fence_fd {
                                dmabuf = dmabuf.acquire_fence(fd);
                            }
                            if surface.push_dmabuf(dmabuf, frame_id).is_ok() {
                                frame_id += 1;
                            }
                        }
                    }
                }
                RenderBackend::Sw { size, buf } => {
                    let [w, h] = *size;
                    let mut sw_size: [c_int; 2] = [w as c_int, h as c_int];
                    let mut stride: usize = (w as usize) * 4;
                    let mut block: c_int = 0;
                    let mut params = [
                        ffi::mpv_render_param {
                            r#type: ffi::MPV_RENDER_PARAM_SW_SIZE,
                            data: sw_size.as_mut_ptr().cast(),
                        },
                        ffi::mpv_render_param {
                            r#type: ffi::MPV_RENDER_PARAM_SW_FORMAT,
                            data: sw_fmt.as_ptr() as *mut c_void,
                        },
                        ffi::mpv_render_param {
                            r#type: ffi::MPV_RENDER_PARAM_SW_STRIDE,
                            data: (&mut stride as *mut usize).cast(),
                        },
                        ffi::mpv_render_param {
                            r#type: ffi::MPV_RENDER_PARAM_SW_POINTER,
                            data: buf.as_mut_ptr().cast(),
                        },
                        ffi::mpv_render_param {
                            r#type: ffi::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                            data: (&mut block as *mut c_int).cast(),
                        },
                        ffi::mpv_render_param {
                            r#type: ffi::MPV_RENDER_PARAM_INVALID,
                            data: std::ptr::null_mut(),
                        },
                    ];
                    let rrc =
                        unsafe { ffi::mpv_render_context_render(render_ctx, params.as_mut_ptr()) };
                    unsafe { ffi::mpv_render_context_report_swap(render_ctx) };
                    if rrc == 0 {
                        let mut bytes = buf.clone();
                        for px in bytes.as_chunks_mut::<4>().0 {
                            px[3] = 255;
                        }
                        let bf = ByteFrame::new(
                            w,
                            h,
                            Format::Bgra,
                            ColorInfo::default(),
                            [bytes, Vec::new()],
                        );
                        let _ = surface.push_bytes(bf, frame_id);
                        frame_id += 1;
                    }
                }
            }
        } else {
            wakeup.wait_timeout(Duration::from_millis(8));
        }

        // Poll live mpv telemetry at ~8Hz so UI HUD & daemon stay fresh without overhead.
        if last_poll.elapsed() >= Duration::from_millis(120) {
            last_poll = Instant::now();
            poll_mpv_state(mpv, &state, last_gpu_us.load(Ordering::Relaxed));
        }
    }

    surface.clear();
    unsafe {
        ffi::mpv_render_context_set_update_callback(render_ctx, None, std::ptr::null_mut());
        ffi::mpv_render_context_free(render_ctx);
        ffi::mpv_terminate_destroy(mpv);
    }
    if let RenderBackend::Dmabuf { egl, pool, .. } = backend {
        pool.destroy(&egl);
        drop(egl);
    }
    Ok(())
}

fn poll_mpv_state(
    mpv: *mut ffi::mpv_handle,
    state: &Arc<Mutex<PlaybackSnapshot>>,
    gpu_pass_us: u64,
) {
    let pos = mpv_get_f64(mpv, "time-pos").unwrap_or(0.0);
    let dur = mpv_get_f64(mpv, "duration").unwrap_or(0.0);
    let paused = mpv_get_flag(mpv, "pause").unwrap_or(true);
    let buffering = mpv_get_flag(mpv, "paused-for-cache").unwrap_or(false);
    let cache_secs = mpv_get_f64(mpv, "demuxer-cache-duration").unwrap_or(0.0);
    let speed = mpv_get_f64(mpv, "speed").unwrap_or(1.0);
    let volume = mpv_get_f64(mpv, "volume").unwrap_or(100.0);
    let muted = mpv_get_flag(mpv, "mute").unwrap_or(false);
    let sub_delay = mpv_get_f64(mpv, "sub-delay").unwrap_or(0.0);
    let sub_text = mpv_get_str(mpv, "sub-text");
    let hwdec = mpv_get_str(mpv, "hwdec-current");
    let audio_dev = mpv_get_str(mpv, "audio-device");
    let aid = mpv_get_i64(mpv, "aid").map(|v| v as i32);
    let sid = mpv_get_i64(mpv, "sid").map(|v| v as i32);
    let sec_sid = mpv_get_i64(mpv, "secondary-sid").map(|v| v as i32);

    if let Ok(mut s) = state.lock()
        && s.active
    {
        s.position_secs = pos;
        if dur > 0.0 {
            s.duration_secs = dur;
        }
        s.paused = paused;
        s.buffering = buffering;
        s.cache_ahead_secs = cache_secs;
        s.speed = speed;
        s.volume = volume;
        s.muted = muted;
        s.sub_delay_secs = sub_delay;
        s.active_sub_text = sub_text;
        s.hwdec = hwdec;
        s.audio_device = audio_dev;
        s.audio_index = aid;
        s.subtitle_index = sid;
        s.secondary_subtitle_index = sec_sid;
        s.gpu_pass_us = gpu_pass_us;
        s.updated_at_ms = chrono::Utc::now().timestamp_millis();
    }
}

fn refresh_audio_devices(mpv: *mut ffi::mpv_handle, out: &Arc<Mutex<Vec<AudioDeviceInfo>>>) {
    let raw = mpv_get_str(mpv, "audio-device-list");
    if raw.is_empty() {
        return;
    }
    if let Ok(list) = serde_json::from_str::<Vec<AudioDeviceInfo>>(&raw)
        && let Ok(mut g) = out.lock()
    {
        *g = list;
    }
}

fn wait_for_dmabuf_target(timeout: Duration) -> Option<(String, Vec<(u32, u64)>)> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(target) = linux::import_target() {
            let formats = linux::import_formats();
            if let Some(node) = target.render_node
                && !formats.is_empty()
            {
                return Some((node, formats));
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    None
}

fn mpv_set_opt(mpv: *mut ffi::mpv_handle, k: &str, v: &str) -> Result<(), String> {
    let ck = CString::new(k).map_err(|e| e.to_string())?;
    let cv = CString::new(v).map_err(|e| e.to_string())?;
    let rc = unsafe { ffi::mpv_set_option_string(mpv, ck.as_ptr(), cv.as_ptr()) };
    if rc < 0 {
        Err(format!("mpv_set_option_string({k}={v}): {rc}"))
    } else {
        Ok(())
    }
}

fn mpv_set_prop(mpv: *mut ffi::mpv_handle, k: &str, v: &str) -> Result<(), String> {
    let ck = CString::new(k).map_err(|e| e.to_string())?;
    let cv = CString::new(v).map_err(|e| e.to_string())?;
    let rc = unsafe { ffi::mpv_set_property_string(mpv, ck.as_ptr(), cv.as_ptr()) };
    if rc < 0 {
        Err(format!("mpv_set_property_string({k}={v}): {rc}"))
    } else {
        Ok(())
    }
}

fn mpv_cmd(mpv: *mut ffi::mpv_handle, args: &[&str]) -> Result<(), String> {
    let cstrings: Vec<CString> = args
        .iter()
        .map(|s| CString::new(*s).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let mut ptrs: Vec<*const std::ffi::c_char> = cstrings.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let rc = unsafe { ffi::mpv_command(mpv, ptrs.as_ptr()) };
    if rc < 0 {
        Err(format!("mpv_command({args:?}): {rc}"))
    } else {
        Ok(())
    }
}

fn mpv_get_str(mpv: *mut ffi::mpv_handle, prop: &str) -> String {
    let Ok(cp) = CString::new(prop) else {
        return String::new();
    };
    let ptr = unsafe { ffi::mpv_get_property_string(mpv, cp.as_ptr()) };
    if ptr.is_null() {
        return String::new();
    }
    let s = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
    unsafe { ffi::mpv_free(ptr.cast()) };
    s
}

fn mpv_get_f64(mpv: *mut ffi::mpv_handle, prop: &str) -> Option<f64> {
    let cp = CString::new(prop).ok()?;
    let mut val = 0.0f64;
    let rc = unsafe {
        ffi::mpv_get_property(
            mpv,
            cp.as_ptr(),
            ffi::MPV_FORMAT_DOUBLE,
            (&mut val as *mut f64).cast(),
        )
    };
    (rc >= 0).then_some(val)
}

fn mpv_get_i64(mpv: *mut ffi::mpv_handle, prop: &str) -> Option<i64> {
    let cp = CString::new(prop).ok()?;
    let mut val = 0i64;
    let rc = unsafe {
        ffi::mpv_get_property(
            mpv,
            cp.as_ptr(),
            ffi::MPV_FORMAT_INT64,
            (&mut val as *mut i64).cast(),
        )
    };
    (rc >= 0).then_some(val)
}

fn mpv_get_flag(mpv: *mut ffi::mpv_handle, prop: &str) -> Option<bool> {
    let cp = CString::new(prop).ok()?;
    let mut val: c_int = 0;
    let rc = unsafe {
        ffi::mpv_get_property(
            mpv,
            cp.as_ptr(),
            ffi::MPV_FORMAT_FLAG,
            (&mut val as *mut c_int).cast(),
        )
    };
    (rc >= 0).then_some(val != 0)
}
