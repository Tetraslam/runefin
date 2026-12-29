//! Zero-copy GBM + EGL DMA-BUF FBO ring feeding `rune::NativeSurface`.
//!
//! Hardware-validated on Intel Arrow Lake-P Arc (Mesa 26.2.5) + Rune Vulkan (`080b627`):
//! - Matches Rune's exact Vulkan render node via `rune::native_surface::linux::import_target()`
//! - Negotiates explicit renderable DRM modifiers (preferring 10-bit `ABGR2101010` tiled)
//! - Uses `SlotLease` Drop guard so skipped/replaced frames never leak slots
//! - Flushes GL before `eglCreateSyncKHR(EGL_SYNC_NATIVE_FENCE_ANDROID)` to avoid Mesa Iris 4K abort

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::fs::OpenOptions;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rune::native_surface::linux::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    DmabufBuffer, DmabufPlane,
};

use crate::ffi;

pub const SLOT_COUNT: usize = 3;

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct PoolInfo {
    pub render_node: String,
    pub gl_renderer: String,
    pub fourcc_name: &'static str,
    pub modifier: u64,
    pub size: [u32; 2],
    pub native_fence: bool,
}

pub struct Slot {
    bo: *mut ffi::gbm_bo,
    egl_image: ffi::EGLImageKHR,
    texture: c_uint,
    pub fbo: c_uint,
    pub buffer: Arc<DmabufBuffer>,
    pub internal_format: c_int,
}

pub struct SlotTracker {
    in_use: Mutex<[bool; SLOT_COUNT]>,
    cv: Condvar,
}

pub struct SlotLease {
    tracker: Arc<SlotTracker>,
    slot_idx: usize,
}

impl SlotLease {
    pub fn index(&self) -> usize {
        self.slot_idx
    }
}

impl Drop for SlotLease {
    fn drop(&mut self) {
        self.tracker.release(self.slot_idx);
    }
}

impl SlotTracker {
    pub(crate) fn new() -> Self {
        Self {
            in_use: Mutex::new([false; SLOT_COUNT]),
            cv: Condvar::new(),
        }
    }

    pub fn acquire(self: &Arc<Self>) -> Option<SlotLease> {
        let mut guard = self.in_use.lock().unwrap_or_else(PoisonError::into_inner);
        let deadline = Instant::now() + Duration::from_millis(40);
        loop {
            if let Some(idx) = guard.iter().position(|used| !*used) {
                guard[idx] = true;
                return Some(SlotLease {
                    tracker: self.clone(),
                    slot_idx: idx,
                });
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (g, res) = self
                .cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(PoisonError::into_inner);
            guard = g;
            if res.timed_out() {
                return guard.iter().position(|used| !*used).map(|idx| {
                    guard[idx] = true;
                    SlotLease {
                        tracker: self.clone(),
                        slot_idx: idx,
                    }
                });
            }
        }
    }

    fn release(&self, idx: usize) {
        // Runs from `SlotLease::drop` on Rune's threads: a poisoned lock must not strand the slot.
        let mut guard = self.in_use.lock().unwrap_or_else(PoisonError::into_inner);
        guard[idx] = false;
        self.cv.notify_one();
    }
}

struct EglProcs {
    create_image_khr: ffi::PFNEGLCREATEIMAGEKHRPROC,
    destroy_image_khr: ffi::PFNEGLDESTROYIMAGEKHRPROC,
    query_dmabuf_modifiers_ext: Option<ffi::PFNEGLQUERYDMABUFMODIFIERSEXTPROC>,
    create_sync_khr: Option<ffi::PFNEGLCREATESYNCKHRPROC>,
    destroy_sync_khr: Option<ffi::PFNEGLDESTROYSYNCKHRPROC>,
    dup_native_fence_fd: Option<ffi::PFNEGLDUPNATIVEFENCEFDANDROIDPROC>,
    image_target_texture_2d: ffi::PFNGLEGLIMAGETARGETTEXTURE2DOESPROC,
}

/// Owns whatever part of the GBM + EGL stack exists so far, so every early return in
/// `EglGbmContext::new` tears it down. `Drop` releases EGL, then GBM, then the DRM fd.
struct EglHandles {
    gbm: *mut ffi::gbm_device,
    dpy: ffi::EGLDisplay,
    initialized: bool,
    ctx: ffi::EGLContext,
    /// Kept alive for the lifetime of `gbm` and `dpy`; dropped last.
    _drm_file: std::fs::File,
}

impl Drop for EglHandles {
    fn drop(&mut self) {
        unsafe {
            if self.ctx != ffi::EGL_NO_CONTEXT {
                ffi::eglMakeCurrent(
                    self.dpy,
                    ffi::EGL_NO_SURFACE,
                    ffi::EGL_NO_SURFACE,
                    ffi::EGL_NO_CONTEXT,
                );
                ffi::eglDestroyContext(self.dpy, self.ctx);
            }
            if self.initialized {
                ffi::eglTerminate(self.dpy);
            }
            ffi::gbm_device_destroy(self.gbm);
        }
    }
}

pub struct EglGbmContext {
    handles: EglHandles,
    procs: EglProcs,
    pub render_node: String,
    pub gl_renderer: String,
    pub native_fence_supported: bool,
}

impl EglGbmContext {
    pub fn new(render_node: &str) -> Result<Self, String> {
        Self::with_proc_loader(render_node, load_proc)
    }

    /// `new` with an injectable GL/EGL symbol loader, so tests can fail initialization late.
    pub(crate) fn with_proc_loader(
        render_node: &str,
        load_proc: impl Fn(&str) -> Option<*mut c_void>,
    ) -> Result<Self, String> {
        let drm_file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(render_node)
            .map_err(|e| format!("open {render_node}: {e}"))?;

        let gbm = unsafe { ffi::gbm_create_device(drm_file.as_raw_fd()) };
        if gbm.is_null() {
            return Err(format!("gbm_create_device failed on {render_node}"));
        }

        let mut handles = EglHandles {
            gbm,
            dpy: ffi::EGL_NO_DISPLAY,
            initialized: false,
            ctx: ffi::EGL_NO_CONTEXT,
            _drm_file: drm_file,
        };

        let dpy = unsafe {
            ffi::eglGetPlatformDisplay(ffi::EGL_PLATFORM_GBM_KHR, gbm.cast(), std::ptr::null())
        };
        if dpy == ffi::EGL_NO_DISPLAY {
            return Err(format!(
                "eglGetPlatformDisplay(GBM) failed: 0x{:x}",
                unsafe { ffi::eglGetError() }
            ));
        }
        handles.dpy = dpy;

        let mut major = 0;
        let mut minor = 0;
        if unsafe { ffi::eglInitialize(dpy, &mut major, &mut minor) } == ffi::EGL_FALSE {
            return Err(format!("eglInitialize failed: 0x{:x}", unsafe {
                ffi::eglGetError()
            }));
        }
        handles.initialized = true;

        let exts = unsafe {
            let p = ffi::eglQueryString(dpy, ffi::EGL_EXTENSIONS);
            if p.is_null() {
                String::new()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };

        let ctx = create_gl_context(dpy)?;
        handles.ctx = ctx;
        if unsafe { ffi::eglMakeCurrent(dpy, ffi::EGL_NO_SURFACE, ffi::EGL_NO_SURFACE, ctx) }
            == ffi::EGL_FALSE
        {
            return Err(format!("eglMakeCurrent failed: 0x{:x}", unsafe {
                ffi::eglGetError()
            }));
        }

        let gl_renderer = unsafe {
            let p = ffi::glGetString(ffi::GL_RENDERER);
            if p.is_null() {
                "unknown".into()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };

        let create_image_khr: ffi::PFNEGLCREATEIMAGEKHRPROC = unsafe {
            std::mem::transmute(
                load_proc("eglCreateImageKHR")
                    .ok_or_else(|| "missing eglCreateImageKHR".to_string())?,
            )
        };
        let destroy_image_khr: ffi::PFNEGLDESTROYIMAGEKHRPROC = unsafe {
            std::mem::transmute(
                load_proc("eglDestroyImageKHR")
                    .ok_or_else(|| "missing eglDestroyImageKHR".to_string())?,
            )
        };
        let image_target_texture_2d: ffi::PFNGLEGLIMAGETARGETTEXTURE2DOESPROC = unsafe {
            std::mem::transmute(
                load_proc("glEGLImageTargetTexture2DOES")
                    .ok_or_else(|| "missing glEGLImageTargetTexture2DOES".to_string())?,
            )
        };
        let query_dmabuf_modifiers_ext =
            load_proc("eglQueryDmaBufModifiersEXT").map(|p| unsafe { std::mem::transmute(p) });

        let has_fence_ext = exts
            .split_whitespace()
            .any(|e| e == "EGL_ANDROID_native_fence_sync");
        let create_sync_khr = if has_fence_ext {
            load_proc("eglCreateSyncKHR").map(|p| unsafe { std::mem::transmute(p) })
        } else {
            None
        };
        let destroy_sync_khr = if has_fence_ext {
            load_proc("eglDestroySyncKHR").map(|p| unsafe { std::mem::transmute(p) })
        } else {
            None
        };
        let dup_native_fence_fd = if has_fence_ext {
            load_proc("eglDupNativeFenceFDANDROID").map(|p| unsafe { std::mem::transmute(p) })
        } else {
            None
        };
        let native_fence_supported = create_sync_khr.is_some()
            && destroy_sync_khr.is_some()
            && dup_native_fence_fd.is_some();

        Ok(Self {
            handles,
            procs: EglProcs {
                create_image_khr,
                destroy_image_khr,
                query_dmabuf_modifiers_ext,
                create_sync_khr,
                destroy_sync_khr,
                dup_native_fence_fd,
                image_target_texture_2d,
            },
            render_node: render_node.to_string(),
            gl_renderer,
            native_fence_supported,
        })
    }

    pub fn export_fence(&self) -> Option<OwnedFd> {
        if let (Some(create_sync), Some(destroy_sync), Some(dup_fd)) = (
            self.procs.create_sync_khr,
            self.procs.destroy_sync_khr,
            self.procs.dup_native_fence_fd,
        ) {
            unsafe {
                // Flush FBO writes before creating native sync fence (fixes Mesa Iris 4K abort).
                ffi::glFlush();
                let attribs = [ffi::EGL_NONE];
                let sync = create_sync(
                    self.handles.dpy,
                    ffi::EGL_SYNC_NATIVE_FENCE_ANDROID,
                    attribs.as_ptr(),
                );
                if sync != ffi::EGL_NO_SYNC_KHR {
                    ffi::glFlush();
                    let fd = dup_fd(self.handles.dpy, sync);
                    destroy_sync(self.handles.dpy, sync);
                    if fd >= 0 {
                        return Some(OwnedFd::from_raw_fd(fd));
                    }
                }
            }
        }
        unsafe { ffi::glFinish() };
        None
    }

    fn query_egl_renderable_modifiers(&self, fourcc: u32) -> Option<HashSet<u64>> {
        let query = self.procs.query_dmabuf_modifiers_ext?;
        let mut count: ffi::EGLint = 0;
        let ok = unsafe {
            query(
                self.handles.dpy,
                fourcc as ffi::EGLint,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut count,
            )
        };
        if ok == ffi::EGL_FALSE || count <= 0 {
            return None;
        }
        let mut mods = vec![0u64; count as usize];
        let mut ext_only = vec![0 as ffi::EGLBoolean; count as usize];
        let ok = unsafe {
            query(
                self.handles.dpy,
                fourcc as ffi::EGLint,
                count,
                mods.as_mut_ptr(),
                ext_only.as_mut_ptr(),
                &mut count,
            )
        };
        if ok == ffi::EGL_FALSE {
            return None;
        }
        let mut set = HashSet::new();
        for i in 0..(count.max(0) as usize).min(mods.len()) {
            if ext_only[i] == ffi::EGL_FALSE && mods[i] != DRM_FORMAT_MOD_INVALID {
                set.insert(mods[i]);
            }
        }
        Some(set)
    }
}

pub struct DmabufPool {
    pub slots: Vec<Slot>,
    pub tracker: Arc<SlotTracker>,
    pub info: PoolInfo,
}

/// Intel CCS (Color Control Surface) compressed modifiers (`Y_TILED_*_CCS*` and `4_TILED_*_CCS*`).
/// Multi-plane CCS/CCS_CC surfaces written by headless Mesa Iris EGL and sampled by Vulkan ANV
/// can suffer unresolved aux-plane corruption (magenta/green tile shattering) and `_iris_batch_flush`
/// aborts on Mesa 26.3+. Prefer 1-plane uncompressed hardware tiling (`4_TILED`, `X_TILED`, `Y_TILED`)
/// and linear fallback instead of passing CCS modifiers to `gbm_bo_create_with_modifiers2`.
pub(crate) const fn is_intel_ccs_modifier(modifier: u64) -> bool {
    const DRM_FORMAT_MOD_VENDOR_INTEL: u64 = 0x01;
    let vendor = modifier >> 56;
    let code = modifier & 0x00ff_ffff_ffff_ffff;
    vendor == DRM_FORMAT_MOD_VENDOR_INTEL && matches!(code, 4..=8 | 10..=17)
}

/// Filters and orders candidate DRM modifiers for cross-API EGL -> Vulkan DMA-BUF allocation:
/// 1. Uncompressed tiled modifiers first (excluding Intel CCS/CCS_CC multi-plane compression)
/// 2. `DRM_FORMAT_MOD_LINEAR` next
/// 3. Never mixes CCS modifiers into the same `gbm_bo_create_with_modifiers2` call when uncompressed
///    modifiers exist, because GBM preferentially allocates CCS if present in the array.
pub(crate) fn preferred_modifiers(mods: &[u64]) -> Vec<u64> {
    let mut uncompressed: Vec<u64> = mods
        .iter()
        .copied()
        .filter(|&m| m != DRM_FORMAT_MOD_INVALID && !is_intel_ccs_modifier(m))
        .collect();
    if uncompressed.is_empty() {
        return mods
            .iter()
            .copied()
            .filter(|&m| m != DRM_FORMAT_MOD_INVALID)
            .collect();
    }
    uncompressed.sort_by_key(|&m| {
        if m == DRM_FORMAT_MOD_LINEAR {
            2u8
        } else if m == 0x0100_0000_0000_0009 {
            // I915_FORMAT_MOD_4_TILED: native 1-plane uncompressed tiling on Intel MTL/ARL/LNL.
            0u8
        } else {
            1u8
        }
    });
    uncompressed.dedup();
    uncompressed
}

impl DmabufPool {
    pub fn new(
        ctx: &EglGbmContext,
        size: [u32; 2],
        rune_formats: &[(u32, u64)],
        prefer_10bit: bool,
    ) -> Result<Self, String> {
        let candidates: &[(u32, &'static str, c_int)] = if prefer_10bit {
            &[
                (DRM_FORMAT_ABGR2101010, "ABGR2101010", ffi::GL_RGB10_A2),
                (DRM_FORMAT_ABGR16161616F, "ABGR16161616F", ffi::GL_RGBA16F),
                (DRM_FORMAT_ABGR8888, "ABGR8888", ffi::GL_RGBA8),
                (DRM_FORMAT_ARGB8888, "ARGB8888", ffi::GL_RGBA8),
                (DRM_FORMAT_XBGR8888, "XBGR8888", ffi::GL_RGBA8),
                (DRM_FORMAT_XRGB8888, "XRGB8888", ffi::GL_RGBA8),
            ]
        } else {
            &[
                (DRM_FORMAT_ABGR8888, "ABGR8888", ffi::GL_RGBA8),
                (DRM_FORMAT_ARGB8888, "ARGB8888", ffi::GL_RGBA8),
                (DRM_FORMAT_XBGR8888, "XBGR8888", ffi::GL_RGBA8),
                (DRM_FORMAT_XRGB8888, "XRGB8888", ffi::GL_RGBA8),
            ]
        };

        let mut last_err = String::from("no mutually supported (fourcc, modifier) found");
        for &(fourcc, fourcc_name, internal_format) in candidates {
            let mut mods: Vec<u64> = rune_formats
                .iter()
                .filter(|&&(f, m)| f == fourcc && m != DRM_FORMAT_MOD_INVALID)
                .map(|&(_, m)| m)
                .collect();
            if mods.is_empty() {
                continue;
            }
            if let Some(egl_mods) = ctx.query_egl_renderable_modifiers(fourcc) {
                let intersected: Vec<u64> = mods
                    .iter()
                    .copied()
                    .filter(|m| egl_mods.contains(m))
                    .collect();
                if !intersected.is_empty() {
                    mods = intersected;
                }
            }
            let mods = preferred_modifiers(&mods);

            // Try uncompressed tiled modifiers before falling back to linear.
            let tiled: Vec<u64> = mods
                .iter()
                .copied()
                .filter(|&m| m != DRM_FORMAT_MOD_LINEAR)
                .collect();
            if !tiled.is_empty()
                && let Ok(pool) =
                    Self::allocate_slots(ctx, size, fourcc, fourcc_name, internal_format, &tiled)
            {
                return Ok(pool);
            }

            let linear_or_all: Vec<u64> = if mods.contains(&DRM_FORMAT_MOD_LINEAR) {
                vec![DRM_FORMAT_MOD_LINEAR]
            } else {
                mods
            };
            match Self::allocate_slots(
                ctx,
                size,
                fourcc,
                fourcc_name,
                internal_format,
                &linear_or_all,
            ) {
                Ok(pool) => return Ok(pool),
                Err(e) => last_err = format!("{fourcc_name}: {e}"),
            }
        }
        Err(last_err)
    }

    fn allocate_slots(
        ctx: &EglGbmContext,
        size: [u32; 2],
        fourcc: u32,
        fourcc_name: &'static str,
        internal_format: c_int,
        modifiers: &[u64],
    ) -> Result<Self, String> {
        let mut slots = Vec::with_capacity(SLOT_COUNT);
        let mut actual_modifier = DRM_FORMAT_MOD_INVALID;
        for slot_idx in 0..SLOT_COUNT {
            match allocate_one_slot(ctx, size, fourcc, internal_format, modifiers) {
                Ok((slot, modifier)) => {
                    actual_modifier = modifier;
                    slots.push(slot);
                }
                Err(e) => {
                    for s in slots {
                        destroy_slot(ctx, s);
                    }
                    return Err(format!("slot {slot_idx}: {e}"));
                }
            }
        }
        Ok(Self {
            slots,
            tracker: Arc::new(SlotTracker::new()),
            info: PoolInfo {
                render_node: ctx.render_node.clone(),
                gl_renderer: ctx.gl_renderer.clone(),
                fourcc_name,
                modifier: actual_modifier,
                size,
                native_fence: ctx.native_fence_supported,
            },
        })
    }

    /// Frees the GL, EGL and GBM side of every slot. `ctx` must be current on this thread and be
    /// the context the pool was built with. Dropping a pool without calling this leaks its slots.
    /// Idempotent. The pool has no slots afterwards, so it must not be rendered into again.
    ///
    /// Safe while Rune still holds frames: those keep their own `DmabufBuffer` fds, and their
    /// leases release into this pool's tracker, never a replacement pool's.
    pub fn destroy(&mut self, ctx: &EglGbmContext) {
        if !self.slots.is_empty() {
            // Drain pending GL draws against these FBOs before releasing their EGLImages/BOs.
            unsafe { ffi::glFinish() };
        }
        for s in self.slots.drain(..) {
            destroy_slot(ctx, s);
        }
    }
}

fn allocate_one_slot(
    ctx: &EglGbmContext,
    size: [u32; 2],
    fourcc: u32,
    internal_format: c_int,
    modifiers: &[u64],
) -> Result<(Slot, u64), String> {
    let [w, h] = size;
    let mut bo = unsafe {
        ffi::gbm_bo_create_with_modifiers2(
            ctx.handles.gbm,
            w,
            h,
            fourcc,
            modifiers.as_ptr(),
            modifiers.len() as c_uint,
            ffi::GBM_BO_USE_RENDERING,
        )
    };
    if bo.is_null() {
        bo = unsafe {
            ffi::gbm_bo_create_with_modifiers(
                ctx.handles.gbm,
                w,
                h,
                fourcc,
                modifiers.as_ptr(),
                modifiers.len() as c_uint,
            )
        };
    }
    if bo.is_null() {
        return Err("gbm_bo_create_with_modifiers returned null".into());
    }

    let modifier = unsafe { ffi::gbm_bo_get_modifier(bo) };
    let plane_count = unsafe { ffi::gbm_bo_get_plane_count(bo) };
    if plane_count <= 0 || plane_count > 4 {
        unsafe { ffi::gbm_bo_destroy(bo) };
        return Err(format!("invalid plane_count {plane_count}"));
    }

    let mut egl_fds: Vec<OwnedFd> = Vec::with_capacity(plane_count as usize);
    let mut rune_planes: Vec<DmabufPlane> = Vec::with_capacity(plane_count as usize);
    let mut attribs: Vec<ffi::EGLint> = vec![
        ffi::EGL_WIDTH,
        w as ffi::EGLint,
        ffi::EGL_HEIGHT,
        h as ffi::EGLint,
        ffi::EGL_LINUX_DRM_FOURCC_EXT,
        fourcc as ffi::EGLint,
    ];

    const PLANE_KEYS: [(
        ffi::EGLint,
        ffi::EGLint,
        ffi::EGLint,
        ffi::EGLint,
        ffi::EGLint,
    ); 4] = [
        (
            ffi::EGL_DMA_BUF_PLANE0_FD_EXT,
            ffi::EGL_DMA_BUF_PLANE0_OFFSET_EXT,
            ffi::EGL_DMA_BUF_PLANE0_PITCH_EXT,
            ffi::EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
            ffi::EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
        ),
        (
            ffi::EGL_DMA_BUF_PLANE1_FD_EXT,
            ffi::EGL_DMA_BUF_PLANE1_OFFSET_EXT,
            ffi::EGL_DMA_BUF_PLANE1_PITCH_EXT,
            ffi::EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT,
            ffi::EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT,
        ),
        (
            ffi::EGL_DMA_BUF_PLANE2_FD_EXT,
            ffi::EGL_DMA_BUF_PLANE2_OFFSET_EXT,
            ffi::EGL_DMA_BUF_PLANE2_PITCH_EXT,
            ffi::EGL_DMA_BUF_PLANE2_MODIFIER_LO_EXT,
            ffi::EGL_DMA_BUF_PLANE2_MODIFIER_HI_EXT,
        ),
        (
            ffi::EGL_DMA_BUF_PLANE3_FD_EXT,
            ffi::EGL_DMA_BUF_PLANE3_OFFSET_EXT,
            ffi::EGL_DMA_BUF_PLANE3_PITCH_EXT,
            ffi::EGL_DMA_BUF_PLANE3_MODIFIER_LO_EXT,
            ffi::EGL_DMA_BUF_PLANE3_MODIFIER_HI_EXT,
        ),
    ];

    for p in 0..plane_count {
        let mut raw_fd = unsafe { ffi::gbm_bo_get_fd_for_plane(bo, p) };
        if raw_fd < 0 && p == 0 {
            raw_fd = unsafe { ffi::gbm_bo_get_fd(bo) };
        }
        if raw_fd < 0 {
            unsafe { ffi::gbm_bo_destroy(bo) };
            return Err(format!("gbm_bo_get_fd_for_plane({p}) failed"));
        }
        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let dup_raw = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup_raw < 0 {
            unsafe { ffi::gbm_bo_destroy(bo) };
            return Err("fcntl(F_DUPFD_CLOEXEC) failed".into());
        }
        let dup_owned = unsafe { OwnedFd::from_raw_fd(dup_raw) };
        let offset = unsafe { ffi::gbm_bo_get_offset(bo, p) };
        let stride = unsafe { ffi::gbm_bo_get_stride_for_plane(bo, p) };

        let (k_fd, k_off, k_pitch, k_mod_lo, k_mod_hi) = PLANE_KEYS[p as usize];
        attribs.extend_from_slice(&[
            k_fd,
            owned.as_raw_fd(),
            k_off,
            offset as ffi::EGLint,
            k_pitch,
            stride as ffi::EGLint,
        ]);
        if modifier != DRM_FORMAT_MOD_INVALID {
            attribs.extend_from_slice(&[
                k_mod_lo,
                (modifier & 0xFFFF_FFFF) as u32 as ffi::EGLint,
                k_mod_hi,
                (modifier >> 32) as u32 as ffi::EGLint,
            ]);
        }
        egl_fds.push(owned);
        rune_planes.push(DmabufPlane {
            fd: dup_owned,
            offset,
            stride,
            modifier,
        });
    }
    attribs.push(ffi::EGL_NONE);

    let egl_image = unsafe {
        (ctx.procs.create_image_khr)(
            ctx.handles.dpy,
            ffi::EGL_NO_CONTEXT,
            ffi::EGL_LINUX_DMA_BUF_EXT,
            std::ptr::null_mut(),
            attribs.as_ptr(),
        )
    };
    drop(egl_fds);

    if egl_image == ffi::EGL_NO_IMAGE_KHR {
        let code = unsafe { ffi::eglGetError() };
        unsafe { ffi::gbm_bo_destroy(bo) };
        return Err(format!("eglCreateImageKHR failed: 0x{code:x}"));
    }

    let mut texture: c_uint = 0;
    let mut fbo: c_uint = 0;
    unsafe {
        ffi::glGenTextures(1, &mut texture);
        ffi::glBindTexture(ffi::GL_TEXTURE_2D, texture);
        ffi::glTexParameteri(
            ffi::GL_TEXTURE_2D,
            ffi::GL_TEXTURE_MIN_FILTER,
            ffi::GL_LINEAR,
        );
        ffi::glTexParameteri(
            ffi::GL_TEXTURE_2D,
            ffi::GL_TEXTURE_MAG_FILTER,
            ffi::GL_LINEAR,
        );
        (ctx.procs.image_target_texture_2d)(ffi::GL_TEXTURE_2D, egl_image);
        ffi::glBindTexture(ffi::GL_TEXTURE_2D, 0);

        ffi::glGenFramebuffers(1, &mut fbo);
        ffi::glBindFramebuffer(ffi::GL_FRAMEBUFFER, fbo);
        ffi::glFramebufferTexture2D(
            ffi::GL_FRAMEBUFFER,
            ffi::GL_COLOR_ATTACHMENT0,
            ffi::GL_TEXTURE_2D,
            texture,
            0,
        );
        let status = ffi::glCheckFramebufferStatus(ffi::GL_FRAMEBUFFER);
        ffi::glBindFramebuffer(ffi::GL_FRAMEBUFFER, 0);
        if status != ffi::GL_FRAMEBUFFER_COMPLETE {
            ffi::glDeleteFramebuffers(1, &fbo);
            ffi::glDeleteTextures(1, &texture);
            (ctx.procs.destroy_image_khr)(ctx.handles.dpy, egl_image);
            ffi::gbm_bo_destroy(bo);
            return Err(format!("FBO incomplete: 0x{status:x}"));
        }
    }

    let buffer = DmabufBuffer::from_planes(rune_planes, size, fourcc).map_err(|e| {
        unsafe {
            ffi::glDeleteFramebuffers(1, &fbo);
            ffi::glDeleteTextures(1, &texture);
            (ctx.procs.destroy_image_khr)(ctx.handles.dpy, egl_image);
            ffi::gbm_bo_destroy(bo);
        }
        format!("DmabufBuffer::from_planes: {e}")
    })?;

    Ok((
        Slot {
            bo,
            egl_image,
            texture,
            fbo,
            buffer: Arc::new(buffer),
            internal_format,
        },
        modifier,
    ))
}

fn destroy_slot(ctx: &EglGbmContext, slot: Slot) {
    unsafe {
        ffi::glDeleteFramebuffers(1, &slot.fbo);
        ffi::glDeleteTextures(1, &slot.texture);
        (ctx.procs.destroy_image_khr)(ctx.handles.dpy, slot.egl_image);
        ffi::gbm_bo_destroy(slot.bo);
    }
    drop(slot.buffer);
}

fn create_gl_context(dpy: ffi::EGLDisplay) -> Result<ffi::EGLContext, String> {
    if unsafe { ffi::eglBindAPI(ffi::EGL_OPENGL_API) } == ffi::EGL_TRUE {
        let cfg_attribs = [
            ffi::EGL_RED_SIZE,
            8,
            ffi::EGL_GREEN_SIZE,
            8,
            ffi::EGL_BLUE_SIZE,
            8,
            ffi::EGL_ALPHA_SIZE,
            8,
            ffi::EGL_RENDERABLE_TYPE,
            ffi::EGL_OPENGL_BIT,
            ffi::EGL_NONE,
        ];
        let mut cfg: ffi::EGLConfig = std::ptr::null_mut();
        let mut n = 0;
        let _ = unsafe { ffi::eglChooseConfig(dpy, cfg_attribs.as_ptr(), &mut cfg, 1, &mut n) };
        let config = if n > 0 { cfg } else { std::ptr::null_mut() };
        let ctx_attribs = [
            ffi::EGL_CONTEXT_MAJOR_VERSION,
            3,
            ffi::EGL_CONTEXT_MINOR_VERSION,
            3,
            ffi::EGL_CONTEXT_OPENGL_PROFILE_MASK,
            ffi::EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
            ffi::EGL_NONE,
        ];
        let ctx = unsafe {
            ffi::eglCreateContext(dpy, config, ffi::EGL_NO_CONTEXT, ctx_attribs.as_ptr())
        };
        if ctx != ffi::EGL_NO_CONTEXT {
            return Ok(ctx);
        }
    }

    if unsafe { ffi::eglBindAPI(ffi::EGL_OPENGL_ES_API) } == ffi::EGL_TRUE {
        let cfg_attribs = [
            ffi::EGL_RED_SIZE,
            8,
            ffi::EGL_GREEN_SIZE,
            8,
            ffi::EGL_BLUE_SIZE,
            8,
            ffi::EGL_ALPHA_SIZE,
            8,
            ffi::EGL_RENDERABLE_TYPE,
            ffi::EGL_OPENGL_ES2_BIT,
            ffi::EGL_NONE,
        ];
        let mut cfg: ffi::EGLConfig = std::ptr::null_mut();
        let mut n = 0;
        let _ = unsafe { ffi::eglChooseConfig(dpy, cfg_attribs.as_ptr(), &mut cfg, 1, &mut n) };
        let config = if n > 0 { cfg } else { std::ptr::null_mut() };
        let ctx_attribs = [ffi::EGL_CONTEXT_MAJOR_VERSION, 3, ffi::EGL_NONE];
        let ctx = unsafe {
            ffi::eglCreateContext(dpy, config, ffi::EGL_NO_CONTEXT, ctx_attribs.as_ptr())
        };
        if ctx != ffi::EGL_NO_CONTEXT {
            return Ok(ctx);
        }
    }
    Err("eglCreateContext failed".into())
}

fn load_proc(name: &str) -> Option<*mut c_void> {
    let cname = CString::new(name).ok()?;
    let ptr = unsafe { ffi::eglGetProcAddress(cname.as_ptr()) };
    if ptr.is_null() { None } else { Some(ptr) }
}

pub unsafe extern "C" fn mpv_get_proc_address(
    _ctx: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    unsafe { ffi::eglGetProcAddress(name) }
}
