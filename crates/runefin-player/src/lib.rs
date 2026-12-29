mod dmabuf_pool;
mod ffi;
mod playback;
mod property;
mod shaders;
mod telemetry;
#[cfg(test)]
mod tests;
mod tracks;

use playback::Playback;
use property::mpv_get_json;

use std::ffi::{CStr, CString, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rune::NativeSurface;
use rune::native_surface::{ByteFrame, ColorInfo, Format, linux};
use runefin_core::config::{AudioDefaultPolicy, PlaybackConfig, ShaderPreset, ToneMapping};
use runefin_core::models::{AudioDeviceInfo, ExternalSubtitle, MediaStream, PlaybackSnapshot};

use dmabuf_pool::{DmabufPool, EglGbmContext, mpv_get_proc_address};

#[derive(Clone, Debug)]
pub struct LoadRequest {
    pub item_id: String,
    pub url: String,
    pub title: String,
    pub subtitle_line: String,
    pub series_id: Option<String>,
    pub start_secs: f64,
    pub jellyfin_streams: Vec<MediaStream>,
    pub external_subtitles: Vec<ExternalSubtitle>,
    /// None uses mpv's default audio.
    pub jellyfin_audio_index: Option<i32>,
    /// None disables this subtitle slot.
    pub jellyfin_sub_index: Option<i32>,
    pub jellyfin_secondary_sub_index: Option<i32>,
    pub sub_delay_secs: f64,
    pub speed: f64,
    pub audio_device_override: Option<String>,
}

#[allow(clippy::large_enum_variant)]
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
    /// Live mpv audio ID for the current load. None disables audio.
    SetAudioTrack(Option<i32>),
    /// Live mpv subtitle ID. None clears both subtitle slots.
    SetSubTrack(Option<i32>),
    /// Live mpv subtitle ID. None clears only the second slot.
    SetSecondarySubTrack(Option<i32>),
    SetSubDelay(f64),
    SetSubPos(i32),
    SetSpeed(f64),
    SetVolume(f64),
    ToggleMute,
    SetMuted(bool),
    SetAudioDevice(String),
    SetShaderPreset(ShaderPreset),
    SetToneMapping(ToneMapping),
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
    worker: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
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

        let worker = std::thread::Builder::new()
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
            worker: Arc::new(Mutex::new(Some(worker))),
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
        if let Ok(mut worker) = self.worker.lock()
            && let Some(handle) = worker.take()
        {
            let _ = handle.join();
        }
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

struct Mpv(*mut ffi::mpv_handle);

impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe { ffi::mpv_terminate_destroy(self.0) };
    }
}

struct Renderer(*mut ffi::mpv_render_context);

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            ffi::mpv_render_context_set_update_callback(self.0, None, std::ptr::null_mut());
            ffi::mpv_render_context_free(self.0);
        }
    }
}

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

impl Drop for RenderBackend {
    fn drop(&mut self) {
        if let Self::Dmabuf { egl, pool, .. } = self {
            pool.destroy(egl);
        }
    }
}

/// Chooses the `libmpv` hardware decoder list for Rune's active GL/Vulkan GPU.
///
/// On Intel/AMD iGPU render nodes, always use `vaapi-copy`:
/// - Direct `vaapi` fails on Intel Arrow Lake-P (`iHD`) 10-bit HEVC P010 with
///   `Failed to end picture decode issue: 23 (internal decoding error)` and triggers
///   Mesa Iris `_iris_batch_flush` aborts.
/// - Omitting `nvdec-copy` / `auto-copy` keeps a sleeping NVIDIA dGPU suspended on
///   battery instead of loading `libcuda.so.1` and hitting `NV_ERR_NO_MEMORY`.
/// - Unsupported codecs still fall back cleanly to software CPU decode inside `libmpv`.
pub(crate) fn select_hwdec(gl_renderer: &str) -> &'static str {
    if gl_renderer.to_ascii_lowercase().contains("nvidia") {
        "nvdec-copy,vaapi-copy"
    } else {
        "vaapi-copy"
    }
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

    let gpu_backend = matches!(&backend, RenderBackend::Dmabuf { .. });

    let mpv = unsafe { ffi::mpv_create() };
    if mpv.is_null() {
        return Err("mpv_create returned null".into());
    }
    let _client = Mpv(mpv);

    mpv_set_opt(mpv, "vo", "libmpv")?;
    mpv_set_opt(mpv, "terminal", "no")?;
    mpv_set_opt(mpv, "keep-open", "yes")?;
    mpv_set_opt(mpv, "idle", "yes")?;
    telemetry::configure_cache(mpv, &config)?;
    mpv_set_opt(mpv, "sub-auto", "no")?;
    mpv_set_opt(mpv, "ytdl", "no")?;
    mpv_set_opt(mpv, "vd-lavc-dr", "yes")?;
    mpv_set_opt(mpv, "hr-seek", "yes")?;

    // Subtitle normalization: keep ASS/SSA typesetting untouched, normalize plain SRT/VTT cleanly.
    mpv_set_opt(
        mpv,
        "sub-ass-override",
        if config.subtitles.respect_ass_typesetting {
            "no"
        } else {
            "yes"
        },
    )?;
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

    if let RenderBackend::Dmabuf {
        ref egl, ref pool, ..
    } = backend
    {
        let hwdec = select_hwdec(&egl.gl_renderer);
        if !egl.gl_renderer.to_ascii_lowercase().contains("nvidia") {
            mpv_set_opt(mpv, "vaapi-device", &egl.render_node)?;
        }
        mpv_set_opt(mpv, "hwdec", hwdec)?;
        // Crisp cinema scaling & FBO-matched dithering (10-bit on ABGR2101010 / ABGR16161616F).
        let dither_depth = match pool.info.fourcc_name {
            "ABGR2101010" | "ABGR16161616F" => "10",
            _ => "8",
        };
        mpv_set_opt(mpv, "dither", "fruit")?;
        mpv_set_opt(mpv, "dither-depth", dither_depth)?;
        mpv_set_opt(mpv, "scale", "spline36")?;
        mpv_set_opt(mpv, "cscale", "spline36")?;
        mpv_set_opt(mpv, "dscale", "mitchell")?;
        mpv_set_opt(mpv, "correct-downscaling", "yes")?;
        mpv_set_opt(mpv, "linear-downscaling", "yes")?;
        mpv_set_opt(mpv, "sigmoid-upscaling", "yes")?;
    } else {
        mpv_set_opt(mpv, "hwdec", "no")?;
    }

    if std::env::args().any(|a| a == "--snap" || a == "--out") {
        let _ = mpv_set_opt(mpv, "ao", "null");
    }

    let rc = unsafe { ffi::mpv_initialize(mpv) };
    if rc < 0 {
        return Err(format!("mpv_initialize failed: {rc}"));
    }

    // Populate initial PipeWire/ALSA audio device list.
    refresh_audio_devices(mpv, &audio_devices);
    for (index, property) in [c"track-list", c"aid", c"sid", c"secondary-sid"]
        .into_iter()
        .enumerate()
    {
        // Polling also reconciles changes when observation isn't available.
        unsafe {
            ffi::mpv_observe_property(
                mpv,
                index as u64 + 1,
                property.as_ptr(),
                ffi::MPV_FORMAT_NONE,
            );
        }
    }

    // Apply the configured video pipeline selections through the same path as live commands.
    apply_shader_preset(mpv, &state, gpu_backend, config.shader_preset);
    apply_tone_mapping(mpv, &state, gpu_backend, config.hdr_tone_mapping);

    let mut render_ctx: *mut ffi::mpv_render_context = std::ptr::null_mut();
    let api_gl = CString::new("opengl").expect("cstr");
    let api_sw = CString::new("sw").expect("cstr");
    let mut gl_init = ffi::mpv_opengl_init_params {
        get_proc_address: Some(mpv_get_proc_address),
        get_proc_address_ctx: std::ptr::null_mut(),
    };
    let mut advanced: c_int = 0;

    let rc = match &backend {
        RenderBackend::Dmabuf { .. } => {
            // `vaapi-copy` / `nvdec-copy` upload decoded planes via OpenGL textures and do not
            // need `MPV_RENDER_PARAM_DRM_DISPLAY_V2` (which otherwise opens a redundant EGL
            // VA-API interop display and logs `drmprime-overlay` Bad file descriptor errors).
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
        return Err(format!("mpv_render_context_create failed: {rc}"));
    }
    let _renderer = Renderer(render_ctx);

    let wake_ptr = Arc::as_ptr(&wakeup) as *mut c_void;
    unsafe {
        ffi::mpv_render_context_set_update_callback(render_ctx, Some(mpv_update_cb), wake_ptr);
    }

    let mut frame_id = 1u64;
    let sw_fmt = CString::new("bgr0").expect("cstr");
    let mut last_poll = Instant::now();
    let mut playback = Playback::default();
    let mut frame_due = false;
    let mut last_devices = Instant::now();

    'engine: while running.load(Ordering::Relaxed) {
        let mut resize = None;
        loop {
            let cmd = match rx.try_recv() {
                Ok(cmd) => cmd,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'engine,
            };
            match cmd {
                PlayerCmd::Shutdown => break 'engine,
                PlayerCmd::StopPlayback => {
                    playback.stop(mpv, &state);
                    let _ = mpv_cmd(mpv, &["stop"]);
                    surface.clear();
                    frame_due = false;
                }
                PlayerCmd::Load(req) => {
                    surface.clear();
                    last_gpu_us.store(0, Ordering::Relaxed);
                    frame_due = false;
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
                        &if req.start_secs > 0.0 {
                            format!("{:.2}", req.start_secs)
                        } else {
                            "none".into()
                        },
                    );
                    playback.load(mpv, &state, req);
                }
                PlayerCmd::TogglePause => playback.pause(mpv, None),
                PlayerCmd::SetPaused(p) => playback.pause(mpv, Some(p)),
                PlayerCmd::SeekAbsolute(secs) => {
                    let s = format!("{:.3}", secs.max(0.0));
                    playback.seek(mpv, &state, &["seek", &s, "absolute+exact"]);
                }
                PlayerCmd::SeekRelative(delta) => {
                    let s = format!("{delta:.2}");
                    playback.seek(mpv, &state, &["seek", &s, "relative"]);
                }
                PlayerCmd::SubSeek(dir) => {
                    let d = dir.to_string();
                    playback.seek(mpv, &state, &["sub-seek", &d]);
                }
                PlayerCmd::FrameStep => {
                    let _ = mpv_cmd(mpv, &["frame-step"]);
                }
                PlayerCmd::FrameBackStep => {
                    playback.seek(mpv, &state, &["frame-back-step"]);
                }
                PlayerCmd::SetAudioTrack(id) => playback.select(mpv, &state, "aid", id),
                PlayerCmd::SetSubTrack(id) => playback.select(mpv, &state, "sid", id),
                PlayerCmd::SetSecondarySubTrack(id) => {
                    playback.select(mpv, &state, "secondary-sid", id)
                }
                PlayerCmd::SetSubDelay(secs) => playback.delay(mpv, secs),
                PlayerCmd::SetSubPos(pos) => {
                    let _ = mpv_set_prop(mpv, "sub-pos", &pos.clamp(50, 100).to_string());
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
                PlayerCmd::SetMuted(muted) => {
                    let _ = mpv_set_prop(mpv, "mute", if muted { "yes" } else { "no" });
                }
                PlayerCmd::SetAudioDevice(dev) => {
                    let _ = mpv_set_prop(mpv, "audio-device", &dev);
                    refresh_audio_devices(mpv, &audio_devices);
                }
                PlayerCmd::SetShaderPreset(preset) => {
                    apply_shader_preset(mpv, &state, gpu_backend, preset);
                }
                PlayerCmd::SetToneMapping(tm) => {
                    apply_tone_mapping(mpv, &state, gpu_backend, tm);
                }
                PlayerCmd::Screenshot { path, with_subs } => {
                    let mode = if with_subs { "subtitles" } else { "video" };
                    let _ = mpv_cmd(mpv, &["screenshot-to-file", &path, mode]);
                }
                PlayerCmd::Resize(new_size) => {
                    if (160..=7680).contains(&new_size[0]) && (90..=4320).contains(&new_size[1]) {
                        resize = Some(new_size);
                    }
                }
            }
        }
        if let Some(new_size) = resize {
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
                        let mut old = std::mem::replace(pool, new_pool);
                        old.destroy(egl);
                        frame_due = playback.gate.ready();
                    }
                }
                RenderBackend::Sw { size, buf } if *size != new_size => {
                    *size = new_size;
                    buf.resize((new_size[0] as usize) * (new_size[1] as usize) * 4, 0);
                    frame_due = playback.gate.ready();
                }
                _ => {}
            }
        }

        // Drain mpv events.
        let mut dirty = false;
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
            playback.event(mpv, &state, unsafe { &*ev });
            dirty |= id == ffi::MPV_EVENT_PROPERTY_CHANGE;
            if id == ffi::MPV_EVENT_FILE_LOADED && playback.gate.ready() {
                refresh_audio_devices(mpv, &audio_devices);
            } else if matches!(id, ffi::MPV_EVENT_END_FILE | ffi::MPV_EVENT_QUEUE_OVERFLOW)
                && !playback.gate.ready()
            {
                surface.clear();
            }
        }

        if dirty && playback.gate.ready() {
            playback.refresh(mpv, &state);
        }

        // Render any due frame into Rune's NativeSurface.
        let flags = unsafe { ffi::mpv_render_context_update(render_ctx) };
        frame_due |= flags & ffi::MPV_RENDER_UPDATE_FRAME != 0;
        if frame_due && !playback.gate.ready() {
            let mut skip: c_int = 1;
            let mut params = [
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_SKIP_RENDERING,
                    data: (&mut skip as *mut c_int).cast(),
                },
                ffi::mpv_render_param {
                    r#type: ffi::MPV_RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];
            unsafe {
                ffi::mpv_render_context_render(render_ctx, params.as_mut_ptr());
                ffi::mpv_render_context_report_swap(render_ctx);
            }
            frame_due = false;
        } else if frame_due {
            match &mut backend {
                RenderBackend::Dmabuf { egl, pool, .. } => {
                    if let Some(lease) = pool.tracker.acquire() {
                        frame_due = false;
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
                    frame_due = false;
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
        if playback.gate.ready() && last_poll.elapsed() >= Duration::from_millis(120) {
            last_poll = Instant::now();
            playback.refresh(mpv, &state);
            playback
                .telemetry
                .poll(mpv, &state, last_gpu_us.load(Ordering::Relaxed), &backend);
        }
        if last_devices.elapsed() >= Duration::from_secs(2) {
            last_devices = Instant::now();
            refresh_audio_devices(mpv, &audio_devices);
        }
    }

    playback.stop(mpv, &state);
    surface.clear();
    Ok(())
}

/// Applies `preset` on the GPU backend and records it in the snapshot.
///
/// Software rendering has no GLSL pipeline, so it only records the choice.
/// When the chain or mpv property fails, the previous accepted selection stands.
fn apply_shader_preset(
    mpv: *mut ffi::mpv_handle,
    state: &Mutex<PlaybackSnapshot>,
    gpu_backend: bool,
    preset: ShaderPreset,
) {
    if gpu_backend
        && let Err(e) =
            shaders::glsl_shader_chain(preset).and_then(|chain| set_shader_chain(mpv, &chain))
    {
        tracing::warn!(error = %e, ?preset, "shader preset unavailable; keeping previous selection");
        return;
    }
    if let Ok(mut s) = state.lock() {
        s.shader_preset = preset;
    }
}

fn set_shader_chain(mpv: *mut ffi::mpv_handle, chain: &str) -> Result<(), String> {
    if chain.is_empty() {
        // mpv 0.42 parses an empty string property as one empty path, not an empty list.
        mpv_cmd(mpv, &["change-list", "glsl-shaders", "clr", ""])
    } else {
        mpv_set_prop(mpv, "glsl-shaders", chain)
    }
}

/// Applies `tm` on the GPU backend and records it in the snapshot.
///
/// Software rendering only records the choice; a rejected property keeps the
/// previous accepted selection.
fn apply_tone_mapping(
    mpv: *mut ffi::mpv_handle,
    state: &Mutex<PlaybackSnapshot>,
    gpu_backend: bool,
    tm: ToneMapping,
) {
    if gpu_backend && let Err(e) = mpv_set_prop(mpv, "tone-mapping", tm.mpv_value()) {
        tracing::warn!(error = %e, ?tm, "mpv rejected tone mapping; keeping previous selection");
        return;
    }
    if let Ok(mut s) = state.lock() {
        s.hdr_tone_mapping = tm;
    }
}

fn refresh_audio_devices(mpv: *mut ffi::mpv_handle, out: &Arc<Mutex<Vec<AudioDeviceInfo>>>) {
    if let Some(raw) = mpv_get_json(mpv, "audio-device-list")
        && let Ok(list) = serde_json::from_value::<Vec<AudioDeviceInfo>>(raw)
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
    command(mpv, None, args)
}

fn mpv_cmd_async(mpv: *mut ffi::mpv_handle, userdata: u64, args: &[&str]) -> Result<(), String> {
    command(mpv, Some(userdata), args)
}

fn command(mpv: *mut ffi::mpv_handle, userdata: Option<u64>, args: &[&str]) -> Result<(), String> {
    let cstrings: Vec<CString> = args
        .iter()
        .map(|s| CString::new(*s).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let mut ptrs: Vec<*const std::ffi::c_char> = cstrings.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let rc = unsafe {
        match userdata {
            Some(id) => ffi::mpv_command_async(mpv, id, ptrs.as_ptr()),
            None => ffi::mpv_command(mpv, ptrs.as_ptr()),
        }
    };
    if rc < 0 {
        Err(format!("mpv_command({}): {rc}", args[0]))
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
