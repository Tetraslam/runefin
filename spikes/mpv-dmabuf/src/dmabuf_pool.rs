use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::fs::OpenOptions;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Condvar, Mutex};

use rune::native_surface::linux::{
    DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    DmabufBuffer, DmabufPlane,
};

use crate::ffi;

pub const SLOT_COUNT: usize = 3;

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct PoolInfo {
    pub render_node: String,
    pub egl_vendor: String,
    pub gl_renderer: String,
    pub gl_version: String,
    pub fourcc: u32,
    pub fourcc_name: &'static str,
    pub modifier: u64,
    pub internal_format: c_int,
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
    fn new() -> Self {
        Self {
            in_use: Mutex::new([false; SLOT_COUNT]),
            cv: Condvar::new(),
        }
    }

    pub fn acquire(self: &Arc<Self>) -> Option<SlotLease> {
        let mut guard = self.in_use.lock().ok()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
        loop {
            if let Some(idx) = guard.iter().position(|used| !*used) {
                guard[idx] = true;
                return Some(SlotLease {
                    tracker: self.clone(),
                    slot_idx: idx,
                });
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return None;
            }
            let (g, res) = self.cv.wait_timeout(guard, deadline - now).ok()?;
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
        if let Ok(mut guard) = self.in_use.lock() {
            if idx < SLOT_COUNT {
                guard[idx] = false;
                self.cv.notify_all();
            }
        }
    }
}

pub struct EglProcs {
    pub create_image_khr: ffi::PFNEGLCREATEIMAGEKHRPROC,
    pub destroy_image_khr: ffi::PFNEGLDESTROYIMAGEKHRPROC,
    pub query_dmabuf_modifiers_ext: Option<ffi::PFNEGLQUERYDMABUFMODIFIERSEXTPROC>,
    pub create_sync_khr: Option<ffi::PFNEGLCREATESYNCKHRPROC>,
    pub destroy_sync_khr: Option<ffi::PFNEGLDESTROYSYNCKHRPROC>,
    pub dup_native_fence_fd: Option<ffi::PFNEGLDUPNATIVEFENCEFDANDROIDPROC>,
    pub image_target_texture_2d: ffi::PFNGLEGLIMAGETARGETTEXTURE2DOESPROC,
}

pub struct EglGbmContext {
    drm_file: std::fs::File,
    gbm: *mut ffi::gbm_device,
    dpy: ffi::EGLDisplay,
    ctx: ffi::EGLContext,
    procs: EglProcs,
    pub render_node: String,
    pub egl_vendor: String,
    pub gl_renderer: String,
    pub gl_version: String,
    pub native_fence_supported: bool,
}

impl EglGbmContext {
    pub fn new(render_node: &str) -> Result<Self, String> {
        let drm_file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(render_node)
            .map_err(|e| format!("open {render_node}: {e}"))?;

        let gbm = unsafe { ffi::gbm_create_device(drm_file.as_raw_fd()) };
        if gbm.is_null() {
            return Err(format!("gbm_create_device failed on {render_node}"));
        }

        let dpy = unsafe {
            ffi::eglGetPlatformDisplay(ffi::EGL_PLATFORM_GBM_KHR, gbm.cast(), std::ptr::null())
        };
        if dpy == ffi::EGL_NO_DISPLAY {
            unsafe { ffi::gbm_device_destroy(gbm) };
            return Err(format!("eglGetPlatformDisplay(GBM) failed: 0x{:x}", unsafe {
                ffi::eglGetError()
            }));
        }

        let mut major = 0;
        let mut minor = 0;
        if unsafe { ffi::eglInitialize(dpy, &mut major, &mut minor) } == ffi::EGL_FALSE {
            unsafe { ffi::gbm_device_destroy(gbm) };
            return Err(format!("eglInitialize failed: 0x{:x}", unsafe {
                ffi::eglGetError()
            }));
        }

        let exts = unsafe {
            let p = ffi::eglQueryString(dpy, ffi::EGL_EXTENSIONS);
            if p.is_null() {
                String::new()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        let egl_vendor = unsafe {
            let p = ffi::eglQueryString(dpy, ffi::EGL_VENDOR);
            if p.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };

        // Try desktop OpenGL 3.3 Core first (best for libmpv); fallback to GLES 3.0.
        let ctx = create_gl_context(dpy)?;
        if unsafe {
            ffi::eglMakeCurrent(dpy, ffi::EGL_NO_SURFACE, ffi::EGL_NO_SURFACE, ctx)
        } == ffi::EGL_FALSE
        {
            unsafe {
                ffi::eglDestroyContext(dpy, ctx);
                ffi::eglTerminate(dpy);
                ffi::gbm_device_destroy(gbm);
            }
            return Err(format!("eglMakeCurrent(surfaceless) failed: 0x{:x}", unsafe {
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
        let gl_version = unsafe {
            let p = ffi::glGetString(ffi::GL_VERSION);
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
        let query_dmabuf_modifiers_ext = load_proc("eglQueryDmaBufModifiersEXT")
            .map(|p| unsafe { std::mem::transmute(p) });

        let has_native_fence_ext = exts.split_whitespace().any(|e| e == "EGL_ANDROID_native_fence_sync");
        let create_sync_khr = if has_native_fence_ext {
            load_proc("eglCreateSyncKHR").map(|p| unsafe { std::mem::transmute(p) })
        } else {
            None
        };
        let destroy_sync_khr = if has_native_fence_ext {
            load_proc("eglDestroySyncKHR").map(|p| unsafe { std::mem::transmute(p) })
        } else {
            None
        };
        let dup_native_fence_fd = if has_native_fence_ext {
            load_proc("eglDupNativeFenceFDANDROID").map(|p| unsafe { std::mem::transmute(p) })
        } else {
            None
        };
        let native_fence_supported = create_sync_khr.is_some()
            && destroy_sync_khr.is_some()
            && dup_native_fence_fd.is_some();

        Ok(Self {
            drm_file,
            gbm,
            dpy,
            ctx,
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
            egl_vendor,
            gl_renderer,
            gl_version,
            native_fence_supported,
        })
    }

    pub fn drm_fd(&self) -> RawFd {
        self.drm_file.as_raw_fd()
    }

    pub fn export_fence(&self) -> Option<OwnedFd> {
        if let (Some(create_sync), Some(destroy_sync), Some(dup_fd)) = (
            self.procs.create_sync_khr,
            self.procs.destroy_sync_khr,
            self.procs.dup_native_fence_fd,
        ) {
            unsafe {
                // Flush pending FBO draws before creating the native fence so Mesa Gallium
                // resolves aux/CCS state cleanly before dri_create_fence_fd().
                ffi::glFlush();
                let attribs = [ffi::EGL_NONE];
                let sync = create_sync(self.dpy, ffi::EGL_SYNC_NATIVE_FENCE_ANDROID, attribs.as_ptr());
                if sync != ffi::EGL_NO_SYNC_KHR {
                    ffi::glFlush();
                    let fd = dup_fd(self.dpy, sync);
                    destroy_sync(self.dpy, sync);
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
                self.dpy,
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
                self.dpy,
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
        for i in 0..(count as usize) {
            // Only keep modifiers usable with GL_TEXTURE_2D (color-renderable FBO), not external-only.
            if ext_only[i] == ffi::EGL_FALSE && mods[i] != DRM_FORMAT_MOD_INVALID {
                set.insert(mods[i]);
            }
        }
        Some(set)
    }
}

impl Drop for EglGbmContext {
    fn drop(&mut self) {
        unsafe {
            ffi::eglMakeCurrent(
                self.dpy,
                ffi::EGL_NO_SURFACE,
                ffi::EGL_NO_SURFACE,
                ffi::EGL_NO_CONTEXT,
            );
            ffi::eglDestroyContext(self.dpy, self.ctx);
            ffi::eglTerminate(self.dpy);
            ffi::gbm_device_destroy(self.gbm);
        }
    }
}

pub struct DmabufPool {
    pub slots: Vec<Slot>,
    pub tracker: Arc<SlotTracker>,
    pub info: PoolInfo,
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
                let intersected: Vec<u64> = mods.iter().copied().filter(|m| egl_mods.contains(m)).collect();
                if !intersected.is_empty() {
                    mods = intersected;
                }
            }
            // Prefer tiled/native modifiers first, keeping LINEAR as fallback at the end.
            mods.sort_by_key(|&m| if m == DRM_FORMAT_MOD_LINEAR { 1 } else { 0 });

            match Self::allocate_slots(ctx, size, fourcc, fourcc_name, internal_format, &mods) {
                Ok(pool) => return Ok(pool),
                Err(e) => {
                    last_err = format!("{fourcc_name}: {e}");
                }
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

        let info = PoolInfo {
            render_node: ctx.render_node.clone(),
            egl_vendor: ctx.egl_vendor.clone(),
            gl_renderer: ctx.gl_renderer.clone(),
            gl_version: ctx.gl_version.clone(),
            fourcc,
            fourcc_name,
            modifier: actual_modifier,
            internal_format,
            size,
            native_fence: ctx.native_fence_supported,
        };

        Ok(Self {
            slots,
            tracker: Arc::new(SlotTracker::new()),
            info,
        })
    }

    pub fn destroy(self, ctx: &EglGbmContext) {
        for s in self.slots {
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
            ctx.gbm,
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
                ctx.gbm,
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

    const PLANE_KEYS: [(ffi::EGLint, ffi::EGLint, ffi::EGLint, ffi::EGLint, ffi::EGLint); 4] = [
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
            ctx.dpy,
            ffi::EGL_NO_CONTEXT,
            ffi::EGL_LINUX_DMA_BUF_EXT,
            std::ptr::null_mut(),
            attribs.as_ptr(),
        )
    };
    // EGL duplicates the fds internally on eglCreateImageKHR; drop our temporary copies now.
    drop(egl_fds);

    if egl_image == ffi::EGL_NO_IMAGE_KHR {
        unsafe { ffi::gbm_bo_destroy(bo) };
        return Err(format!(
            "eglCreateImageKHR(DMA_BUF) failed: 0x{:x} (modifier=0x{:x})",
            unsafe { ffi::eglGetError() },
            modifier
        ));
    }

    let mut texture: c_uint = 0;
    let mut fbo: c_uint = 0;
    unsafe {
        ffi::glGenTextures(1, &mut texture);
        ffi::glBindTexture(ffi::GL_TEXTURE_2D, texture);
        ffi::glTexParameteri(ffi::GL_TEXTURE_2D, ffi::GL_TEXTURE_MIN_FILTER, ffi::GL_LINEAR);
        ffi::glTexParameteri(ffi::GL_TEXTURE_2D, ffi::GL_TEXTURE_MAG_FILTER, ffi::GL_LINEAR);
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
            (ctx.procs.destroy_image_khr)(ctx.dpy, egl_image);
            ffi::gbm_bo_destroy(bo);
            return Err(format!("FBO incomplete: 0x{status:x} (modifier=0x{modifier:x})"));
        }
    }

    let buffer = DmabufBuffer::from_planes(rune_planes, size, fourcc).map_err(|e| {
        unsafe {
            ffi::glDeleteFramebuffers(1, &fbo);
            ffi::glDeleteTextures(1, &texture);
            (ctx.procs.destroy_image_khr)(ctx.dpy, egl_image);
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
        (ctx.procs.destroy_image_khr)(ctx.dpy, slot.egl_image);
        ffi::gbm_bo_destroy(slot.bo);
    }
    drop(slot.buffer);
}

fn create_gl_context(dpy: ffi::EGLDisplay) -> Result<ffi::EGLContext, String> {
    // Prefer desktop OpenGL 3.3 Core.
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

    // Fallback to OpenGL ES 3.0.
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

    Err(format!("eglCreateContext failed: 0x{:x}", unsafe {
        ffi::eglGetError()
    }))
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

#[allow(dead_code)]
pub fn format_fourcc(fourcc: u32) -> String {
    let bytes = fourcc.to_le_bytes();
    bytes
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

#[allow(dead_code)]
fn _assert_owned_fd_into_raw(fd: OwnedFd) -> RawFd {
    fd.into_raw_fd()
}
