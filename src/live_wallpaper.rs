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

#[cfg(windows)]
mod engine_impl {
    use super::{LiveFramePacket, LiveStatus};
    use crate::accent::extract_accent_from_color32;
    use eframe::egui::{self, Color32, ColorImage};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle, Thread};
    use std::time::{Duration, Instant};
    use windows::core::{Interface, HSTRING};
    use windows::Foundation::{EventRegistrationToken, TypedEventHandler, Uri};
    use windows::Graphics::DirectX::Direct3D11::IDirect3DSurface;
    use windows::Media::Core::MediaSource;
    use windows::Media::Playback::{IMediaPlaybackSource, MediaPlayer};
    use windows::Storage::{IStorageFile, StorageFile};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
        D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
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
            let fps_clamped = fps_limit.clamp(10, 60);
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
        width: u32,
        height: u32,
        gpu_tex: ID3D11Texture2D,
        staging_tex: ID3D11Texture2D,
        d3d_surface: IDirect3DSurface,
    }

    struct ActivePlayer {
        player: MediaPlayer,
        token: EventRegistrationToken,
        ready: Arc<AtomicBool>,
        surfaces: Option<SurfacePair>,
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
        let mut res = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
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
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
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
        let mut staging_tex = None;
        unsafe {
            device.CreateTexture2D(&gpu_desc, None, Some(&mut gpu_tex))?;
            device.CreateTexture2D(&stg_desc, None, Some(&mut staging_tex))?;
        }
        let gpu_tex = gpu_tex.ok_or_else(windows::core::Error::from_win32)?;
        let staging_tex = staging_tex.ok_or_else(windows::core::Error::from_win32)?;
        let dxgi_surface: IDXGISurface = gpu_tex.cast()?;
        let d3d_surface: IDirect3DSurface =
            unsafe { CreateDirect3D11SurfaceFromDXGISurface(&dxgi_surface)? }.cast()?;

        Ok(SurfacePair {
            width,
            height,
            gpu_tex,
            staging_tex,
            d3d_surface,
        })
    }

    fn fit_target_dims(nw: u32, nh: u32, max_w: u32, max_h: u32) -> (u32, u32) {
        if nw <= max_w && nh <= max_h {
            return ((nw.max(2) & !1).max(2), (nh.max(2) & !1).max(2));
        }
        let scale = (max_w as f32 / nw as f32).min(max_h as f32 / nh as f32);
        let tw = ((nw as f32 * scale).round() as u32).clamp(2, max_w) & !1;
        let th = ((nh as f32 * scale).round() as u32).clamp(2, max_h) & !1;
        (tw.max(2), th.max(2))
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

        Ok(ActivePlayer {
            player,
            token,
            ready,
            surfaces: None,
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
                    thread::park_timeout(Duration::from_millis(250));
                    continue;
                }

                let min_interval = Duration::from_secs_f64(1.0 / f64::from(fps_limit));
                let elapsed = last_frame_copy.elapsed();

                if act.ready.load(Ordering::Acquire) && elapsed >= min_interval {
                    if let Some((dev, d3d_ctx)) = &d3d {
                        if let Ok(session) = act.player.PlaybackSession() {
                            let nw = session.NaturalVideoWidth().unwrap_or(0);
                            let nh = session.NaturalVideoHeight().unwrap_or(0);
                            if nw > 0 && nh > 0 {
                                act.ready.store(false, Ordering::Release);
                                let (tw, th) = fit_target_dims(nw, nh, 1440, 810);
                                let needs_alloc = act
                                    .surfaces
                                    .as_ref()
                                    .map_or(true, |s| s.width != tw || s.height != th);
                                if needs_alloc {
                                    act.surfaces = allocate_surfaces(dev, tw, th).ok();
                                    if let Ok(mut st) = status.lock() {
                                        st.video_size = Some([nw, nh]);
                                        st.error = None;
                                    }
                                }

                                if let Some(surf) = &act.surfaces {
                                    if act.player.CopyFrameToVideoSurface(&surf.d3d_surface).is_ok() {
                                        last_frame_copy = Instant::now();
                                        unsafe {
                                            d3d_ctx.CopyResource(&surf.staging_tex, &surf.gpu_tex);
                                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                                            if d3d_ctx
                                                .Map(
                                                    &surf.staging_tex,
                                                    0,
                                                    D3D11_MAP_READ,
                                                    0,
                                                    Some(&mut mapped),
                                                )
                                                .is_ok()
                                            {
                                                let w = surf.width as usize;
                                                let h = surf.height as usize;
                                                let pitch = mapped.RowPitch as usize;
                                                let accent;
                                                let mut ci_opt = None;
                                                if !mapped.pData.is_null() && pitch >= w * 4 {
                                                    let src_bytes = std::slice::from_raw_parts(
                                                        mapped.pData as *const u8,
                                                        pitch * h,
                                                    );
                                                    let mut pixels = Vec::with_capacity(w * h);
                                                    for row in 0..h {
                                                        let row_slice = &src_bytes
                                                            [row * pitch..row * pitch + w * 4];
                                                        for px in row_slice.chunks_exact(4) {
                                                            pixels.push(
                                                                Color32::from_rgba_premultiplied(
                                                                    px[2], px[1], px[0], 255,
                                                                ),
                                                            );
                                                        }
                                                    }
                                                    accent = if last_accent_sample.elapsed()
                                                        >= Duration::from_millis(500)
                                                    {
                                                        last_accent_sample = Instant::now();
                                                        extract_accent_from_color32(
                                                            &pixels,
                                                            surf.width,
                                                            surf.height,
                                                        )
                                                    } else {
                                                        None
                                                    };
                                                    ci_opt = Some(ColorImage {
                                                        size: [w, h],
                                                        pixels,
                                                    });
                                                } else {
                                                    accent = None;
                                                }
                                                d3d_ctx.Unmap(&surf.staging_tex, 0);

                                                if let Some(ci) = ci_opt {
                                                    seq += 1;
                                                    if let Ok(mut g) = latest_frame.lock() {
                                                        *g = Some(LiveFramePacket {
                                                            image: ci,
                                                            video_size: [nw, nh],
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
                        }
                    }
                }

                let wait_dur = if last_frame_copy.elapsed() >= min_interval {
                    Duration::from_millis(16)
                } else {
                    (min_interval - last_frame_copy.elapsed())
                        .clamp(Duration::from_millis(4), Duration::from_millis(100))
                };
                thread::park_timeout(wait_dur);
            }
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
}

pub use engine_impl::LiveWallpaperEngine;
