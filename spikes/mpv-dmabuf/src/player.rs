use std::ffi::{CStr, CString, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rune::NativeSurface;
use rune::native_surface::{ByteFrame, ColorInfo, Format, linux};

use crate::dmabuf_pool::{DmabufPool, EglGbmContext, PoolInfo, mpv_get_proc_address};
use crate::ffi;

#[derive(Clone, Debug)]
pub struct SpikeConfig {
    pub url: String,
    pub size: [u32; 2],
    pub prefer_10bit: bool,
    pub force_sw: bool,
    pub mute: bool,
    pub flip_y: bool,
    pub auth_header: Option<String>,
    pub start_secs: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Telemetry {
    pub backend: String,
    pub pool: Option<PoolInfo>,
    pub hwdec_current: String,
    pub video_codec: String,
    pub video_dims: String,
    pub frames_rendered: u64,
    pub frames_skipped_busy: u64,
    pub time_to_first_frame_ms: Option<f64>,
    pub mpv_render_us: Vec<u64>,
    pub gpu_pass_us: Vec<u64>,
    pub submit_to_complete_us: Vec<u64>,
    pub resizes_done: u64,
    pub last_error: Option<String>,
}

impl Telemetry {
    pub fn summary_line(&self) -> String {
        let p50_mpv = percentile(&self.mpv_render_us, 50);
        let p95_mpv = percentile(&self.mpv_render_us, 95);
        let p50_gpu = percentile(&self.gpu_pass_us, 50);
        let p95_gpu = percentile(&self.gpu_pass_us, 95);
        let ttff = self
            .time_to_first_frame_ms
            .map(|ms| format!("{ms:.1}ms"))
            .unwrap_or_else(|| "pending".into());
        format!(
            "backend={} | hwdec={} | codec={} {} | frames={} (busy_skip={}) | ttff={} | mpv_render p50={}us p95={}us | gpu_pass p50={}us p95={}us",
            self.backend,
            if self.hwdec_current.is_empty() { "?" } else { &self.hwdec_current },
            if self.video_codec.is_empty() { "?" } else { &self.video_codec },
            self.video_dims,
            self.frames_rendered,
            self.frames_skipped_busy,
            ttff,
            p50_mpv,
            p95_mpv,
            p50_gpu,
            p95_gpu,
        )
    }
}

pub fn percentile(samples: &[u64], pct: usize) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let idx = ((sorted.len() - 1) * pct) / 100;
    sorted[idx]
}

pub enum PlayerCmd {
    TogglePause,
    SeekRelative(f64),
    Resize([u32; 2]),
    Stop,
}

#[derive(Clone)]
pub struct PlayerControl {
    tx: Sender<PlayerCmd>,
    wakeup: Arc<WakeSignal>,
}

impl PlayerControl {
    pub fn send(&self, cmd: PlayerCmd) {
        let _ = self.tx.send(cmd);
        self.wakeup.notify();
    }
}

pub struct PlayerHandle {
    tx: Sender<PlayerCmd>,
    wakeup: Arc<WakeSignal>,
    pub telemetry: Arc<Mutex<Telemetry>>,
}

impl PlayerHandle {
    pub fn send(&self, cmd: PlayerCmd) {
        let _ = self.tx.send(cmd);
        self.wakeup.notify();
    }

    pub fn clone_sender(&self) -> PlayerControl {
        PlayerControl {
            tx: self.tx.clone(),
            wakeup: self.wakeup.clone(),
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
                let (mut g, _) = self.cv.wait_timeout(f, dur).unwrap_or_else(|e| e.into_inner());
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

pub fn spawn_player(
    surface: NativeSurface,
    config: SpikeConfig,
    running: Arc<AtomicBool>,
) -> PlayerHandle {
    let (tx, rx) = mpsc::channel();
    let wakeup = Arc::new(WakeSignal::new());
    let telemetry = Arc::new(Mutex::new(Telemetry {
        backend: "initializing".into(),
        ..Telemetry::default()
    }));

    // Attach Rune's NativeSurface GPU observer to measure exact submit->complete and GPU pass times.
    {
        let tel = telemetry.clone();
        surface.set_observer(Arc::new(move |timing| {
            if let Ok(mut t) = tel.lock() {
                if let Some(done) = timing.completed_at {
                    let us = done.saturating_duration_since(timing.submitted_at).as_micros() as u64;
                    if t.submit_to_complete_us.len() < 4096 {
                        t.submit_to_complete_us.push(us);
                    }
                }
                if let (Some(gs), Some(ge)) = (timing.gpu_start_seconds, timing.gpu_end_seconds) {
                    if ge >= gs {
                        let us = ((ge - gs) * 1_000_000.0) as u64;
                        if t.gpu_pass_us.len() < 4096 {
                            t.gpu_pass_us.push(us);
                        }
                    }
                }
            }
        }));
    }

    let wake_thread = wakeup.clone();
    let tel_thread = telemetry.clone();
    std::thread::Builder::new()
        .name("mpv-dmabuf".into())
        .spawn(move || {
            if let Err(e) = run_player_loop(surface, config, rx, wake_thread, tel_thread.clone(), running) {
                eprintln!("[mpv-dmabuf] fatal: {e}");
                if let Ok(mut t) = tel_thread.lock() {
                    t.last_error = Some(e);
                }
            }
        })
        .expect("spawn mpv-dmabuf thread");

    PlayerHandle {
        tx,
        wakeup,
        telemetry,
    }
}

fn wait_for_dmabuf_target(timeout: Duration) -> Option<(String, Vec<(u32, u64)>)> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(target) = linux::import_target() {
            let formats = linux::import_formats();
            if let Some(node) = target.render_node {
                if !formats.is_empty() {
                    return Some((node, formats));
                }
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
        let msg = unsafe { CStr::from_ptr(ffi::mpv_error_string(rc)).to_string_lossy() };
        Err(format!("mpv_set_option_string({k}={v}): {msg}"))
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

fn mpv_cmd(mpv: *mut ffi::mpv_handle, args: &[&str]) -> Result<(), String> {
    let cstrings: Vec<CString> = args
        .iter()
        .map(|s| CString::new(*s).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let mut ptrs: Vec<*const std::ffi::c_char> = cstrings.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let rc = unsafe { ffi::mpv_command(mpv, ptrs.as_ptr()) };
    if rc < 0 {
        let msg = unsafe { CStr::from_ptr(ffi::mpv_error_string(rc)).to_string_lossy() };
        Err(format!("mpv_command({args:?}): {msg}"))
    } else {
        Ok(())
    }
}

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

fn run_player_loop(
    surface: NativeSurface,
    config: SpikeConfig,
    rx: Receiver<PlayerCmd>,
    wakeup: Arc<WakeSignal>,
    telemetry: Arc<Mutex<Telemetry>>,
    running: Arc<AtomicBool>,
) -> Result<(), String> {
    let t0 = Instant::now();

    // 1. Wait for Rune's Vulkan device to publish its render node + supported DRM modifiers.
    let mut backend = if config.force_sw {
        if let Ok(mut t) = telemetry.lock() {
            t.backend = "sw (forced)".into();
        }
        RenderBackend::Sw {
            size: config.size,
            buf: vec![0u8; (config.size[0] as usize) * (config.size[1] as usize) * 4],
        }
    } else if let Some((render_node, rune_formats)) = wait_for_dmabuf_target(Duration::from_secs(2)) {
        eprintln!(
            "[mpv-dmabuf] Rune Vulkan render_node={render_node}, {} importable (fourcc, modifier) pairs",
            rune_formats.len()
        );
        match EglGbmContext::new(&render_node).and_then(|egl| {
            let pool = DmabufPool::new(&egl, config.size, &rune_formats, config.prefer_10bit)?;
            Ok((egl, pool))
        }) {
            Ok((egl, pool)) => {
                eprintln!(
                    "[mpv-dmabuf] ZERO-COPY READY: node={} gl='{}' fourcc={} modifier=0x{:x} native_fence={}",
                    pool.info.render_node,
                    pool.info.gl_renderer,
                    pool.info.fourcc_name,
                    pool.info.modifier,
                    pool.info.native_fence
                );
                if let Ok(mut t) = telemetry.lock() {
                    t.backend = format!(
                        "dmabuf-zerocopy ({}, mod=0x{:x}, fence={})",
                        pool.info.fourcc_name, pool.info.modifier, pool.info.native_fence
                    );
                    t.pool = Some(pool.info.clone());
                }
                RenderBackend::Dmabuf {
                    egl,
                    pool,
                    rune_formats,
                    prefer_10bit: config.prefer_10bit,
                }
            }
            Err(e) => {
                eprintln!("[mpv-dmabuf] dmabuf init failed ({e}); falling back to SW render");
                if let Ok(mut t) = telemetry.lock() {
                    t.backend = format!("sw (dmabuf fallback: {e})");
                    t.last_error = Some(e);
                }
                RenderBackend::Sw {
                    size: config.size,
                    buf: vec![0u8; (config.size[0] as usize) * (config.size[1] as usize) * 4],
                }
            }
        }
    } else {
        eprintln!("[mpv-dmabuf] no Rune Vulkan dmabuf target published; using SW render");
        if let Ok(mut t) = telemetry.lock() {
            t.backend = "sw (no dmabuf target)".into();
        }
        RenderBackend::Sw {
            size: config.size,
            buf: vec![0u8; (config.size[0] as usize) * (config.size[1] as usize) * 4],
        }
    };

    // 2. Initialize libmpv.
    let mpv = unsafe { ffi::mpv_create() };
    if mpv.is_null() {
        return Err("mpv_create returned null".into());
    }
    mpv_set_opt(mpv, "vo", "libmpv")?;
    mpv_set_opt(mpv, "terminal", "yes")?;
    mpv_set_opt(mpv, "msg-level", "all=warn,ffmpeg=warn")?;
    mpv_set_opt(mpv, "keep-open", "yes")?;
    mpv_set_opt(mpv, "loop-file", "inf")?;
    mpv_set_opt(mpv, "cache", "yes")?;
    mpv_set_opt(mpv, "demuxer-max-bytes", "512MiB")?;
    mpv_set_opt(mpv, "demuxer-readahead-secs", "60")?;
    mpv_set_opt(mpv, "vd-lavc-dr", "yes")?;
    if let RenderBackend::Dmabuf { ref egl, .. } = backend {
        mpv_set_opt(mpv, "vaapi-device", &egl.render_node)?;
        mpv_set_opt(mpv, "hwdec", "vaapi-copy,nvdec-copy,auto-safe")?;
    } else {
        mpv_set_opt(mpv, "hwdec", "no")?;
    }
    if config.mute {
        mpv_set_opt(mpv, "ao", "null")?;
        mpv_set_opt(mpv, "mute", "yes")?;
    }
    if let Some(ref hdr) = config.auth_header {
        mpv_set_opt(mpv, "http-header-fields", hdr)?;
    }
    if let Some(secs) = config.start_secs {
        mpv_set_opt(mpv, "start", &format!("{secs:.2}"))?;
    }

    let rc = unsafe { ffi::mpv_initialize(mpv) };
    if rc < 0 {
        unsafe { ffi::mpv_terminate_destroy(mpv) };
        return Err(format!("mpv_initialize failed: {rc}"));
    }

    // 3. Create mpv_render_context.
    let mut render_ctx: *mut ffi::mpv_render_context = std::ptr::null_mut();
    let api_gl = CString::new("opengl").unwrap();
    let api_sw = CString::new("sw").unwrap();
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

    // 4. Load the media URL / file.
    mpv_cmd(mpv, &["loadfile", &config.url])?;

    let mut frame_id: u64 = 1;
    let sw_fmt = CString::new("bgr0").unwrap();
    let mut probed_meta = false;

    'outer: while running.load(Ordering::Relaxed) {
        // Drain control commands.
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                PlayerCmd::Stop => break 'outer,
                PlayerCmd::TogglePause => {
                    let _ = mpv_cmd(mpv, &["cycle", "pause"]);
                }
                PlayerCmd::SeekRelative(secs) => {
                    let s = format!("{secs:.2}");
                    let _ = mpv_cmd(mpv, &["seek", &s, "relative"]);
                }
                PlayerCmd::Resize(new_size) => {
                    if new_size[0] >= 64 && new_size[1] >= 64 {
                        match &mut backend {
                            RenderBackend::Dmabuf {
                                egl,
                                pool,
                                rune_formats,
                                prefer_10bit,
                            } => {
                                if pool.info.size != new_size {
                                    match DmabufPool::new(egl, new_size, rune_formats, *prefer_10bit) {
                                        Ok(new_pool) => {
                                            let old = std::mem::replace(pool, new_pool);
                                            old.destroy(egl);
                                            if let Ok(mut t) = telemetry.lock() {
                                                t.resizes_done += 1;
                                                t.pool = Some(pool.info.clone());
                                            }
                                        }
                                        Err(e) => {
                                            eprintln!("[mpv-dmabuf] resize failed: {e}");
                                        }
                                    }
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

        // Drain mpv events (non-blocking).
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
                break 'outer;
            }
            if id == ffi::MPV_EVENT_FILE_LOADED && !probed_meta {
                probed_meta = true;
                let hwdec = mpv_get_str(mpv, "hwdec-current");
                let codec = mpv_get_str(mpv, "video-codec");
                let vw = mpv_get_str(mpv, "width");
                let vh = mpv_get_str(mpv, "height");
                let dims = if !vw.is_empty() && !vh.is_empty() {
                    format!("{vw}x{vh}")
                } else {
                    String::new()
                };
                eprintln!("[mpv-dmabuf] file loaded: hwdec={hwdec} codec='{codec}' dims={dims}");
                if let Ok(mut t) = telemetry.lock() {
                    t.hwdec_current = hwdec;
                    t.video_codec = codec;
                    t.video_dims = dims;
                }
            }
        }

        let flags = unsafe { ffi::mpv_render_context_update(render_ctx) };
        if (flags & ffi::MPV_RENDER_UPDATE_FRAME) != 0 {
            let render_start = Instant::now();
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
                        let mut flip_y: c_int = if config.flip_y { 1 } else { 0 };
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
                        let rrc = unsafe { ffi::mpv_render_context_render(render_ctx, params.as_mut_ptr()) };
                        if rrc == 0 && frame_id == 5 && std::env::var("SPIKE_PROBE_ORIENT").is_ok() {
                            let mut px_row_top = [0u8; 4];
                            let mut px_row_bot = [0u8; 4];
                            unsafe {
                                ffi::glBindFramebuffer(ffi::GL_FRAMEBUFFER, slot.fbo);
                                ffi::glReadPixels(
                                    (w / 2) as c_int,
                                    16,
                                    1,
                                    1,
                                    ffi::GL_RGBA,
                                    ffi::GL_UNSIGNED_BYTE,
                                    px_row_top.as_mut_ptr().cast(),
                                );
                                ffi::glReadPixels(
                                    (w / 2) as c_int,
                                    (h - 16) as c_int,
                                    1,
                                    1,
                                    ffi::GL_RGBA,
                                    ffi::GL_UNSIGNED_BYTE,
                                    px_row_bot.as_mut_ptr().cast(),
                                );
                                ffi::glBindFramebuffer(ffi::GL_FRAMEBUFFER, 0);
                            }
                            eprintln!(
                                "[mpv-dmabuf] ORIENT PROBE (flip_y={}): mem_row_16(vk_top)={:?} mem_row_h-16(vk_bot)={:?}",
                                flip_y, px_row_top, px_row_bot
                            );
                        }
                        let fence_fd = egl.export_fence();
                        unsafe { ffi::mpv_render_context_report_swap(render_ctx) };
                        let render_us = render_start.elapsed().as_micros() as u64;

                        if rrc == 0 {
                            let tel_err = telemetry.clone();
                            let mut dmabuf = linux::Dmabuf::new(slot.buffer.clone()).on_read(move |res| {
                                // `_lease` drops here (or if the closure itself is dropped on skip),
                                // guaranteeing the slot always returns to the pool.
                                let _lease = lease;
                                if let Err(e) = res {
                                    eprintln!("[mpv-dmabuf] Rune dmabuf on_read error: {e}");
                                    if let Ok(mut t) = tel_err.lock() {
                                        t.last_error = Some(e);
                                    }
                                }
                            });
                            if let Some(fd) = fence_fd {
                                dmabuf = dmabuf.acquire_fence(fd);
                            }
                            if let Err(e) = surface.push_dmabuf(dmabuf, frame_id) {
                                eprintln!("[mpv-dmabuf] push_dmabuf error: {e}");
                                if let Ok(mut t) = telemetry.lock() {
                                    t.last_error = Some(e);
                                }
                            } else {
                                if frame_id <= 3 || frame_id % 24 == 0 {
                                    eprintln!("[mpv-dmabuf] pushed dmabuf frame {frame_id} slot={slot_idx} render={render_us}us");
                                }
                                record_frame(&telemetry, t0, render_us, mpv);
                                frame_id += 1;
                            }
                        }
                    } else {
                        if let Ok(mut t) = telemetry.lock() {
                            t.frames_skipped_busy += 1;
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
                    let rrc = unsafe { ffi::mpv_render_context_render(render_ctx, params.as_mut_ptr()) };
                    unsafe { ffi::mpv_render_context_report_swap(render_ctx) };
                    let render_us = render_start.elapsed().as_micros() as u64;
                    if rrc == 0 {
                        let mut frame_bytes = buf.clone();
                        // Ensure opaque alpha for bgr0 -> BGRA.
                        for px in frame_bytes.chunks_exact_mut(4) {
                            px[3] = 255;
                        }
                        let bf = ByteFrame::new(
                            w,
                            h,
                            Format::Bgra,
                            ColorInfo::default(),
                            [frame_bytes, Vec::new()],
                        );
                        let _ = surface.push_bytes(bf, frame_id);
                        record_frame(&telemetry, t0, render_us, mpv);
                        frame_id += 1;
                    }
                }
            }
        } else {
            wakeup.wait_timeout(Duration::from_millis(8));
        }
    }

    // Strict teardown order: clear Rune surface -> free mpv_render_context on EGL thread -> destroy mpv -> destroy pool/EGL.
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

fn record_frame(
    telemetry: &Arc<Mutex<Telemetry>>,
    t0: Instant,
    render_us: u64,
    mpv: *mut ffi::mpv_handle,
) {
    if let Ok(mut t) = telemetry.lock() {
        t.frames_rendered += 1;
        if t.time_to_first_frame_ms.is_none() {
            t.time_to_first_frame_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
        }
        if t.frames_rendered == 5 || t.hwdec_current.is_empty() {
            let hw = mpv_get_str(mpv, "hwdec-current");
            if !hw.is_empty() {
                t.hwdec_current = hw;
            }
        }
        if t.mpv_render_us.len() < 4096 {
            t.mpv_render_us.push(render_us);
        }
    }
}
