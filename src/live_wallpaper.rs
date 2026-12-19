use eframe::egui::ColorImage;

pub struct LiveFramePacket {
    pub image: ColorImage,
    pub video_size: [u32; 2],
    pub accent: Option<[u8; 3]>,
    pub seq: u64,
}

#[derive(Clone, Default)]
pub struct LiveStatus {
    pub video_size: Option<[u32; 2]>,
    pub error: Option<String>,
}

pub struct LiveTranscodeHandle {
    pub progress_bits: std::sync::Arc<std::sync::atomic::AtomicU32>,
    pub cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub rx: std::sync::mpsc::Receiver<Result<std::path::PathBuf, String>>,
    pub source_path: std::path::PathBuf,
    pub dest_path: std::path::PathBuf,
}

impl LiveTranscodeHandle {
    pub fn fraction(&self) -> f32 {
        f32::from_bits(self.progress_bits.load(std::sync::atomic::Ordering::Relaxed))
            .clamp(0.0, 1.0)
    }

    pub fn request_cancel(&self) {
        self.cancel_flag
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn is_above_1080p(w: u32, h: u32) -> bool {
    w.max(h) > 1920 || w.min(h) > 1080
}

pub fn fit_dims_1080p(nw: u32, nh: u32) -> (u32, u32) {
    let (max_w, max_h) = if nw >= nh {
        (1920u32, 1080u32)
    } else {
        (1080u32, 1920u32)
    };
    if nw <= max_w && nh <= max_h {
        return ((nw.max(2)) & !1, (nh.max(2)) & !1);
    }
    let scale = (max_w as f64 / nw as f64).min(max_h as f64 / nh as f64);
    let tw = (((nw as f64 * scale).round() as u32).clamp(2, max_w)) & !1;
    let th = (((nh as f64 * scale).round() as u32).clamp(2, max_h)) & !1;
    (tw.max(2), th.max(2))
}

pub fn parse_correlative_wallpaper_index(stem: &str) -> Option<u32> {
    let low = stem.trim().to_ascii_lowercase();
    let rest = low.strip_prefix("live wallpaper ")?;
    rest.trim().parse::<u32>().ok().filter(|n| *n > 0)
}

pub fn next_live_wallpaper_path(dir: &std::path::Path, ext: &str) -> std::path::PathBuf {
    let _ = std::fs::create_dir_all(dir);
    let clean_ext = ext.trim().trim_start_matches('.');
    let clean_ext = if clean_ext.is_empty() { "mp4" } else { clean_ext };

    let mut max_idx = 0u32;
    let mut used_indices = std::collections::HashSet::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if let Some(n) = parse_correlative_wallpaper_index(stem) {
                        max_idx = max_idx.max(n);
                        used_indices.insert(n);
                    }
                }
            }
        }
    }

    let mut next_idx = max_idx.saturating_add(1).max(1);
    while used_indices.contains(&next_idx)
        || dir
            .join(format!("Live Wallpaper {next_idx}.{clean_ext}"))
            .exists()
    {
        next_idx = next_idx.saturating_add(1);
    }
    dir.join(format!("Live Wallpaper {next_idx}.{clean_ext}"))
}

pub fn import_to_live_wallpapers_dir(
    dir: &std::path::Path,
    src: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    if !src.is_file() {
        return Err("Video file not found on disk.".to_string());
    }
    let _ = std::fs::create_dir_all(dir);
    let already_numbered = src
        .parent()
        .is_some_and(|p| p == dir)
        && src
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(parse_correlative_wallpaper_index)
            .is_some();
    if already_numbered {
        return Ok(src.to_path_buf());
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("mp4");
    let dest = next_live_wallpaper_path(dir, ext);
    if src.parent().is_some_and(|p| p == dir) {
        std::fs::rename(src, &dest).map_err(|e| format!("Could not rename file: {e}"))?;
    } else {
        std::fs::copy(src, &dest).map_err(|e| format!("Could not copy file: {e}"))?;
    }
    Ok(dest)
}

#[cfg(windows)]
mod engine_impl {
    use super::{LiveFramePacket, LiveStatus};
    use crate::accent::extract_accent_from_color32;
    use eframe::egui::{self, Color32, ColorImage};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle, Thread};
    use std::time::{Duration, Instant};
    use windows::core::{Interface, HSTRING};
    use windows::Foundation::{
        AsyncActionProgressHandler, AsyncActionWithProgressCompletedHandler,
        EventRegistrationToken, IAsyncInfo, TypedEventHandler, Uri,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DSurface;
    use windows::Media::Core::MediaSource;
    use windows::Media::MediaProperties::{MediaEncodingProfile, VideoEncodingQuality};
    use windows::Media::Playback::{IMediaPlaybackSource, MediaPlayer};
    use windows::Media::Transcoding::MediaTranscoder;
    use windows::Storage::{CreationCollisionOption, IStorageFile, StorageFile, StorageFolder};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_SDK_VERSION,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::IDXGISurface;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11SurfaceFromDXGISurface;

    enum LiveCmd {
        Config {
            enabled: bool,
            path: String,
            fps_limit: u8,
            volume: u8,
            muted: bool,
            paused: bool,
        },
        Shutdown,
    }

    pub struct LiveWallpaperEngine {
        tx: Sender<LiveCmd>,
        worker_thread: Thread,
        join: Option<JoinHandle<()>>,
        latest_frame: Arc<Mutex<Option<LiveFramePacket>>>,
        status: Arc<Mutex<LiveStatus>>,
        last_enabled: bool,
        last_path: String,
        last_fps: u8,
        last_volume: u8,
        last_muted: bool,
        last_paused: bool,
    }

    impl LiveWallpaperEngine {
        pub fn new(ctx: egui::Context) -> Self {
            let (tx, rx) = mpsc::channel();
            let latest_frame = Arc::new(Mutex::new(None));
            let status = Arc::new(Mutex::new(LiveStatus::default()));
            let frame_slot = Arc::clone(&latest_frame);
            let status_slot = Arc::clone(&status);

            let join = thread::spawn(move || {
                worker_loop(ctx, rx, frame_slot, status_slot);
            });
            let worker_thread = join.thread().clone();

            Self {
                tx,
                worker_thread,
                join: Some(join),
                latest_frame,
                status,
                last_enabled: false,
                last_path: String::new(),
                last_fps: 30,
                last_volume: 25,
                last_muted: false,
                last_paused: false,
            }
        }

        pub fn sync(
            &mut self,
            enabled: bool,
            path: &str,
            fps_limit: u8,
            volume: u8,
            muted: bool,
            paused: bool,
        ) {
            let fps_clamped = fps_limit.clamp(30, 60);
            let vol_clamped = volume.min(100);
            if enabled == self.last_enabled
                && path == self.last_path
                && fps_clamped == self.last_fps
                && vol_clamped == self.last_volume
                && muted == self.last_muted
                && paused == self.last_paused
            {
                return;
            }
            self.last_enabled = enabled;
            self.last_path = path.to_string();
            self.last_fps = fps_clamped;
            self.last_volume = vol_clamped;
            self.last_muted = muted;
            self.last_paused = paused;

            let _ = self.tx.send(LiveCmd::Config {
                enabled,
                path: path.to_string(),
                fps_limit: fps_clamped,
                volume: vol_clamped,
                muted,
                paused,
            });
            self.worker_thread.unpark();
        }

        pub fn take_latest_frame(&self, after_seq: u64) -> Option<LiveFramePacket> {
            let mut guard = self.latest_frame.lock().ok()?;
            let cur = guard.as_ref()?;
            if cur.seq > after_seq {
                guard.take()
            } else {
                None
            }
        }

        pub fn status(&self) -> LiveStatus {
            self.status
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }
    }

    impl Drop for LiveWallpaperEngine {
        fn drop(&mut self) {
            let _ = self.tx.send(LiveCmd::Shutdown);
            self.worker_thread.unpark();
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    struct SurfacePair {
        src_width: u32,
        src_height: u32,
        width: u32,
        height: u32,
        gpu_tex: ID3D11Texture2D,
        staging_ring: [ID3D11Texture2D; 2],
        d3d_surface: IDirect3DSurface,
        write_idx: usize,
        has_pending: bool,
    }

    struct ActivePlayer {
        player: MediaPlayer,
        token: EventRegistrationToken,
        ready: Arc<AtomicBool>,
        surfaces: Option<SurfacePair>,
        native_fps: Option<f64>,
    }

    impl ActivePlayer {
        fn close(self) {
            let _ = self.player.Pause();
            let _ = self.player.RemoveVideoFrameAvailable(self.token);
            let _ = self.player.Close();
        }
    }

    fn create_d3d11_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let video_flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let base_flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let mut res = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                video_flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if res.is_err() {
            device = None;
            context = None;
            res = unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    None,
                    base_flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
        }
        if res.is_err() {
            device = None;
            context = None;
            res = unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    base_flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
        }
        res?;
        let dev = device.ok_or_else(windows::core::Error::from_win32)?;
        let ctx = context.ok_or_else(windows::core::Error::from_win32)?;
        if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        Ok((dev, ctx))
    }

    fn allocate_surfaces(
        device: &ID3D11Device,
        src_width: u32,
        src_height: u32,
        width: u32,
        height: u32,
    ) -> windows::core::Result<SurfacePair> {
        let gpu_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let stg_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };

        let mut gpu_tex = None;
        let mut stg0 = None;
        let mut stg1 = None;
        unsafe {
            device.CreateTexture2D(&gpu_desc, None, Some(&mut gpu_tex))?;
            device.CreateTexture2D(&stg_desc, None, Some(&mut stg0))?;
            device.CreateTexture2D(&stg_desc, None, Some(&mut stg1))?;
        }
        let gpu_tex = gpu_tex.ok_or_else(windows::core::Error::from_win32)?;
        let stg0 = stg0.ok_or_else(windows::core::Error::from_win32)?;
        let stg1 = stg1.ok_or_else(windows::core::Error::from_win32)?;
        let dxgi_surface: IDXGISurface = gpu_tex.cast()?;
        let d3d_surface: IDirect3DSurface =
            unsafe { CreateDirect3D11SurfaceFromDXGISurface(&dxgi_surface)? }.cast()?;

        Ok(SurfacePair {
            src_width,
            src_height,
            width,
            height,
            gpu_tex,
            staging_ring: [stg0, stg1],
            d3d_surface,
            write_idx: 0,
            has_pending: false,
        })
    }

    fn fit_target_dims_for_monitor(nw: u32, nh: u32, mon_w: u32, mon_h: u32) -> (u32, u32) {
        // Match active monitor pixel resolution (capped at 4K UHD) so frames keep
        // exact 1:1 native sharpness without allocating 33 MB 4K buffers on 1080p/1440p displays.
        let cap_w = mon_w.clamp(1280, 3840);
        let cap_h = mon_h.clamp(720, 2160);
        let (max_w, max_h) = if nw >= nh {
            (cap_w.max(cap_h), cap_w.min(cap_h))
        } else {
            (cap_w.min(cap_h), cap_w.max(cap_h))
        };
        if nw <= max_w && nh <= max_h {
            return ((nw.max(2)) & !1, (nh.max(2)) & !1);
        }
        let scale = (max_w as f64 / nw as f64).min(max_h as f64 / nh as f64);
        let tw = (((nw as f64 * scale).round() as u32).clamp(2, max_w)) & !1;
        let th = (((nh as f64 * scale).round() as u32).clamp(2, max_h)) & !1;
        (tw.max(2), th.max(2))
    }

    fn read_mapped_frame(
        d3d_ctx: &ID3D11DeviceContext,
        staging: &ID3D11Texture2D,
        width: u32,
        height: u32,
        map_flags: u32,
        last_accent_sample: &mut Instant,
    ) -> Option<(ColorImage, Option<[u8; 3]>)> {
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if d3d_ctx
                .Map(staging, 0, D3D11_MAP_READ, map_flags, Some(&mut mapped))
                .is_err()
            {
                return None;
            }
            let w = width as usize;
            let h = height as usize;
            let pitch = mapped.RowPitch as usize;
            let mut out = None;
            if !mapped.pData.is_null() && pitch >= w * 4 {
                let src_bytes = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h);
                let mut pixels = vec![Color32::TRANSPARENT; w * h];
                for (dst_row, src_row) in pixels
                    .chunks_exact_mut(w)
                    .zip(src_bytes.chunks_exact(pitch))
                {
                    for (dst, px) in dst_row.iter_mut().zip(src_row.chunks_exact(4)) {
                        *dst = Color32::from_rgba_premultiplied(px[2], px[1], px[0], 255);
                    }
                }
                let accent = if last_accent_sample.elapsed() >= Duration::from_secs(5) {
                    *last_accent_sample = Instant::now();
                    extract_accent_from_color32(&pixels, width, height)
                } else {
                    None
                };
                out = Some((
                    ColorImage {
                        size: [w, h],
                        pixels,
                    },
                    accent,
                ));
            }
            d3d_ctx.Unmap(staging, 0);
            out
        }
    }

    fn open_media_source(path_str: &str) -> Result<IMediaPlaybackSource, String> {
        let cleaned = path_str.trim().trim_matches('"').replace('/', "\\");
        let cleaned_no_unc = cleaned.strip_prefix(r"\\?\").unwrap_or(&cleaned);
        if !Path::new(cleaned_no_unc).is_file() {
            return Err("Video file not found on disk.".to_string());
        }

        if let Ok(op) = StorageFile::GetFileFromPathAsync(&HSTRING::from(cleaned_no_unc)) {
            if let Ok(file) = op.get() {
                if let Ok(storage_file) = file.cast::<IStorageFile>() {
                    if let Ok(src) = MediaSource::CreateFromStorageFile(&storage_file) {
                        if let Ok(pb_src) = src.cast::<IMediaPlaybackSource>() {
                            return Ok(pb_src);
                        }
                    }
                }
            }
        }

        let encoded_uri = cleaned_no_unc
            .replace('\\', "/")
            .replace('%', "%25")
            .replace(' ', "%20")
            .replace('#', "%23");
        let uri_str = format!("file:///{encoded_uri}");
        let uri = Uri::CreateUri(&HSTRING::from(uri_str))
            .map_err(|e| format!("Invalid video path URI: {e}"))?;
        let src = MediaSource::CreateFromUri(&uri)
            .map_err(|e| format!("Could not open video source: {e}"))?;
        src.cast::<IMediaPlaybackSource>()
            .map_err(|e| format!("Unsupported media source: {e}"))
    }

    fn start_player(
        path: &str,
        volume: u8,
        muted: bool,
        paused: bool,
        worker_thread: &Thread,
    ) -> Result<ActivePlayer, String> {
        let source = open_media_source(path)?;
        let player =
            MediaPlayer::new().map_err(|e| format!("MediaPlayer init error: {e}"))?;
        if let Ok(cm) = player.CommandManager() {
            let _ = cm.SetIsEnabled(false);
        }
        player
            .SetIsVideoFrameServerEnabled(true)
            .map_err(|e| format!("Frame server unsupported: {e}"))?;
        let _ = player.SetIsLoopingEnabled(true);
        let _ = player.SetVolume((f64::from(volume) / 100.0).clamp(0.0, 1.0));
        let _ = player.SetIsMuted(muted);

        let ready = Arc::new(AtomicBool::new(false));
        let ready_cb = Arc::clone(&ready);
        let thread_cb = worker_thread.clone();
        let token = player
            .VideoFrameAvailable(&TypedEventHandler::new(
                move |_sender, _args| {
                    ready_cb.store(true, Ordering::Release);
                    thread_cb.unpark();
                    Ok(())
                },
            ))
            .map_err(|e| format!("VideoFrameAvailable registration failed: {e}"))?;

        player
            .SetSource(&source)
            .map_err(|e| format!("SetSource failed: {e}"))?;

        if !paused {
            let _ = player.Play();
        }

        let cleaned = path.trim().trim_matches('"').replace('/', "\\");
        let cleaned_no_unc = cleaned.strip_prefix(r"\\?\").unwrap_or(&cleaned);
        let native_fps = probe_video_native_fps(Path::new(cleaned_no_unc));

        Ok(ActivePlayer {
            player,
            token,
            ready,
            surfaces: None,
            native_fps,
        })
    }

    fn worker_loop(
        ctx: egui::Context,
        rx: Receiver<LiveCmd>,
        latest_frame: Arc<Mutex<Option<LiveFramePacket>>>,
        status: Arc<Mutex<LiveStatus>>,
    ) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }

        let d3d = create_d3d11_device().ok();
        let this_thread = thread::current();

        let mut enabled = false;
        let mut path = String::new();
        let mut fps_limit = 30u8;
        let mut volume = 25u8;
        let mut muted = false;
        let mut paused = false;

        let mut active: Option<ActivePlayer> = None;
        let mut seq = 0u64;
        let mut last_captured_pos: Option<i64> = None;
        let mut alt_tab_halted = false;
        let mut last_frame_copy = Instant::now() - Duration::from_secs(5);
        let mut last_accent_sample = Instant::now() - Duration::from_secs(5);

        loop {
            let mut need_reload = false;
            let mut volume_dirty = false;
            let mut pause_dirty = false;

            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    LiveCmd::Shutdown => {
                        if let Some(p) = active.take() {
                            p.close();
                        }
                        return;
                    }
                    LiveCmd::Config {
                        enabled: e,
                        path: p,
                        fps_limit: f,
                        volume: v,
                        muted: m,
                        paused: pa,
                    } => {
                        if e != enabled || p != path {
                            need_reload = true;
                        }
                        if v != volume || m != muted {
                            volume_dirty = true;
                        }
                        if pa != paused {
                            pause_dirty = true;
                        }
                        enabled = e;
                        path = p;
                        fps_limit = f.clamp(10, 60);
                        volume = v.min(100);
                        muted = m;
                        paused = pa;
                    }
                }
            }

            if !enabled || path.trim().is_empty() {
                if let Some(p) = active.take() {
                    p.close();
                    if let Ok(mut g) = latest_frame.lock() {
                        *g = None;
                    }
                    if let Ok(mut st) = status.lock() {
                        *st = LiveStatus::default();
                    }
                    ctx.request_repaint();
                }
                match rx.recv() {
                    Ok(cmd) => match cmd {
                        LiveCmd::Shutdown => return,
                        LiveCmd::Config {
                            enabled: e,
                            path: p,
                            fps_limit: f,
                            volume: v,
                            muted: m,
                            paused: pa,
                        } => {
                            enabled = e;
                            path = p;
                            fps_limit = f.clamp(10, 60);
                            volume = v.min(100);
                            muted = m;
                            paused = pa;
                        }
                    },
                    Err(_) => return,
                }
                continue;
            }

            if need_reload || active.is_none() {
                alt_tab_halted = false;
                last_captured_pos = None;
                last_accent_sample = Instant::now() - Duration::from_secs(5);
                if let Some(p) = active.take() {
                    p.close();
                }
                if let Ok(mut g) = latest_frame.lock() {
                    *g = None;
                }
                match start_player(&path, volume, muted, paused, &this_thread) {
                    Ok(p) => {
                        active = Some(p);
                        if let Ok(mut st) = status.lock() {
                            st.error = None;
                            st.video_size = None;
                        }
                    }
                    Err(err) => {
                        if let Ok(mut st) = status.lock() {
                            st.error = Some(err);
                            st.video_size = None;
                        }
                        ctx.request_repaint();
                        thread::park_timeout(Duration::from_millis(500));
                        continue;
                    }
                }
            }

            if let Some(act) = &mut active {
                if volume_dirty {
                    let _ = act
                        .player
                        .SetVolume((f64::from(volume) / 100.0).clamp(0.0, 1.0));
                    let _ = act.player.SetIsMuted(muted);
                }
                if pause_dirty {
                    if paused {
                        let _ = act.player.Pause();
                    } else {
                        let _ = act.player.Play();
                    }
                }

                if paused {
                    alt_tab_halted = false;
                    thread::park_timeout(Duration::from_millis(250));
                    continue;
                }
                if crate::windows_api::is_alt_tab_or_focus_churn() {
                    if !alt_tab_halted {
                        alt_tab_halted = true;
                        let _ = act.player.Pause();
                        if let Ok(mut g) = latest_frame.lock() {
                            *g = None;
                        }
                    }
                    thread::park_timeout(Duration::from_millis(50));
                    continue;
                } else if alt_tab_halted {
                    alt_tab_halted = false;
                    let _ = act.player.Play();
                    ctx.request_repaint();
                }

                let effective_fps = match act.native_fps {
                    Some(fps) if fps <= 31.0 => (fps.round() as u8).clamp(10, 30),
                    Some(fps) => (fps.round() as u8).clamp(10, 60),
                    None => fps_limit,
                }.min(fps_limit);
                let min_interval = Duration::from_secs_f64(1.0 / f64::from(effective_fps.clamp(10, 60)));
                let elapsed = last_frame_copy.elapsed();

                let has_unread = latest_frame.lock().ok().is_some_and(|g| g.is_some());
                let has_pending = act.surfaces.as_ref().is_some_and(|s| s.has_pending);
                let want_capture =
                    !has_unread && act.ready.load(Ordering::Acquire) && elapsed >= min_interval;

                if !has_unread && (has_pending || want_capture) {
                    if let Some((dev, d3d_ctx)) = &d3d {
                        if let Ok(session) = act.player.PlaybackSession() {
                            let nw = session.NaturalVideoWidth().unwrap_or(0);
                            let nh = session.NaturalVideoHeight().unwrap_or(0);
                            if nw > 0 && nh > 0 {
                                let needs_alloc = act
                                    .surfaces
                                    .as_ref()
                                    .map_or(true, |s| s.src_width != nw || s.src_height != nh);
                                if needs_alloc {
                                    let [mon_w, mon_h] =
                                        crate::windows_api::primary_monitor_pixel_size();
                                    let (tw, th) =
                                        fit_target_dims_for_monitor(nw, nh, mon_w, mon_h);
                                    act.surfaces = allocate_surfaces(dev, nw, nh, tw, th).ok();
                                    last_captured_pos = None;
                                    if let Ok(mut st) = status.lock() {
                                        st.video_size = Some([nw, nh]);
                                        st.error = None;
                                    }
                                }

                                if let Some(surf) = &mut act.surfaces {
                                    let mut produced = None;
                                    let mut gpu_busy = false;

                                    if surf.has_pending {
                                        let read_idx = 1 - surf.write_idx;
                                        if let Some(frame) = read_mapped_frame(
                                            d3d_ctx,
                                            &surf.staging_ring[read_idx],
                                            surf.width,
                                            surf.height,
                                            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                                            &mut last_accent_sample,
                                        ) {
                                            surf.has_pending = false;
                                            produced = Some(frame);
                                        } else {
                                            gpu_busy = true;
                                        }
                                    }

                                    if want_capture && !gpu_busy {
                                        let pos_100ns = session.Position().ok().map(|t| t.Duration);
                                        let duplicate_frame = match (pos_100ns, last_captured_pos) {
                                            (Some(p), Some(prev)) => p > 0 && p == prev,
                                            _ => false,
                                        };
                                        act.ready.store(false, Ordering::Release);
                                        if !duplicate_frame
                                            && act
                                                .player
                                                .CopyFrameToVideoSurface(&surf.d3d_surface)
                                                .is_ok()
                                        {
                                            last_frame_copy = Instant::now();
                                            last_captured_pos = pos_100ns;
                                            let w_idx = surf.write_idx;
                                            unsafe {
                                                d3d_ctx.CopyResource(
                                                    &surf.staging_ring[w_idx],
                                                    &surf.gpu_tex,
                                                );
                                            }
                                            if seq == 0 && produced.is_none() {
                                                produced = read_mapped_frame(
                                                    d3d_ctx,
                                                    &surf.staging_ring[w_idx],
                                                    surf.width,
                                                    surf.height,
                                                    0,
                                                    &mut last_accent_sample,
                                                );
                                                surf.has_pending = false;
                                            } else {
                                                surf.write_idx = 1 - w_idx;
                                                surf.has_pending = true;
                                            }
                                        }
                                    }

                                    if let Some((ci, accent)) = produced {
                                        seq += 1;
                                        if let Ok(mut g) = latest_frame.lock() {
                                            *g = Some(LiveFramePacket {
                                                image: ci,
                                                video_size: [surf.src_width, surf.src_height],
                                                accent,
                                                seq,
                                            });
                                        }
                                        ctx.request_repaint();
                                    }
                                }
                            }
                        }
                    }
                }

                let wait_dur = if act.surfaces.as_ref().is_some_and(|s| s.has_pending) {
                    Duration::from_millis(6)
                } else if last_frame_copy.elapsed() >= min_interval {
                    Duration::from_millis(16)
                } else {
                    (min_interval - last_frame_copy.elapsed())
                        .clamp(Duration::from_millis(4), Duration::from_millis(100))
                };
                thread::park_timeout(wait_dur);
            }
        }
    }

    fn normalize_win_path(path: &Path) -> String {
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let s = abs.to_string_lossy().replace('/', "\\");
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else {
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
        }
    }

    pub fn probe_video_native_fps(path: &Path) -> Option<f64> {
        if !path.is_file() {
            return None;
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let win_path = normalize_win_path(path);
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(win_path))
            .ok()?
            .get()
            .ok()?;
        let ifile: IStorageFile = file.cast().ok()?;
        let prof = MediaEncodingProfile::CreateFromFileAsync(&ifile)
            .ok()?
            .get()
            .ok()?;
        let video = prof.Video().ok()?;
        let fr = video.FrameRate().ok()?;
        let num = fr.Numerator().ok()?;
        let den = fr.Denominator().ok()?;
        if num > 0 && den > 0 {
            Some(f64::from(num) / f64::from(den))
        } else {
            None
        }
    }

    pub fn probe_video_dimensions(path: &Path) -> Option<[u32; 2]> {
        if !path.is_file() {
            return None;
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let win_path = normalize_win_path(path);
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(win_path))
            .ok()?
            .get()
            .ok()?;
        let props = file.Properties().ok()?;
        let vprops = props.GetVideoPropertiesAsync().ok()?.get().ok()?;
        let w = vprops.Width().ok()?;
        let h = vprops.Height().ok()?;
        if w > 0 && h > 0 {
            Some([w, h])
        } else {
            None
        }
    }

    fn run_1080p30_transcode_sync(
        src: &Path,
        dest_dir: &Path,
        progress_bits: &Arc<AtomicU32>,
        cancel_flag: &Arc<AtomicBool>,
        ctx: &egui::Context,
    ) -> Result<PathBuf, String> {
        if !src.is_file() {
            return Err("Source video file not found.".to_string());
        }
        let _ = std::fs::create_dir_all(dest_dir);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }

        let (tw, th) = probe_video_dimensions(src)
            .map(|[nw, nh]| super::fit_dims_1080p(nw, nh))
            .unwrap_or((1920, 1080));

        let tmp_name = format!(".koko_converting_{}.mp4", std::process::id());
        let tmp_path = dest_dir.join(&tmp_name);
        let _ = std::fs::remove_file(&tmp_path);

        let src_file = StorageFile::GetFileFromPathAsync(&HSTRING::from(normalize_win_path(src)))
            .map_err(|e| format!("Failed to open source video: {e}"))?
            .get()
            .map_err(|e| format!("Failed to load source video: {e}"))?;
        let src_ifile: IStorageFile = src_file
            .cast()
            .map_err(|e| format!("Source stream cast failed: {e}"))?;

        let folder =
            StorageFolder::GetFolderFromPathAsync(&HSTRING::from(normalize_win_path(dest_dir)))
                .map_err(|e| format!("Failed to access output folder: {e}"))?
                .get()
                .map_err(|e| format!("Failed to open output folder: {e}"))?;
        let tmp_file = folder
            .CreateFileAsync(
                &HSTRING::from(tmp_name.as_str()),
                CreationCollisionOption::ReplaceExisting,
            )
            .map_err(|e| format!("Failed to create output file: {e}"))?
            .get()
            .map_err(|e| format!("Failed to initialize output file: {e}"))?;
        let dst_ifile: IStorageFile = tmp_file
            .cast()
            .map_err(|e| format!("Output file cast failed: {e}"))?;

        let profile = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD1080p)
            .map_err(|e| format!("Failed to build 1080p MP4 profile: {e}"))?;
        if let Ok(video) = profile.Video() {
            let _ = video.SetWidth(tw);
            let _ = video.SetHeight(th);
            if let Ok(fr) = video.FrameRate() {
                let _ = fr.SetNumerator(30);
                let _ = fr.SetDenominator(1);
            }
            let _ = video.SetBitrate(12_000_000);
        }

        let transcoder = MediaTranscoder::new()
            .map_err(|e| format!("Windows MediaTranscoder init failed: {e}"))?;
        let _ = transcoder.SetHardwareAccelerationEnabled(true);
        let _ = transcoder.SetAlwaysReencode(true);

        let prep = transcoder
            .PrepareFileTranscodeAsync(&src_ifile, &dst_ifile, &profile)
            .map_err(|e| format!("Prepare transcode failed: {e}"))?
            .get()
            .map_err(|e| format!("Prepare transcode error: {e}"))?;

        if !prep.CanTranscode().unwrap_or(false) {
            let reason = prep
                .FailureReason()
                .map(|r| format!("{r:?}"))
                .unwrap_or_else(|_| "Unsupported format or codec".to_string());
            drop(prep);
            drop(transcoder);
            drop(dst_ifile);
            drop(tmp_file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Cannot convert video ({reason})."));
        }

        let action = prep
            .TranscodeAsync()
            .map_err(|e| format!("Could not start conversion: {e}"))?;

        let pb_cb = Arc::clone(progress_bits);
        let ctx_cb = ctx.clone();
        let _ = action.SetProgress(&AsyncActionProgressHandler::new(move |_info, pct| {
            let frac = ((*pct) as f32 / 100.0).clamp(0.0, 1.0);
            pb_cb.store(frac.to_bits(), Ordering::Relaxed);
            ctx_cb.request_repaint();
            Ok(())
        }));

        let (done_tx, done_rx) = mpsc::channel::<()>();
        let ctx_done = ctx.clone();
        let _ = action.SetCompleted(&AsyncActionWithProgressCompletedHandler::new(
            move |_info, _st| {
                let _ = done_tx.send(());
                ctx_done.request_repaint();
                Ok(())
            },
        ));

        while done_rx.recv_timeout(Duration::from_millis(120)).is_err() {
            if cancel_flag.load(Ordering::Relaxed) {
                if let Ok(info) = action.cast::<IAsyncInfo>() {
                    let _ = info.Cancel();
                }
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
                drop(action);
                drop(prep);
                drop(transcoder);
                drop(dst_ifile);
                drop(tmp_file);
                let _ = std::fs::remove_file(&tmp_path);
                return Err("Conversion cancelled.".to_string());
            }
        }

        let res = action.GetResults();
        drop(action);
        drop(prep);
        drop(transcoder);
        drop(dst_ifile);
        drop(tmp_file);
        drop(src_ifile);
        drop(src_file);

        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Conversion failed: {e}"));
        }

        let final_dest = super::next_live_wallpaper_path(&dest_dir, "mp4");
        std::fs::rename(&tmp_path, &final_dest).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            format!("Could not finalize converted file: {e}")
        })?;
        progress_bits.store(1.0_f32.to_bits(), Ordering::Relaxed);
        Ok(final_dest)
    }

    pub fn start_1080p30_transcode(
        src: PathBuf,
        dest_dir: PathBuf,
        ctx: egui::Context,
    ) -> super::LiveTranscodeHandle {
        let dest_path = super::next_live_wallpaper_path(&dest_dir, "mp4");
        let progress_bits = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();

        let pb_thread = Arc::clone(&progress_bits);
        let cancel_thread = Arc::clone(&cancel_flag);
        let src_thread = src.clone();
        let dir_thread = dest_dir;
        let ctx_thread = ctx.clone();

        thread::spawn(move || {
            let res = run_1080p30_transcode_sync(
                &src_thread,
                &dir_thread,
                &pb_thread,
                &cancel_thread,
                &ctx_thread,
            );
            let _ = tx.send(res);
            ctx_thread.request_repaint();
        });

        super::LiveTranscodeHandle {
            progress_bits,
            cancel_flag,
            rx,
            source_path: src,
            dest_path,
        }
    }
}

#[cfg(not(windows))]
mod engine_impl {
    use super::{LiveFramePacket, LiveStatus};
    use eframe::egui;

    pub struct LiveWallpaperEngine;
    impl LiveWallpaperEngine {
        pub fn new(_ctx: egui::Context) -> Self {
            Self
        }
        pub fn sync(
            &mut self,
            _enabled: bool,
            _path: &str,
            _fps_limit: u8,
            _volume: u8,
            _muted: bool,
            _paused: bool,
        ) {
        }
        pub fn take_latest_frame(&self, _after_seq: u64) -> Option<LiveFramePacket> {
            None
        }
        pub fn status(&self) -> LiveStatus {
            LiveStatus::default()
        }
    }

    #[allow(dead_code)]
    pub fn probe_video_native_fps(_path: &std::path::Path) -> Option<f64> {
        None
    }

    pub fn probe_video_dimensions(_path: &std::path::Path) -> Option<[u32; 2]> {
        None
    }

    pub fn start_1080p30_transcode(
        src: std::path::PathBuf,
        dest_dir: std::path::PathBuf,
        _ctx: eframe::egui::Context,
    ) -> super::LiveTranscodeHandle {
        let dest_path = super::next_live_wallpaper_path(&dest_dir, "mp4");
        let progress_bits = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(Err("Video conversion requires Windows.".to_string()));
        super::LiveTranscodeHandle {
            progress_bits,
            cancel_flag,
            rx,
            source_path: src,
            dest_path,
        }
    }
}

pub use engine_impl::{probe_video_dimensions, start_1080p30_transcode, LiveWallpaperEngine};
