use crate::config::WallpaperFit;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopBackdropInfo {
    pub path: Option<PathBuf>,
    pub fit: WallpaperFit,
    pub tiled: bool,
    pub bg_rgb: [u8; 3],
}

#[cfg(windows)]
mod win_impl {
    use std::collections::HashMap;
    use std::ffi::{c_void, OsStr};
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use windows::core::{GUID, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, BOOL, HINSTANCE, HWND, LPARAM, LRESULT, MAX_PATH, POINT, RECT, SIZE, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateRectRgn, CreateRoundRectRgn, DeleteObject, GetDC, GetDeviceCaps,
        GetDIBits, GetMonitorInfoW, GetObjectW, MonitorFromPoint, MonitorFromWindow, ReleaseDC,
        SetWindowRgn, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
        HRGN, LOGPIXELSX, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, CLSCTX_ALL,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::Memory::SetProcessWorkingSetSizeEx;
    use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, GetCurrentProcessId};
    use windows::Win32::UI::Shell::{
        ITaskbarList, Shell_NotifyIconW, TaskbarList, FOLDERID_Documents, KNOWN_FOLDER_FLAG,
        NOTIFYICONDATAW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, SHAppBarMessage,
        IShellItemImageFactory, SHCreateItemFromParsingName, SHDefExtractIconW, SHGetFileInfoW,
        SHGetKnownFolderPath, SHParseDisplayName, SIIGBF_BIGGERSIZEOK, SIIGBF_RESIZETOFIT,
        SIIGBF_THUMBNAILONLY,
        SHQueryUserNotificationState, ShellExecuteW, ABM_GETSTATE, ABS_AUTOHIDE, APPBARDATA,
        QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHFILEINFOW, SHGFI_ICON,
        SHGFI_LARGEICON, SHGFI_PIDL, SHGFI_SYSICONINDEX,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CallWindowProcW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
        DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows,
        FindWindowExW, FindWindowW, GetClassNameW, GetCursorPos, GetForegroundWindow, GetIconInfo,
        GetMessageW, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, LoadIconW, PostMessageW,
        PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
        SetWindowLongPtrW, SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage,
        GWLP_WNDPROC, GWL_EXSTYLE, HICON, HMENU, HWND_BOTTOM, ICONINFO, IDI_APPLICATION,
        MF_SEPARATOR, MF_STRING, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SW_HIDE, SW_SHOWNA, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTALIGN, WINDOWPOS, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
        WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WM_WINDOWPOSCHANGING, WNDCLASSW, WNDPROC,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[repr(C)]
    struct DwmBlurBehind {
        dw_flags: u32,
        f_enable: BOOL,
        h_rgn_blur: HRGN,
        f_transition_on_maximized: BOOL,
    }

    const DWM_BB_ENABLE: u32 = 0x0000_0001;
    const DWM_BB_BLURREGION: u32 = 0x0000_0002;

    #[repr(C)]
    struct DwmMargins {
        cx_left_width: i32,
        cx_right_width: i32,
        cy_top_height: i32,
        cy_bottom_height: i32,
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: HWND,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> HRESULT;
        fn DwmEnableBlurBehindWindow(hwnd: HWND, p_blur_behind: *const DwmBlurBehind) -> HRESULT;
        fn DwmExtendFrameIntoClientArea(hwnd: HWND, p_mar_inset: *const DwmMargins) -> HRESULT;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetImageList(
            i_image_list: i32,
            riid: *const GUID,
            ppv_obj: *mut *mut c_void,
        ) -> HRESULT;
    }

    // IID_IImageList = {46EB5926-582E-4017-9FDF-E8998DAA0950}
    const IID_IIMAGE_LIST: GUID = GUID::from_values(
        0x46EB5926,
        0x582E,
        0x4017,
        [0x9F, 0xDF, 0xE8, 0x99, 0x8D, 0xAA, 0x09, 0x50],
    );

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn documents_dir() -> PathBuf {
        unsafe {
            if let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_Documents, KNOWN_FOLDER_FLAG(0), None)
            {
                let s = pwstr.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pwstr.0 as *const _));
                if !s.is_empty() {
                    return PathBuf::from(s);
                }
            }
        }
        std::env::var_os("USERPROFILE")
            .map(|p| PathBuf::from(p).join("Documents"))
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn play_memory_wav(bytes: &'static [u8]) {
        unsafe {
            let ptr = bytes.as_ptr() as *const u16;
            let _ = PlaySoundW(PCWSTR(ptr), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
        }
    }

    pub fn acquire_single_instance() -> bool {
        static MUTEX_HOLD: OnceLock<usize> = OnceLock::new();
        let name = to_wide("Local\\Koko.Launcher.Rust.SingleInstance");
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
            match handle {
                Ok(h) => {
                    if windows::Win32::Foundation::GetLastError().0 == 183 {
                        let _ = CloseHandle(h);
                        false
                    } else {
                        let _ = MUTEX_HOLD.set(h.0 as usize);
                        true
                    }
                }
                Err(_) => true,
            }
        }
    }

    pub fn trim_working_set() {
        std::thread::spawn(|| unsafe {
            let proc = GetCurrentProcess();
            let _ = SetProcessWorkingSetSizeEx(proc, usize::MAX, usize::MAX, Default::default());
        });
    }

    fn primary_monitor_info() -> Option<MONITORINFO> {
        unsafe {
            let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                Some(mi)
            } else {
                None
            }
        }
    }

    pub fn primary_monitor_pixel_size() -> [u32; 2] {
        if let Some(mi) = primary_monitor_info() {
            let w = (mi.rcMonitor.right - mi.rcMonitor.left).max(640) as u32;
            let h = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(480) as u32;
            [w, h]
        } else {
            [1920, 1080]
        }
    }

    /// Returns primary monitor logical bounds 1 physical pixel shy of the bottom edge
    /// so Koko extends behind the Windows 11 taskbar without triggering DWM/NVIDIA
    /// exclusive-fullscreen promotion (which would break Alt+Z or hide the taskbar on Alt+Tab).
    pub fn primary_monitor_overlay_bounds() -> Option<([f32; 2], [f32; 2])> {
        let mi = primary_monitor_info()?;
        let dpi_scale = unsafe {
            let hdc = GetDC(HWND::default());
            let dpi = if !hdc.is_invalid() {
                let d = GetDeviceCaps(hdc, LOGPIXELSX);
                let _ = ReleaseDC(HWND::default(), hdc);
                d
            } else {
                96
            };
            (dpi.max(96) as f32) / 96.0
        };
        let x = mi.rcMonitor.left as f32 / dpi_scale;
        let y = mi.rcMonitor.top as f32 / dpi_scale;
        let w = (mi.rcMonitor.right - mi.rcMonitor.left).max(640) as f32 / dpi_scale;
        let h = ((mi.rcMonitor.bottom - mi.rcMonitor.top).max(480) as f32 - 1.0) / dpi_scale;
        Some(([x, y], [w, h]))
    }

    pub fn taskbar_work_insets_px() -> (i32, i32, i32, i32) {
        if let Some(mi) = primary_monitor_info() {
            (
                (mi.rcWork.left - mi.rcMonitor.left).max(0),
                (mi.rcWork.top - mi.rcMonitor.top).max(0),
                (mi.rcMonitor.right - mi.rcWork.right).max(0),
                (mi.rcMonitor.bottom - mi.rcWork.bottom).max(0),
            )
        } else {
            (0, 0, 0, 0)
        }
    }

    pub fn apply_rounded_corners_by_title(title: &str) -> bool {
        unsafe {
            let wtitle = to_wide(title);
            if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(wtitle.as_ptr())) {
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == GetCurrentProcessId() && !hwnd.0.is_null() {
                    let pref: u32 = 2; // DWMWCP_ROUND (Windows 11)
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        33, // DWMWA_WINDOW_CORNER_PREFERENCE
                        (&pref as *const u32).cast::<c_void>(),
                        size_of::<u32>() as u32,
                    );
                    let no_border: u32 = 0xFFFFFFFE; // DWMWA_COLOR_NONE
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        34, // DWMWA_BORDER_COLOR
                        (&no_border as *const u32).cast::<c_void>(),
                        size_of::<u32>() as u32,
                    );
                    return true;
                }
            }
        }
        false
    }

    pub fn set_taskbar_visible(visible: bool) {
        static KOKO_HWND: AtomicIsize = AtomicIsize::new(0);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mut hwnd_val = KOKO_HWND.load(Ordering::Relaxed);
            if hwnd_val == 0 {
                let own_pid = GetCurrentProcessId();
                let fg = GetForegroundWindow();
                if !fg.0.is_null() {
                    let mut pid: u32 = 0;
                    GetWindowThreadProcessId(fg, Some(&mut pid));
                    if pid == own_pid {
                        hwnd_val = fg.0 as isize;
                    }
                }
                if hwnd_val == 0 {
                    let title = to_wide("Koko");
                    if let Ok(found) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) {
                        let mut pid: u32 = 0;
                        GetWindowThreadProcessId(found, Some(&mut pid));
                        if pid == own_pid {
                            hwnd_val = found.0 as isize;
                        }
                    }
                }
                if hwnd_val != 0 {
                    KOKO_HWND.store(hwnd_val, Ordering::Relaxed);
                }
            }
            if hwnd_val == 0 {
                return;
            }
            let hwnd = HWND(hwnd_val as *mut c_void);
            if let Ok(tb) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_ALL) {
                if tb.HrInit().is_ok() {
                    if visible {
                        let _ = tb.AddTab(hwnd);
                    } else {
                        let _ = tb.DeleteTab(hwnd);
                    }
                }
            }
        }
    }

    static KOKO_OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static ORIG_OVERLAY_WNDPROC: AtomicIsize = AtomicIsize::new(0);
    static PIN_OVERLAY_BOTTOM: AtomicBool = AtomicBool::new(false);
    static OVERLAY_SUBCLASSED: AtomicBool = AtomicBool::new(false);
    static DWM_SHEET_APPLIED: AtomicBool = AtomicBool::new(false);

    unsafe fn ensure_overlay_dwm_transparency(hwnd: HWND) {
        let margins = DwmMargins {
            cx_left_width: -1,
            cx_right_width: -1,
            cy_top_height: -1,
            cy_bottom_height: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let empty_rgn = CreateRectRgn(0, 0, 0, 0);
        if !empty_rgn.is_invalid() {
            let bb = DwmBlurBehind {
                dw_flags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
                f_enable: BOOL(1),
                h_rgn_blur: empty_rgn,
                f_transition_on_maximized: BOOL(0),
            };
            let _ = DwmEnableBlurBehindWindow(hwnd, &bb);
            let _ = DeleteObject(HGDIOBJ(empty_rgn.0));
        }
        // Eliminate residual 1px Windows 11 system border line at the top/left monitor edges
        let donotround: u32 = 1; // DWMWCP_DONOTROUND
        let _ = DwmSetWindowAttribute(
            hwnd,
            33, // DWMWA_WINDOW_CORNER_PREFERENCE
            &donotround as *const _ as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let no_border: u32 = 0xFFFFFFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(
            hwnd,
            34, // DWMWA_BORDER_COLOR
            &no_border as *const _ as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }

    pub fn refresh_overlay_dwm_transparency() {
        if DWM_SHEET_APPLIED.load(Ordering::Relaxed) {
            return;
        }
        unsafe {
            if let Some(hwnd) = find_own_overlay_hwnd() {
                ensure_overlay_dwm_transparency(hwnd);
                DWM_SHEET_APPLIED.store(true, Ordering::Relaxed);
            }
        }
    }

    struct EnumOverlayCtx {
        own_pid: u32,
        found: isize,
    }

    unsafe extern "system" fn enum_overlay_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumOverlayCtx);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == ctx.own_pid {
            let mut buf = [0u16; MAX_PATH as usize];
            let len = GetWindowTextW(hwnd, &mut buf);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                if title == "Koko" {
                    ctx.found = hwnd.0 as isize;
                    return BOOL(0);
                }
            }
        }
        BOOL(1)
    }

    unsafe fn find_own_overlay_hwnd() -> Option<HWND> {
        let cached = KOKO_OVERLAY_HWND.load(Ordering::Relaxed);
        if cached != 0 {
            return Some(HWND(cached as *mut c_void));
        }
        let mut ctx = EnumOverlayCtx {
            own_pid: GetCurrentProcessId(),
            found: 0,
        };
        let _ = EnumWindows(Some(enum_overlay_cb), LPARAM(&mut ctx as *mut _ as isize));
        if ctx.found != 0 {
            KOKO_OVERLAY_HWND.store(ctx.found, Ordering::Relaxed);
            Some(HWND(ctx.found as *mut c_void))
        } else {
            None
        }
    }

    unsafe extern "system" fn overlay_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_WINDOWPOSCHANGING && PIN_OVERLAY_BOTTOM.load(Ordering::Relaxed) && lparam.0 != 0
        {
            let wp = &mut *(lparam.0 as *mut WINDOWPOS);
            if (wp.flags.0 & SWP_NOZORDER.0) == 0 {
                wp.hwndInsertAfter = HWND_BOTTOM;
            }
        }
        let orig = ORIG_OVERLAY_WNDPROC.load(Ordering::Relaxed);
        if orig != 0 {
            let prev: WNDPROC = Some(std::mem::transmute::<
                isize,
                unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
            >(orig));
            CallWindowProcW(prev, hwnd, msg, wparam, lparam)
        } else {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    pub fn sync_overlay_bottom_pin(pin_bottom: bool) {
        let prev_pin = PIN_OVERLAY_BOTTOM.swap(pin_bottom, Ordering::Relaxed);
        unsafe {
            let Some(hwnd) = find_own_overlay_hwnd() else {
                return;
            };
            let mut just_subclassed = false;
            if !OVERLAY_SUBCLASSED.load(Ordering::Relaxed) {
                let prev = GetWindowLongPtrW(hwnd, GWLP_WNDPROC);
                let new_proc = overlay_wndproc as *const () as usize as isize;
                if prev != 0
                    && prev != new_proc
                    && OVERLAY_SUBCLASSED
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
                        .is_ok()
                {
                    ORIG_OVERLAY_WNDPROC.store(prev, Ordering::SeqCst);
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, new_proc);
                    just_subclassed = true;
                }
            }
            if pin_bottom && (!prev_pin || just_subclassed) {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    pub fn pin_overlay_to_bottom_now() {
        if !PIN_OVERLAY_BOTTOM.load(Ordering::Relaxed) {
            return;
        }
        unsafe {
            if let Some(hwnd) = find_own_overlay_hwnd() {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    static DESKTOP_ICONS_HIDDEN_BY_KOKO: AtomicBool = AtomicBool::new(false);
    static OVERLAY_PILL_REGION: OnceLock<Mutex<Option<[i32; 4]>>> = OnceLock::new();

    struct EnumDefViewCtx {
        found: isize,
    }

    unsafe extern "system" fn enum_workerw_defview_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut cls_buf = [0u16; MAX_PATH as usize];
        let len = GetClassNameW(hwnd, &mut cls_buf);
        if len > 0 {
            let cls = String::from_utf16_lossy(&cls_buf[..len as usize]);
            if cls == "WorkerW" || cls == "Progman" {
                let defview_cls = to_wide("SHELLDLL_DefView");
                if let Ok(defview) = FindWindowExW(
                    hwnd,
                    HWND::default(),
                    PCWSTR(defview_cls.as_ptr()),
                    PCWSTR::null(),
                ) {
                    if !defview.0.is_null() {
                        let ctx = &mut *(lparam.0 as *mut EnumDefViewCtx);
                        ctx.found = defview.0 as isize;
                        return BOOL(0);
                    }
                }
            }
        }
        BOOL(1)
    }

    unsafe fn find_desktop_icons_hwnd() -> Option<HWND> {
        let progman_cls = to_wide("Progman");
        let defview_cls = to_wide("SHELLDLL_DefView");
        if let Ok(progman) = FindWindowW(PCWSTR(progman_cls.as_ptr()), PCWSTR::null()) {
            if !progman.0.is_null() {
                if let Ok(defview) = FindWindowExW(
                    progman,
                    HWND::default(),
                    PCWSTR(defview_cls.as_ptr()),
                    PCWSTR::null(),
                ) {
                    if !defview.0.is_null() {
                        return Some(defview);
                    }
                }
            }
        }
        let mut ctx = EnumDefViewCtx { found: 0 };
        let _ = EnumWindows(
            Some(enum_workerw_defview_cb),
            LPARAM(&mut ctx as *mut EnumDefViewCtx as isize),
        );
        if ctx.found != 0 {
            Some(HWND(ctx.found as *mut c_void))
        } else {
            None
        }
    }

    pub fn set_desktop_icons_visible(visible: bool) {
        unsafe {
            let Some(defview) = find_desktop_icons_hwnd() else {
                return;
            };
            if !visible {
                if IsWindowVisible(defview).as_bool() {
                    DESKTOP_ICONS_HIDDEN_BY_KOKO.store(true, Ordering::SeqCst);
                    let _ = ShowWindow(defview, SW_HIDE);
                }
            } else if DESKTOP_ICONS_HIDDEN_BY_KOKO.swap(false, Ordering::SeqCst) {
                let _ = ShowWindow(defview, SW_SHOWNA);
            }
        }
    }

    pub fn set_overlay_pill_region(pill_rect_px: Option<[i32; 4]>, corner_radius_px: i32) {
        let state = OVERLAY_PILL_REGION.get_or_init(|| Mutex::new(None));
        let Ok(mut guard) = state.lock() else {
            return;
        };
        if *guard == pill_rect_px {
            return;
        }
        *guard = pill_rect_px;
        unsafe {
            let Some(hwnd) = find_own_overlay_hwnd() else {
                return;
            };
            match pill_rect_px {
                Some([l, t, r, b]) => {
                    let rgn = if corner_radius_px > 0 {
                        CreateRoundRectRgn(
                            l,
                            t,
                            r,
                            b,
                            corner_radius_px,
                            corner_radius_px,
                        )
                    } else {
                        CreateRectRgn(l, t, r, b)
                    };
                    if !rgn.is_invalid() {
                        let _ = SetWindowRgn(hwnd, rgn, true);
                    }
                }
                None => {
                    // Use bRedraw=false so Windows expands the clip region immediately
                    // without flashing/erasing before egui presents the next animated frame.
                    let _ = SetWindowRgn(hwnd, HRGN::default(), false);
                    if !DWM_SHEET_APPLIED.load(Ordering::Relaxed) {
                        ensure_overlay_dwm_transparency(hwnd);
                        DWM_SHEET_APPLIED.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    pub fn restore_desktop_icons_on_exit() {
        set_overlay_pill_region(None, 0);
        set_desktop_icons_visible(true);
    }

    const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
    const TRAY_ICON_ID: u32 = 1;
    const CMD_TRAY_OPEN_SETTINGS: u32 = 1001;
    const CMD_TRAY_EXIT_KOKO: u32 = 1002;

    static TRAY_STARTED: AtomicBool = AtomicBool::new(false);
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static TRAY_TASKBAR_CREATED_MSG: std::sync::atomic::AtomicU32 =
        std::sync::atomic::AtomicU32::new(0);
    static TRAY_OPEN_SETTINGS: AtomicBool = AtomicBool::new(false);
    static TRAY_EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
    static TRAY_ICON_HANDLE: AtomicIsize = AtomicIsize::new(0);
    static TRAY_CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

    unsafe fn build_tray_hicon(rgba: &[u8], w: u32, h: u32) -> Option<HICON> {
        if w == 0 || h == 0 || rgba.len() < (w * h * 4) as usize {
            return None;
        }
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for px in rgba.chunks_exact(4).take((w * h) as usize) {
            bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        let color_bmp = CreateBitmap(w as i32, h as i32, 1, 32, Some(bgra.as_ptr().cast()));
        if color_bmp.is_invalid() {
            return None;
        }
        let mask_bmp = CreateBitmap(w as i32, h as i32, 1, 1, None);
        if mask_bmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color_bmp.0));
            return None;
        }
        let ii = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&ii).ok();
        let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        icon
    }

    unsafe fn register_tray_icon(hwnd: HWND, icon: HICON) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        let tip = to_wide("Koko Launcher");
        let n = tip.len().min(nid.szTip.len());
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }

    unsafe fn remove_tray_icon(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    fn trigger_tray_open_settings() {
        TRAY_OPEN_SETTINGS.store(true, Ordering::SeqCst);
        if let Some(ctx) = TRAY_CTX.get() {
            ctx.request_repaint();
        }
    }

    fn trigger_tray_exit() {
        restore_desktop_icons_on_exit();
        let hwnd_raw = TRAY_HWND.load(Ordering::Relaxed);
        if hwnd_raw != 0 {
            unsafe {
                remove_tray_icon(HWND(hwnd_raw as *mut c_void));
            }
        }
        TRAY_EXIT_REQUESTED.store(true, Ordering::SeqCst);
        if let Some(ctx) = TRAY_CTX.get() {
            ctx.request_repaint();
        }
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(350));
            restore_desktop_icons_on_exit();
            std::process::exit(0);
        });
    }

    unsafe fn show_tray_context_menu(hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let lbl_settings = to_wide("Open Settings");
        let lbl_exit = to_wide("Exit Koko");
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_TRAY_OPEN_SETTINGS as usize,
            PCWSTR(lbl_settings.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_TRAY_EXIT_KOKO as usize,
            PCWSTR(lbl_exit.as_ptr()),
        );
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        )
        .0 as u32;
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match cmd {
            CMD_TRAY_OPEN_SETTINGS => trigger_tray_open_settings(),
            CMD_TRAY_EXIT_KOKO => trigger_tray_exit(),
            _ => {}
        }
    }

    unsafe extern "system" fn tray_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let tb_msg = TRAY_TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
        if tb_msg != 0 && msg == tb_msg {
            let icon_raw = TRAY_ICON_HANDLE.load(Ordering::Relaxed);
            if icon_raw != 0 {
                register_tray_icon(hwnd, HICON(icon_raw as *mut c_void));
            }
            return LRESULT(0);
        }
        match msg {
            WM_TRAY_CALLBACK => {
                let ev = (lparam.0 as u32) & 0xFFFF;
                if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                    show_tray_context_menu(hwnd);
                } else if ev == WM_LBUTTONDBLCLK {
                    trigger_tray_open_settings();
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                remove_tray_icon(hwnd);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                remove_tray_icon(hwnd);
                TRAY_HWND.store(0, Ordering::Relaxed);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn start_tray(ctx: eframe::egui::Context, icon_rgba: Vec<u8>, icon_w: u32, icon_h: u32) {
        if TRAY_STARTED
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let _ = TRAY_CTX.set(ctx);
        std::thread::spawn(move || unsafe {
            let cls_name = to_wide("KokoTrayHiddenWindow");
            let win_name = to_wide("KokoTray");
            let tb_created_name = to_wide("TaskbarCreated");
            let tb_msg = RegisterWindowMessageW(PCWSTR(tb_created_name.as_ptr()));
            TRAY_TASKBAR_CREATED_MSG.store(tb_msg, Ordering::Relaxed);

            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_wndproc),
                hInstance: HINSTANCE::default(),
                lpszClassName: PCWSTR(cls_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);

            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(cls_name.as_ptr()),
                PCWSTR(win_name.as_ptr()),
                WS_POPUP,
                0,
                0,
                0,
                0,
                HWND::default(),
                HMENU::default(),
                HINSTANCE::default(),
                None,
            ) else {
                return;
            };
            TRAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);

            let custom_icon = build_tray_hicon(&icon_rgba, icon_w, icon_h);
            let fallback_icon = if custom_icon.is_none() {
                LoadIconW(None, IDI_APPLICATION).ok()
            } else {
                None
            };
            let icon = custom_icon.or(fallback_icon).unwrap_or_default();
            TRAY_ICON_HANDLE.store(icon.0 as isize, Ordering::Relaxed);
            register_tray_icon(hwnd, icon);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            remove_tray_icon(hwnd);
            if let Some(ic) = custom_icon {
                let _ = DestroyIcon(ic);
            }
            TRAY_ICON_HANDLE.store(0, Ordering::Relaxed);
        });
    }

    pub fn stop_tray() {
        let hwnd_raw = TRAY_HWND.load(Ordering::Relaxed);
        if hwnd_raw != 0 {
            unsafe {
                let hwnd = HWND(hwnd_raw as *mut c_void);
                remove_tray_icon(hwnd);
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn take_tray_open_settings() -> bool {
        TRAY_OPEN_SETTINGS.swap(false, Ordering::SeqCst)
    }

    pub fn is_tray_exit_requested() -> bool {
        TRAY_EXIT_REQUESTED.load(Ordering::SeqCst)
    }

    static LAST_FG_HWND: AtomicIsize = AtomicIsize::new(0);
    static LAST_FG_CHANGE_MS: AtomicU64 = AtomicU64::new(0);
    static ALT_TAB_CHURN_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
    static MONOTONIC_EPOCH: OnceLock<std::time::Instant> = OnceLock::new();

    fn monotonic_ms() -> u64 {
        MONOTONIC_EPOCH
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
    }

    unsafe fn is_alt_tab_switcher_hwnd(hwnd: HWND) -> bool {
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut cls_buf = [0u16; MAX_PATH as usize];
        let cls_len = GetClassNameW(hwnd, &mut cls_buf);
        if cls_len <= 0 {
            return false;
        }
        let cls = String::from_utf16_lossy(&cls_buf[..cls_len as usize]).to_ascii_lowercase();
        matches!(
            cls.as_str(),
            "multitaskingviewframe"
                | "taskswitcherwnd"
                | "taskswitcheroverlaywnd"
                | "tasklistthumbnailwnd"
                | "foregroundstaging"
                | "xamlexplorerhostislandwindow"
        )
    }

    unsafe fn is_alt_tab_window_visible() -> bool {
        for cls in ["MultitaskingViewFrame", "TaskSwitcherWnd", "TaskSwitcherOverlayWnd"] {
            let wcls = to_wide(cls);
            if let Ok(hwnd) = FindWindowW(PCWSTR(wcls.as_ptr()), PCWSTR::null()) {
                if !hwnd.0.is_null() && IsWindowVisible(hwnd).as_bool() {
                    return true;
                }
            }
        }
        false
    }

    pub fn is_alt_tab_or_focus_churn() -> bool {
        let now_ms = monotonic_ms();
        unsafe {
            let fg = GetForegroundWindow();
            let fg_raw = fg.0 as isize;
            if is_alt_tab_switcher_hwnd(fg) || is_alt_tab_window_visible() {
                ALT_TAB_CHURN_UNTIL_MS.store(now_ms + 220, Ordering::Relaxed);
                if fg_raw != 0 {
                    LAST_FG_HWND.store(fg_raw, Ordering::Relaxed);
                    LAST_FG_CHANGE_MS.store(now_ms, Ordering::Relaxed);
                }
                return true;
            }
            if fg_raw != 0 {
                let prev_fg = LAST_FG_HWND.swap(fg_raw, Ordering::AcqRel);
                if prev_fg != 0 && prev_fg != fg_raw {
                    let prev_change = LAST_FG_CHANGE_MS.swap(now_ms, Ordering::AcqRel);
                    if prev_change > 0 && now_ms.saturating_sub(prev_change) < 450 {
                        ALT_TAB_CHURN_UNTIL_MS.store(now_ms + 320, Ordering::Relaxed);
                        return true;
                    }
                }
            }
        }
        now_ms < ALT_TAB_CHURN_UNTIL_MS.load(Ordering::Relaxed)
    }

    pub fn desktop_in_front() -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
                return true;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == std::process::id() || is_transparent_or_hud_overlay(fg) {
                return true;
            }
            let mut buf = [0u16; MAX_PATH as usize];
            let len = GetClassNameW(fg, &mut buf);
            if len > 0 {
                let cls = String::from_utf16_lossy(&buf[..len as usize]);
                if matches!(
                    cls.as_str(),
                    "Progman"
                        | "WorkerW"
                        | "Shell_TrayWnd"
                        | "Shell_SecondaryTrayWnd"
                        | "SHELLDLL_DefView"
                        | "SysListView32"
                        | "ConsoleWindowClass"
                        | "CASCADIA_HOSTING_WINDOW_CLASS"
                ) {
                    return true;
                }
            }
            // Windows on secondary monitors or small/tray/startup windows do not cover Koko.
            let fg_mon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
            let primary_mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            if fg_mon != primary_mon {
                return true;
            }
            if IsZoomed(fg).as_bool() {
                return false;
            }
            let mut wr = RECT::default();
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetWindowRect(fg, &mut wr).is_ok() && GetMonitorInfoW(fg_mon, &mut mi).as_bool() {
                let mw = (mi.rcWork.right - mi.rcWork.left).max(1);
                let mh = (mi.rcWork.bottom - mi.rcWork.top).max(1);
                let ww = (wr.right - wr.left).max(0);
                let wh = (wr.bottom - wr.top).max(0);
                if ww * 100 >= mw * 80 && wh * 100 >= mh * 80 {
                    return false;
                }
            }
            true
        }
    }

    unsafe fn is_transparent_or_hud_overlay(hwnd: HWND) -> bool {
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & (WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
            return true;
        }
        let mut cls_buf = [0u16; MAX_PATH as usize];
        let cls_len = GetClassNameW(hwnd, &mut cls_buf);
        let cls = if cls_len > 0 {
            String::from_utf16_lossy(&cls_buf[..cls_len as usize]).to_ascii_lowercase()
        } else {
            String::new()
        };
        let mut title_buf = [0u16; MAX_PATH as usize];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        let title = if title_len > 0 {
            String::from_utf16_lossy(&title_buf[..title_len as usize]).to_ascii_lowercase()
        } else {
            String::new()
        };
        if cls.contains("cef-osc-widget")
            || cls.contains("nvidia")
            || cls == "windows.ui.core.corewindow"
            || cls == "xamlexplorerhostislandwindow"
            || cls == "toplevelwindowforoverflowxamlisland"
            || cls == "multitaskingviewframe"
            || cls == "tasklistthumbnailwnd"
            || cls == "foregroundstaging"
            || cls == "nativehwndhost"
            || title == "nvidia"
            || title.contains("nvidia geforce overlay")
            || title.contains("nvidia overlay")
            || title.contains("nvidia share")
            || title.contains("geforce experience")
            || ((ex_style & WS_EX_TOPMOST.0) != 0 && title.contains("nvidia"))
        {
            return true;
        }
        // Layered fullscreen-sized windows with overlay/HUD class names
        if (ex_style & WS_EX_LAYERED.0) != 0
            && (title.is_empty() || cls.contains("overlay") || title.contains("overlay"))
        {
            return true;
        }
        false
    }

    pub fn is_fullscreen_busy() -> bool {
        if desktop_in_front() {
            return false;
        }
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
                return false;
            }
            if is_transparent_or_hud_overlay(fg) {
                return false;
            }

            let mut cls_buf = [0u16; MAX_PATH as usize];
            let cls_len = GetClassNameW(fg, &mut cls_buf);
            let cls = if cls_len > 0 {
                String::from_utf16_lossy(&cls_buf[..cls_len as usize]).to_ascii_lowercase()
            } else {
                String::new()
            };
            // File Explorer should never sleep the launcher UI
            if cls == "cabinetwclass" || cls == "explorewclass" {
                return false;
            }

            if let Ok(state) = SHQueryUserNotificationState() {
                if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE {
                    return true;
                }
                if state == QUNS_BUSY && !IsZoomed(fg).as_bool() {
                    // QUNS_BUSY alone can fire transiently on shell events; verify window actually covers monitor
                }
            }

            let fg_mon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
            let primary_mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            if fg_mon != primary_mon {
                return false;
            }
            if IsZoomed(fg).as_bool() {
                return true;
            }
            let mut wr = RECT::default();
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetWindowRect(fg, &mut wr).is_ok() && GetMonitorInfoW(fg_mon, &mut mi).as_bool() {
                let mw = (mi.rcWork.right - mi.rcWork.left).max(1);
                let mh = (mi.rcWork.bottom - mi.rcWork.top).max(1);
                let ww = (wr.right - wr.left).max(0);
                let wh = (wr.bottom - wr.top).max(0);
                if ww * 100 >= mw * 96 && wh * 100 >= mh * 96 {
                    return true;
                }
            }
        }
        false
    }

    pub fn is_taskbar_autohide() -> bool {
        unsafe {
            let mut abd = APPBARDATA {
                cbSize: std::mem::size_of::<APPBARDATA>() as u32,
                ..Default::default()
            };
            let state = SHAppBarMessage(ABM_GETSTATE, &mut abd);
            (state & (ABS_AUTOHIDE as usize)) != 0
        }
    }

    pub fn launch_target(target: &str) -> Result<(), String> {
        let trimmed = target.trim().to_owned();
        if trimmed.is_empty() {
            return Err("Empty launch path".into());
        }
        std::thread::spawn(move || {
            if trimmed.to_ascii_lowercase().starts_with("shell:") {
                let _ = Command::new("explorer.exe").arg(&trimmed).spawn();
                return;
            }
            let op = to_wide("open");
            let file = to_wide(&trimmed);
            let dir = Path::new(&trimmed)
                .parent()
                .and_then(|p| p.to_str())
                .map(to_wide);

            unsafe {
                let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let _ = ShellExecuteW(
                    None,
                    PCWSTR(op.as_ptr()),
                    PCWSTR(file.as_ptr()),
                    PCWSTR::null(),
                    dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                    SW_SHOWNORMAL,
                );
                if hr.is_ok() {
                    CoUninitialize();
                }
            }
        });
        Ok(())
    }


    pub fn persist_shortcut_in_koko(src_path: &str, name: &str, shortcuts_dir: &Path) -> String {
        let trimmed = src_path.trim().trim_matches('"');
        if trimmed.is_empty() {
            return String::new();
        }
        let low_raw = trimmed.to_ascii_lowercase();
        if low_raw.starts_with("steam://") || low_raw.starts_with("shell:") {
            return trimmed.to_string();
        }
        let expanded = expand_env_vars(trimmed);
        let src = Path::new(&expanded);
        if src.starts_with(shortcuts_dir) {
            return expanded;
        }
        let _ = std::fs::create_dir_all(shortcuts_dir);

        let fallback_stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Shortcut");
        let raw_name = if name.trim().is_empty() {
            fallback_stem
        } else {
            name.trim()
        };
        let safe_stem: String = raw_name
            .chars()
            .map(|c| {
                if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                    '_'
                } else {
                    c
                }
            })
            .collect::<String>()
            .trim()
            .trim_end_matches('.')
            .to_string();
        let stem = if safe_stem.is_empty() { "Shortcut" } else { safe_stem.as_str() };

        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if (ext == "lnk" || ext == "url") && src.is_file() {
            let src_bytes = std::fs::read(src).ok();
            let mut dest = shortcuts_dir.join(format!("{stem}.{ext}"));
            let mut idx = 2u32;
            while dest.exists() {
                if let (Some(sb), Ok(db)) = (&src_bytes, std::fs::read(&dest)) {
                    if *sb == db {
                        return dest.to_string_lossy().into_owned();
                    }
                }
                dest = shortcuts_dir.join(format!("{stem}_{idx}.{ext}"));
                idx += 1;
            }
            if std::fs::copy(src, &dest).is_ok() {
                return dest.to_string_lossy().into_owned();
            }
            return trimmed.to_string();
        }

        if !src.exists() {
            return trimmed.to_string();
        }

        let mut dest = shortcuts_dir.join(format!("{stem}.lnk"));
        let mut idx = 2u32;
        while dest.exists() {
            if let Some((existing_target, _, _, _)) = parse_lnk_binary(&dest) {
                if existing_target.eq_ignore_ascii_case(&expanded) {
                    return dest.to_string_lossy().into_owned();
                }
            }
            dest = shortcuts_dir.join(format!("{stem}_{idx}.lnk"));
            idx += 1;
        }

        let dest_str = dest.to_string_lossy().into_owned();
        let q_dest = dest_str.replace('\'', "''");
        let q_target = expanded.replace('\'', "''");
        let work_dir = src
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or("")
            .replace('\'', "''");
        let cmd = if work_dir.is_empty() {
            format!(
                "$sc=(New-Object -ComObject WScript.Shell).CreateShortcut('{q_dest}');                  $sc.TargetPath='{q_target}';                  $sc.IconLocation='{q_target},0';                  $sc.Save()"
            )
        } else {
            format!(
                "$sc=(New-Object -ComObject WScript.Shell).CreateShortcut('{q_dest}');                  $sc.TargetPath='{q_target}';                  $sc.WorkingDirectory='{work_dir}';                  $sc.IconLocation='{q_target},0';                  $sc.Save()"
            )
        };
        let out = Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if out.is_ok_and(|o| o.status.success()) && dest.is_file() {
            return dest_str;
        }
        trimmed.to_string()
    }

    pub fn set_start_with_windows(enabled: bool) -> Result<(), String> {
        use winreg::enums::*;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu
            .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
            .map_err(|e| e.to_string())?;
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = format!("\"{}\" --autostart", exe.display());
            key.set_value("Koko", &cmd).map_err(|e| e.to_string())?;
        } else {
            let _ = key.delete_value("Koko");
        }
        Ok(())
    }

    pub fn is_start_with_windows_enabled() -> bool {
        use winreg::enums::*;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
            .and_then(|k| k.get_value::<String, _>("Koko"))
            .map(|v| !v.is_empty())
            .unwrap_or(false)
    }

    pub fn is_windows_dark_theme() -> bool {
        use winreg::enums::*;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(key) = hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize") {
            if let Ok(v) = key.get_value::<u32, _>("AppsUseLightTheme") {
                return v == 0;
            }
            if let Ok(v) = key.get_value::<u32, _>("SystemUsesLightTheme") {
                return v == 0;
            }
        }
        false
    }

    fn parse_desktop_bg_rgb() -> [u8; 3] {
        use winreg::enums::*;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(colors) = hkcu.open_subkey(r"Control Panel\Colors") {
            if let Ok(raw) = colors.get_value::<String, _>("Background") {
                let parts: Vec<u8> = raw
                    .split_whitespace()
                    .filter_map(|s| s.parse::<u8>().ok())
                    .collect();
                if parts.len() == 3 {
                    return [parts[0], parts[1], parts[2]];
                }
            }
        }
        [14, 18, 26]
    }

    pub fn current_windows_desktop_backdrop() -> super::DesktopBackdropInfo {
        use super::{DesktopBackdropInfo, WallpaperFit};
        use winreg::enums::*;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let bg_rgb = parse_desktop_bg_rgb();
        let mut reg_wp: Option<String> = None;
        let mut fit = WallpaperFit::Cover;
        let mut tiled = false;

        if let Ok(key) = hkcu.open_subkey(r"Control Panel\Desktop") {
            reg_wp = key
                .get_value::<String, _>("WallPaper")
                .ok()
                .map(|s| s.trim().to_string());
            if let Ok(style) = key.get_value::<String, _>("WallpaperStyle") {
                fit = match style.trim() {
                    "0" => WallpaperFit::Center,
                    "2" => WallpaperFit::Stretch,
                    "6" => WallpaperFit::Contain,
                    "10" | "22" => WallpaperFit::Cover,
                    _ => WallpaperFit::Cover,
                };
            }
            if let Ok(tile) = key.get_value::<String, _>("TileWallpaper") {
                if tile.trim() == "1" {
                    tiled = true;
                }
            }
        }

        let transcoded = std::env::var_os("APPDATA").map(|appdata| {
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Themes")
                .join("TranscodedWallpaper")
        });

        let resolved_path = match reg_wp.as_deref() {
            Some("") => None,
            Some(raw) => {
                let expanded = expand_env_vars(raw);
                let pb = PathBuf::from(expanded);
                let wp_ok = pb.is_file();
                let tc_ok = transcoded.as_ref().is_some_and(|t| t.is_file());
                match (wp_ok, tc_ok, transcoded) {
                    (true, true, Some(tc)) => {
                        let wp_t = std::fs::metadata(&pb).and_then(|m| m.modified()).ok();
                        let tc_t = std::fs::metadata(&tc).and_then(|m| m.modified()).ok();
                        if tc_t >= wp_t {
                            Some(tc)
                        } else {
                            Some(pb)
                        }
                    }
                    (true, _, _) => Some(pb),
                    (false, true, Some(tc)) => Some(tc),
                    _ => None,
                }
            }
            None => transcoded.filter(|t| t.is_file()),
        };

        DesktopBackdropInfo {
            path: resolved_path,
            fit,
            tiled,
            bg_rgb,
        }
    }

    pub fn current_windows_wallpaper_path() -> Option<PathBuf> {
        current_windows_desktop_backdrop().path
    }

    fn expand_env_vars(input: &str) -> String {
        let mut out = input.trim().trim_matches('"').to_string();
        for key in [
            "LOCALAPPDATA",
            "APPDATA",
            "PROGRAMFILES",
            "PROGRAMFILES(X86)",
            "ProgramW6432",
            "USERPROFILE",
            "SystemRoot",
            "WINDIR",
        ] {
            if let Ok(val) = std::env::var(key) {
                let token = format!("%{key}%");
                loop {
                    if let Some(pos) = out.to_ascii_lowercase().find(&token.to_ascii_lowercase()) {
                        out.replace_range(pos..pos + token.len(), &val);
                    } else {
                        break;
                    }
                }
            }
        }
        out
    }

    fn parse_icon_location_str(raw: &str) -> (String, i32) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return (String::new(), 0);
        }
        if let Some((left, right)) = trimmed.rsplit_once(',') {
            if let Ok(idx) = right.trim().parse::<i32>() {
                return (expand_env_vars(left), idx);
            }
        }
        (expand_env_vars(trimmed), 0)
    }

    fn parse_lnk_binary(path: &Path) -> Option<(String, String, i32, String)> {
        let data = std::fs::read(path).ok()?;
        if data.len() < 76 || u32::from_le_bytes(data[0..4].try_into().ok()?) != 0x4C {
            return None;
        }
        let flags = u32::from_le_bytes(data[0x14..0x18].try_into().ok()?);
        let icon_index = i32::from_le_bytes(data[0x38..0x3C].try_into().ok()?);
        let mut pos = 76usize;

        if (flags & 0x01) != 0 {
            if pos + 2 > data.len() {
                return None;
            }
            let id_size = u16::from_le_bytes(data[pos..pos + 2].try_into().ok()?) as usize;
            pos = pos.checked_add(2 + id_size)?;
        }

        let mut target_path = String::new();
        if (flags & 0x02) != 0 {
            if pos + 4 > data.len() {
                return None;
            }
            let info_start = pos;
            let info_size = u32::from_le_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
            if info_start + info_size <= data.len() && info_size >= 0x1C {
                let hdr_size =
                    u32::from_le_bytes(data[info_start + 4..info_start + 8].try_into().ok()?)
                        as usize;
                let info_flags =
                    u32::from_le_bytes(data[info_start + 8..info_start + 12].try_into().ok()?);
                if (info_flags & 0x01) != 0 {
                    if hdr_size >= 0x24 && info_size >= 0x24 {
                        let uni_off = u32::from_le_bytes(
                            data[info_start + 0x1C..info_start + 0x20]
                                .try_into()
                                .ok()?,
                        ) as usize;
                        if uni_off > 0 && info_start + uni_off < data.len() {
                            target_path = read_utf16_cstr(&data[info_start + uni_off..]);
                        }
                    }
                    if target_path.is_empty() {
                        let local_off = u32::from_le_bytes(
                            data[info_start + 0x10..info_start + 0x14]
                                .try_into()
                                .ok()?,
                        ) as usize;
                        if local_off > 0 && info_start + local_off < data.len() {
                            target_path = read_ansi_cstr(&data[info_start + local_off..]);
                        }
                    }
                }
            }
            pos = info_start.checked_add(info_size)?;
        }

        let is_unicode = (flags & 0x80) != 0;
        let read_str_data = |cursor: &mut usize| -> Option<String> {
            if *cursor + 2 > data.len() {
                return None;
            }
            let count = u16::from_le_bytes(data[*cursor..*cursor + 2].try_into().ok()?) as usize;
            *cursor += 2;
            let byte_len = if is_unicode { count * 2 } else { count };
            if *cursor + byte_len > data.len() {
                return None;
            }
            let slice = &data[*cursor..*cursor + byte_len];
            *cursor += byte_len;
            if is_unicode {
                let u16s: Vec<u16> = slice
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                Some(String::from_utf16_lossy(&u16s))
            } else {
                Some(String::from_utf8_lossy(slice).into_owned())
            }
        };

        let mut rel_path = String::new();
        let mut cmd_args = String::new();
        let mut icon_loc = String::new();
        if (flags & 0x04) != 0 {
            let _ = read_str_data(&mut pos);
        }
        if (flags & 0x08) != 0 {
            if let Some(s) = read_str_data(&mut pos) {
                rel_path = s;
            }
        }
        if (flags & 0x10) != 0 {
            let _ = read_str_data(&mut pos);
        }
        if (flags & 0x20) != 0 {
            if let Some(s) = read_str_data(&mut pos) {
                cmd_args = s;
            }
        }
        if (flags & 0x40) != 0 {
            if let Some(s) = read_str_data(&mut pos) {
                icon_loc = s;
            }
        }

        if target_path.is_empty() && !rel_path.is_empty() {
            if let Some(parent) = path.parent() {
                let cand = parent.join(&rel_path);
                if cand.exists() {
                    target_path = cand.to_string_lossy().into_owned();
                }
            }
        }

        Some((
            expand_env_vars(&target_path),
            expand_env_vars(&icon_loc),
            icon_index,
            cmd_args,
        ))
    }

    fn extract_app_id_from_args(args: &str) -> Option<String> {
        let lower = args.to_ascii_lowercase();
        let idx = lower.find("--app-id=")?;
        let rest = &args[idx + "--app-id=".len()..];
        let trimmed = rest.trim_start();
        let raw_id = if let Some(after_quote) = trimmed.strip_prefix('"') {
            after_quote.split('"').next().unwrap_or("")
        } else {
            trimmed.split_whitespace().next().unwrap_or("")
        };
        let cleaned = raw_id.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned.to_string())
        }
    }

    fn find_chromium_pwa_icon(app_id: &str) -> Option<String> {
        let local_app_data = std::env::var_os("LOCALAPPDATA")?;
        let base = PathBuf::from(local_app_data);
        let user_data_roots = [
            base.join(r"BraveSoftware\Brave-Browser\User Data"),
            base.join(r"Google\Chrome\User Data"),
            base.join(r"Microsoft\Edge\User Data"),
            base.join(r"Chromium\User Data"),
            base.join(r"Vivaldi\User Data"),
        ];
        let folder_name = format!("_crx_{app_id}");
        let mut best: Option<(u64, u8, String)> = None;

        for root in user_data_roots {
            let Ok(entries) = std::fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.flatten() {
                let profile_dir = entry.path();
                if !profile_dir.is_dir() {
                    continue;
                }
                let p_name = profile_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if p_name != "default" && !p_name.starts_with("profile ") {
                    continue;
                }
                let crx_dir = profile_dir.join("Web Applications").join(&folder_name);
                if !crx_dir.is_dir() {
                    continue;
                }
                let mut stack = vec![crx_dir];
                while let Some(dir) = stack.pop() {
                    let Ok(files) = std::fs::read_dir(&dir) else {
                        continue;
                    };
                    for f in files.flatten() {
                        let p = f.path();
                        if p.is_dir() {
                            stack.push(p);
                            continue;
                        }
                        let ext = p
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|s| s.to_ascii_lowercase())
                            .unwrap_or_default();
                        let prio = match ext.as_str() {
                            "ico" => 2u8,
                            "png" => 1u8,
                            _ => continue,
                        };
                        let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
                        if sz == 0 {
                            continue;
                        }
                        let cand = (sz, prio, p.to_string_lossy().into_owned());
                        if best
                            .as_ref()
                            .map_or(true, |b| (cand.1, cand.0) > (b.1, b.0))
                        {
                            best = Some(cand);
                        }
                    }
                }
            }
        }
        best.map(|(_, _, path)| path)
    }

    fn is_browser_proxy_exe(path: &str) -> bool {
        let low = path.to_ascii_lowercase();
        low.ends_with("brave_proxy.exe")
            || low.ends_with("chrome_proxy.exe")
            || low.ends_with("msedge_proxy.exe")
            || low.ends_with("brave.exe")
            || low.ends_with("chrome.exe")
            || low.ends_with("msedge.exe")
    }

    fn read_utf16_cstr(bytes: &[u8]) -> String {
        let mut u16s = Vec::new();
        for c in bytes.chunks_exact(2) {
            let v = u16::from_le_bytes([c[0], c[1]]);
            if v == 0 {
                break;
            }
            u16s.push(v);
        }
        String::from_utf16_lossy(&u16s)
    }

    fn read_ansi_cstr(bytes: &[u8]) -> String {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }

    fn resolve_lnk_via_powershell(lnk_path: &str) -> (String, String, i32, String) {
        let quoted = lnk_path.replace('\'', "''");
        let cmd = format!(
            "$sc=(New-Object -ComObject WScript.Shell).CreateShortcut('{quoted}'); \
             Write-Output ($sc.TargetPath + '|' + $sc.IconLocation + '|' + $sc.Arguments)"
        );
        let out = Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if let Ok(o) = out {
            if o.status.success() {
                let text = String::from_utf8_lossy(&o.stdout);
                if let Some(line) = text.lines().last() {
                    let mut parts = line.splitn(3, '|');
                    let t = parts.next().unwrap_or("");
                    let il = parts.next().unwrap_or("");
                    let args = parts.next().unwrap_or("");
                    let (icon_src, icon_idx) = parse_icon_location_str(il);
                    return (expand_env_vars(t), icon_src, icon_idx, args.to_string());
                }
            }
        }
        (String::new(), String::new(), 0, String::new())
    }

    fn resolve_shortcut_icon_target(path_str: &str) -> (String, i32, Option<String>) {
        static CACHE: OnceLock<Mutex<HashMap<String, (String, i32, Option<String>)>>> =
            OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let key = path_str.to_ascii_lowercase();
        if let Ok(guard) = cache.lock() {
            if let Some(found) = guard.get(&key) {
                return found.clone();
            }
        }

        let mut final_src = expand_env_vars(path_str);
        let mut icon_idx = 0i32;
        let mut app_id: Option<String> = None;
        let low = final_src.to_ascii_lowercase();

        if low.ends_with(".url") {
            if let Ok(txt) = std::fs::read_to_string(&final_src) {
                let mut url_icon = String::new();
                for line in txt.lines() {
                    let l = line.trim();
                    if let Some(rest) = l
                        .strip_prefix("IconFile=")
                        .or_else(|| l.strip_prefix("iconfile="))
                    {
                        url_icon = expand_env_vars(rest);
                    } else if let Some(rest) = l
                        .strip_prefix("IconIndex=")
                        .or_else(|| l.strip_prefix("iconindex="))
                    {
                        icon_idx = rest.trim().parse::<i32>().unwrap_or(0);
                    }
                }
                if !url_icon.is_empty() && Path::new(&url_icon).exists() {
                    final_src = url_icon;
                }
            }
        } else if low.ends_with(".lnk") {
            let mut parsed = parse_lnk_binary(Path::new(&final_src)).unwrap_or_default();
            let has_usable_bin = (!parsed.1.is_empty() && Path::new(&parsed.1).exists())
                || (!parsed.0.is_empty() && Path::new(&parsed.0).exists());
            if !has_usable_bin || (is_browser_proxy_exe(&parsed.0) && parsed.3.is_empty()) {
                let ps = resolve_lnk_via_powershell(&final_src);
                if !ps.1.is_empty() || !ps.0.is_empty() || !ps.3.is_empty() {
                    if parsed.0.is_empty() {
                        parsed.0 = ps.0;
                    }
                    if parsed.1.is_empty() {
                        parsed.1 = ps.1;
                        parsed.2 = ps.2;
                    }
                    if parsed.3.is_empty() {
                        parsed.3 = ps.3;
                    }
                }
            }
            let (t_path, icon_loc, idx, cmd_args) = parsed;
            app_id = extract_app_id_from_args(&cmd_args);
            let pwa_icon = app_id.as_deref().and_then(find_chromium_pwa_icon);

            if !icon_loc.is_empty()
                && Path::new(&icon_loc).exists()
                && !is_browser_proxy_exe(&icon_loc)
            {
                final_src = icon_loc;
                icon_idx = idx;
            } else if let Some(pwa_path) = pwa_icon {
                final_src = pwa_path;
                icon_idx = 0;
            } else if !icon_loc.is_empty() && Path::new(&icon_loc).exists() {
                final_src = icon_loc;
                icon_idx = idx;
            } else if !t_path.is_empty() && Path::new(&t_path).exists() {
                final_src = t_path;
                icon_idx = 0;
            }
        }

        if !final_src.to_ascii_lowercase().starts_with("shell:") && !Path::new(&final_src).exists() {
            let win_dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
            for cand in [
                PathBuf::from(&win_dir).join(&final_src),
                PathBuf::from(&win_dir).join("System32").join(&final_src),
            ] {
                if cand.is_file() {
                    final_src = cand.to_string_lossy().into_owned();
                    break;
                }
            }
        }

        let res = (final_src, icon_idx, app_id);
        if let Ok(mut guard) = cache.lock() {
            guard.insert(key, res.clone());
        }
        res
    }

    unsafe fn hicon_to_rgba(hicon: HICON) -> Option<(u32, u32, Vec<u8>)> {
        if hicon.is_invalid() {
            return None;
        }
        let mut info = ICONINFO::default();
        if GetIconInfo(hicon, &mut info).is_err() {
            return None;
        }
        let color_bmp: HBITMAP = info.hbmColor;
        let mask_bmp: HBITMAP = info.hbmMask;

        let result = if !color_bmp.is_invalid() {
            let mut bmp = BITMAP::default();
            let got = GetObjectW(
                HGDIOBJ(color_bmp.0),
                size_of::<BITMAP>() as i32,
                Some(&mut bmp as *mut _ as *mut c_void),
            );
            if got > 0 && bmp.bmWidth > 0 && bmp.bmHeight > 0 {
                let w = bmp.bmWidth as usize;
                let h = bmp.bmHeight as usize;
                let mut pixels = vec![0u8; w * h * 4];
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bmp.bmWidth,
                    biHeight: -bmp.bmHeight, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: 0, // BI_RGB
                    ..Default::default()
                };
                let hdc = GetDC(HWND::default());
                let lines = GetDIBits(
                    hdc,
                    color_bmp,
                    0,
                    h as u32,
                    Some(pixels.as_mut_ptr() as *mut c_void),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                let _ = ReleaseDC(HWND::default(), hdc);

                if lines > 0 {
                    let mut has_alpha = false;
                    for px in pixels.chunks_exact_mut(4) {
                        px.swap(0, 2); // BGRA -> RGBA
                        if px[3] != 0 {
                            has_alpha = true;
                        }
                    }
                    if !has_alpha {
                        // Fall back to monochrome AND mask when the color bitmap has no alpha channel.
                        let mut applied_mask = false;
                        if !mask_bmp.is_invalid() {
                            let mut mbmp = BITMAP::default();
                            let mgot = GetObjectW(
                                HGDIOBJ(mask_bmp.0),
                                size_of::<BITMAP>() as i32,
                                Some(&mut mbmp as *mut _ as *mut c_void),
                            );
                            if mgot > 0 && mbmp.bmWidth == bmp.bmWidth && mbmp.bmHeight >= bmp.bmHeight {
                                let mut mask_pixels = vec![0u8; w * h * 4];
                                let mut mbmi = BITMAPINFO::default();
                                mbmi.bmiHeader = BITMAPINFOHEADER {
                                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                                    biWidth: mbmp.bmWidth,
                                    biHeight: -bmp.bmHeight,
                                    biPlanes: 1,
                                    biBitCount: 32,
                                    biCompression: 0,
                                    ..Default::default()
                                };
                                let mhdc = GetDC(HWND::default());
                                let mlines = GetDIBits(
                                    mhdc,
                                    mask_bmp,
                                    0,
                                    h as u32,
                                    Some(mask_pixels.as_mut_ptr() as *mut c_void),
                                    &mut mbmi,
                                    DIB_RGB_COLORS,
                                );
                                let _ = ReleaseDC(HWND::default(), mhdc);
                                if mlines > 0 {
                                    for i in 0..(w * h) {
                                        let m_white = mask_pixels[i * 4] > 127;
                                        pixels[i * 4 + 3] = if m_white { 0 } else { 255 };
                                    }
                                    applied_mask = true;
                                }
                            }
                        }
                        if !applied_mask {
                            for px in pixels.chunks_exact_mut(4) {
                                if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                                    px[3] = 255;
                                }
                            }
                        }
                    }
                    // Keep raw uncropped pixels so icon_pipeline performs geometry analysis accurately.
                    Some((w as u32, h as u32, pixels))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        if !color_bmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        }
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        }
        result
    }

    unsafe fn extract_via_image_list(
        icon_idx: i32,
        shil_size: i32,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let mut img_list: *mut c_void = std::ptr::null_mut();
        let hr = SHGetImageList(shil_size, &IID_IIMAGE_LIST, &mut img_list);
        if hr.is_err() || img_list.is_null() {
            return None;
        }
        let vtable = *(img_list as *const *const *const c_void);
        let release_fn: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*vtable.add(2));
        let get_icon_fn: unsafe extern "system" fn(
            *mut c_void,
            i32,
            u32,
            *mut HICON,
        ) -> HRESULT = std::mem::transmute(*vtable.add(10));

        let mut hicon = HICON::default();
        let mut out = None;
        if get_icon_fn(img_list, icon_idx, 0x0000_0001, &mut hicon).is_ok() && !hicon.is_invalid()
        {
            out = hicon_to_rgba(hicon);
            let _ = DestroyIcon(hicon);
        }
        let _ = release_fn(img_list);
        out
    }

    /// Windows `SHIL_JUMBO` / `SHDefExtractIconW` can return a 256x256 canvas with a legacy
    /// 32x32 or 48x48 icon pasted strictly into the top-left corner when no hi-res frame exists.
    /// Detect that exact pattern conservatively and crop the occupied square so small apps
    /// never shrink into an unreadable corner smudge, while leaving normal icons untouched.
    fn trim_jumbo_corner_trap(w: u32, h: u32, px: Vec<u8>) -> (u32, u32, Vec<u8>) {
        if w < 192 || h < 192 || px.len() != (w as usize) * (h as usize) * 4 {
            return (w, h, px);
        }
        let max_corner_x = w / 3;
        let max_corner_y = h / 3;
        let mut min_x = w;
        let mut min_y = h;
        let mut max_x = 0u32;
        let mut max_y = 0u32;
        let mut found = false;
        for y in 0..h {
            let row_off = (y * w * 4) as usize;
            for x in 0..w {
                if px[row_off + (x as usize) * 4 + 3] > 16 {
                    if x > max_corner_x || y > max_corner_y {
                        return (w, h, px);
                    }
                    found = true;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        if !found || min_x > 4 || min_y > 4 {
            return (w, h, px);
        }
        let side = (max_x.saturating_add(1)).max(max_y.saturating_add(1));
        if side < 16 || side > max_corner_x.max(max_corner_y) {
            return (w, h, px);
        }
        let cw = side.min(w);
        let ch = side.min(h);
        let mut cropped = vec![0u8; (cw as usize) * (ch as usize) * 4];
        let copy_bytes = (cw as usize) * 4;
        for y in 0..ch as usize {
            let src_start = y * (w as usize) * 4;
            let dst_start = y * copy_bytes;
            cropped[dst_start..dst_start + copy_bytes]
                .copy_from_slice(&px[src_start..src_start + copy_bytes]);
        }
        (cw, ch, cropped)
    }

    pub fn extract_file_icon_with_meta(
        target: &str,
    ) -> Option<(u32, u32, Vec<u8>, crate::icon_pipeline::IconSourceMeta)> {
        let (final_src, icon_index, app_id) = resolve_shortcut_icon_target(target);
        if final_src.is_empty() || final_src.to_ascii_lowercase().starts_with("steam://") {
            return None;
        }
        let meta = crate::icon_pipeline::IconSourceMeta::from_paths(target, &final_src, app_id);
        let low = final_src.to_ascii_lowercase();

        // Direct pure-Rust multi-frame .ico decode (picks highest-res clean frame, avoids shortcut badges).
        if low.ends_with(".ico") {
            if let Ok(bytes) = std::fs::read(&final_src) {
                if let Some((w, h, px)) = crate::icon_pipeline::decode_best_ico_frame(&bytes) {
                    return Some((w, h, px, meta));
                }
            }
        }

        if low.ends_with(".png")
            || low.ends_with(".jpg")
            || low.ends_with(".jpeg")
            || low.ends_with(".webp")
            || low.ends_with(".bmp")
        {
            if let Ok(img) = image::open(&final_src) {
                let resized = if img.width() > 256 || img.height() > 256 {
                    img.resize(256, 256, image::imageops::FilterType::Lanczos3)
                } else {
                    img
                };
                let rgba = resized.to_rgba8();
                return Some((rgba.width(), rgba.height(), rgba.into_raw(), meta));
            }
        }

        let wide = to_wide(&final_src);

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

            // 1) SHDefExtractIconW at 256x256 directly from resolved .exe / .ico / .dll
            let mut small_fallback: Option<(u32, u32, Vec<u8>)> = None;
            if low.ends_with(".exe") || low.ends_with(".ico") || low.ends_with(".dll") {
                let mut hicon = HICON::default();
                let hr = SHDefExtractIconW(
                    PCWSTR(wide.as_ptr()),
                    icon_index,
                    0,
                    Some(&mut hicon),
                    None,
                    256,
                );
                if hr.is_ok() && !hicon.is_invalid() {
                    let rgba = hicon_to_rgba(hicon);
                    let _ = DestroyIcon(hicon);
                    if let Some((w, h, px)) = rgba {
                        let (w, h, px) = trim_jumbo_corner_trap(w, h, px);
                        if w >= 96 && h >= 96 {
                            return Some((w, h, px, meta));
                        }
                        if w >= 32 && h >= 32 {
                            small_fallback = Some((w, h, px));
                        }
                    }
                }
            }

            // 2) shell:AppsFolder PIDL -> SHIL_JUMBO (256x256)
            if low.starts_with("shell:") {
                let mut pidl = std::ptr::null_mut();
                if SHParseDisplayName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>, &mut pidl, 0, None)
                    .is_ok()
                    && !pidl.is_null()
                {
                    let mut sfi = SHFILEINFOW::default();
                    let ok = SHGetFileInfoW(
                        PCWSTR(pidl as *const u16),
                        FILE_FLAGS_AND_ATTRIBUTES(0),
                        Some(&mut sfi),
                        size_of::<SHFILEINFOW>() as u32,
                        SHGFI_PIDL | SHGFI_SYSICONINDEX,
                    );
                    if ok != 0 {
                        if let Some((w, h, px)) = extract_via_image_list(sfi.iIcon, 4) {
                            let (w, h, px) = trim_jumbo_corner_trap(w, h, px);
                            CoTaskMemFree(Some(pidl as *const c_void));
                            return Some((w, h, px, meta));
                        }
                    }
                    let mut sfi2 = SHFILEINFOW::default();
                    let ok2 = SHGetFileInfoW(
                        PCWSTR(pidl as *const u16),
                        FILE_FLAGS_AND_ATTRIBUTES(0),
                        Some(&mut sfi2),
                        size_of::<SHFILEINFOW>() as u32,
                        SHGFI_PIDL | SHGFI_ICON | SHGFI_LARGEICON,
                    );
                    CoTaskMemFree(Some(pidl as *const c_void));
                    if ok2 != 0 && !sfi2.hIcon.is_invalid() {
                        let rgba = hicon_to_rgba(sfi2.hIcon);
                        let _ = DestroyIcon(sfi2.hIcon);
                        if let Some((w, h, px)) = rgba {
                            return Some((w, h, px, meta));
                        }
                    }
                }
            }

            // 3) System Image List (SHIL_JUMBO = 4 -> 256x256, then SHIL_EXTRALARGE = 2 -> 48x48)
            let mut sfi = SHFILEINFOW::default();
            let ok = SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut sfi),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_SYSICONINDEX,
            );
            if ok != 0 {
                if let Some((w, h, px)) = extract_via_image_list(sfi.iIcon, 4) {
                    let (w, h, px) = trim_jumbo_corner_trap(w, h, px);
                    if w >= 96 && h >= 96 {
                        return Some((w, h, px, meta));
                    }
                    if small_fallback.as_ref().map_or(true, |(bw, _, _)| w > *bw) {
                        small_fallback = Some((w, h, px));
                    }
                }
                if small_fallback.is_none() {
                    if let Some((w, h, px)) = extract_via_image_list(sfi.iIcon, 2) {
                        small_fallback = Some((w, h, px));
                    }
                }
            }

            if let Some((w, h, px)) = small_fallback {
                return Some((w, h, px, meta));
            }

            // 4) Last-resort standard shell icon
            let mut sfi_fallback = SHFILEINFOW::default();
            let ok_fb = SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut sfi_fallback),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            );
            if ok_fb != 0 && !sfi_fallback.hIcon.is_invalid() {
                let rgba = hicon_to_rgba(sfi_fallback.hIcon);
                let _ = DestroyIcon(sfi_fallback.hIcon);
                return rgba.map(|(w, h, px)| (w, h, px, meta));
            }
        }
        None
    }

    pub fn extract_file_icon_rgba(target: &str) -> Option<(u32, u32, Vec<u8>)> {
        extract_file_icon_with_meta(target).map(|(w, h, px, _)| (w, h, px))
    }

    pub fn extract_video_thumbnail_rgba(path: &str, max_side: i32) -> Option<(u32, u32, Vec<u8>)> {
        let cleaned = path.trim().trim_matches('"').replace('/', "\\");
        let cleaned_no_unc = cleaned.strip_prefix(r"\\?\").unwrap_or(&cleaned);
        if cleaned_no_unc.is_empty() || !Path::new(cleaned_no_unc).is_file() {
            return None;
        }
        let side = max_side.clamp(64, 640);
        let wide = to_wide(cleaned_no_unc);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
            let sz = SIZE { cx: side, cy: side };
            let hbmp = factory
                .GetImage(sz, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)
                .or_else(|_| factory.GetImage(sz, SIIGBF_RESIZETOFIT))
                .ok()?;
            if hbmp.is_invalid() {
                return None;
            }
            let mut bmp = BITMAP::default();
            let got = GetObjectW(
                HGDIOBJ(hbmp.0),
                size_of::<BITMAP>() as i32,
                Some(&mut bmp as *mut _ as *mut c_void),
            );
            let out = if got > 0 && bmp.bmWidth > 0 && bmp.bmHeight > 0 {
                let w = bmp.bmWidth as usize;
                let h = bmp.bmHeight as usize;
                let mut pixels = vec![0u8; w * h * 4];
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bmp.bmWidth,
                    biHeight: -bmp.bmHeight,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: 0,
                    ..Default::default()
                };
                let hdc = GetDC(HWND::default());
                let lines = GetDIBits(
                    hdc,
                    hbmp,
                    0,
                    h as u32,
                    Some(pixels.as_mut_ptr() as *mut c_void),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                let _ = ReleaseDC(HWND::default(), hdc);
                if lines > 0 {
                    for px in pixels.chunks_exact_mut(4) {
                        px.swap(0, 2);
                        px[3] = 255;
                    }
                    Some((w as u32, h as u32, pixels))
                } else {
                    None
                }
            } else {
                None
            };
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            out
        }
    }

    pub fn open_folder_in_explorer(dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        let op = to_wide("open");
        let target = to_wide(&dir.to_string_lossy());
        unsafe {
            let _ = ShellExecuteW(
                None,
                PCWSTR(op.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

#[cfg(not(windows))]
mod win_impl {
    use std::path::PathBuf;

    pub fn documents_dir() -> PathBuf {
        std::env::var_os("HOME")
            .map(|p| PathBuf::from(p).join("Documents"))
            .unwrap_or_else(|| PathBuf::from("."))
    }
    pub fn play_memory_wav(_bytes: &'static [u8]) {}
    pub fn acquire_single_instance() -> bool { true }
    pub fn trim_working_set() {}
    pub fn primary_monitor_pixel_size() -> [u32; 2] { [1920, 1080] }
    pub fn primary_monitor_overlay_bounds() -> Option<([f32; 2], [f32; 2])> { None }
    pub fn taskbar_work_insets_px() -> (i32, i32, i32, i32) { (0, 0, 0, 0) }
    pub fn apply_rounded_corners_by_title(_title: &str) -> bool { true }
    pub fn set_taskbar_visible(_visible: bool) {}
    pub fn sync_overlay_bottom_pin(_pin_bottom: bool) {}
    pub fn pin_overlay_to_bottom_now() {}
    pub fn set_desktop_icons_visible(_visible: bool) {}
    pub fn set_overlay_pill_region(_pill_rect_px: Option<[i32; 4]>, _corner_radius_px: i32) {}
    pub fn refresh_overlay_dwm_transparency() {}
    pub fn restore_desktop_icons_on_exit() {}
    pub fn start_tray(_ctx: eframe::egui::Context, _icon_rgba: Vec<u8>, _w: u32, _h: u32) {}
    pub fn stop_tray() {}
    pub fn take_tray_open_settings() -> bool { false }
    pub fn is_tray_exit_requested() -> bool { false }
    pub fn is_alt_tab_or_focus_churn() -> bool { false }
    pub fn desktop_in_front() -> bool { true }
    pub fn is_fullscreen_busy() -> bool { false }
    pub fn is_taskbar_autohide() -> bool { false }
    pub fn launch_target(target: &str) -> Result<(), String> {
        let _ = target;
        Ok(())
    }
    pub fn set_start_with_windows(_enabled: bool) -> Result<(), String> { Ok(()) }
    pub fn is_start_with_windows_enabled() -> bool { false }
    pub fn is_windows_dark_theme() -> bool { false }
    pub fn current_windows_desktop_backdrop() -> super::DesktopBackdropInfo {
        super::DesktopBackdropInfo {
            path: None,
            fit: super::WallpaperFit::Cover,
            tiled: false,
            bg_rgb: [14, 18, 26],
        }
    }
    pub fn current_windows_wallpaper_path() -> Option<PathBuf> { None }
    pub fn extract_file_icon_with_meta(
        _target: &str,
    ) -> Option<(u32, u32, Vec<u8>, crate::icon_pipeline::IconSourceMeta)> {
        None
    }
    pub fn extract_file_icon_rgba(_target: &str) -> Option<(u32, u32, Vec<u8>)> { None }
    pub fn extract_video_thumbnail_rgba(_path: &str, _max_side: i32) -> Option<(u32, u32, Vec<u8>)> { None }
    pub fn open_folder_in_explorer(_dir: &std::path::Path) {}
    pub fn persist_shortcut_in_koko(src_path: &str, _name: &str, _shortcuts_dir: &std::path::Path) -> String {
        src_path.trim().to_string()
    }
}

pub use win_impl::*;

pub fn discover_browsers() -> Vec<(String, String)> {
    let mut found = Vec::new();
    let candidates = [
        (
            "Brave",
            [
                r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
                r"C:\Program Files (x86)\BraveSoftware\Brave-Browser\Application\brave.exe",
            ],
        ),
        (
            "Microsoft Edge",
            [
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
                r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            ],
        ),
        (
            "Firefox",
            [
                r"C:\Program Files\Mozilla Firefox\firefox.exe",
                r"C:\Program Files (x86)\Mozilla Firefox\firefox.exe",
            ],
        ),
    ];
    for (name, paths) in candidates {
        if let Some(p) = paths.iter().find(|p| PathBuf::from(p).is_file()) {
            found.push((name.to_string(), (*p).to_string()));
        }
    }
    found
}
