use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PAD_UP: u16 = 0x0001;
pub const PAD_DOWN: u16 = 0x0002;
pub const PAD_LEFT: u16 = 0x0004;
pub const PAD_RIGHT: u16 = 0x0008;
pub const PAD_A: u16 = 0x1000;
pub const PAD_B: u16 = 0x2000;
pub const PAD_DIRECTIONS: u16 = PAD_UP | PAD_DOWN | PAD_LEFT | PAD_RIGHT;
const STICK_ON: i16 = 18_500;
const STICK_OFF: i16 = 11_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryStatus {
    pub wired: bool,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Default)]
struct PnpCache {
    pnp_percent: Option<u8>,
    pnp_wireless: bool,
    wgi_percent: Option<u8>,
    wgi_wired: bool,
    checked_at: Option<Instant>,
    scanning: bool,
}

pub struct XboxPad {
    slots: Vec<u32>,
    stick_dirs: [u16; 4],
    last_scan: Instant,
    cache: Arc<Mutex<PnpCache>>,
}

impl Default for XboxPad {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            stick_dirs: [0; 4],
            last_scan: Instant::now() - Duration::from_secs(5),
            cache: Arc::new(Mutex::new(PnpCache::default())),
        }
    }
}

impl XboxPad {
    pub fn read(&mut self) -> Option<u16> {
        #[cfg(windows)]
        {
            use windows::Win32::UI::Input::XboxController::{XInputGetState, XINPUT_STATE};

            if self.slots.is_empty() || self.last_scan.elapsed().as_secs_f32() >= 0.8 {
                if self.slots.is_empty() && self.last_scan.elapsed().as_secs_f32() < 0.8 {
                    return None;
                }
                self.last_scan = Instant::now();
                let mut found = Vec::new();
                let mut state = XINPUT_STATE::default();
                for slot in 0..4u32 {
                    if unsafe { XInputGetState(slot, &mut state) } == 0 {
                        found.push(slot);
                    }
                }
                self.slots = found;
            }

            if self.slots.is_empty() {
                if let Ok(mut guard) = self.cache.lock() {
                    *guard = PnpCache::default();
                }
                return None;
            }

            let mut held = 0u16;
            let mut alive = Vec::new();
            let mut state = XINPUT_STATE::default();
            for &slot in &self.slots {
                if unsafe { XInputGetState(slot, &mut state) } != 0 {
                    continue;
                }
                alive.push(slot);
                let pad = state.Gamepad;
                held |= pad.wButtons.0;
                let s_idx = (slot as usize).min(3);
                let prev_stick = self.stick_dirs[s_idx];
                let mut stick = 0u16;
                if (prev_stick & PAD_LEFT) != 0 {
                    if pad.sThumbLX < -STICK_OFF {
                        stick |= PAD_LEFT;
                    }
                } else if pad.sThumbLX < -STICK_ON {
                    stick |= PAD_LEFT;
                }
                if (prev_stick & PAD_RIGHT) != 0 {
                    if pad.sThumbLX > STICK_OFF {
                        stick |= PAD_RIGHT;
                    }
                } else if pad.sThumbLX > STICK_ON {
                    stick |= PAD_RIGHT;
                }
                if (prev_stick & PAD_UP) != 0 {
                    if pad.sThumbLY > STICK_OFF {
                        stick |= PAD_UP;
                    }
                } else if pad.sThumbLY > STICK_ON {
                    stick |= PAD_UP;
                }
                if (prev_stick & PAD_DOWN) != 0 {
                    if pad.sThumbLY < -STICK_OFF {
                        stick |= PAD_DOWN;
                    }
                } else if pad.sThumbLY < -STICK_ON {
                    stick |= PAD_DOWN;
                }
                self.stick_dirs[s_idx] = stick;
                held |= stick;
            }
            self.slots = alive;
            if self.slots.is_empty() {
                if let Ok(mut guard) = self.cache.lock() {
                    *guard = PnpCache::default();
                }
                None
            } else {
                Some(held)
            }
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn battery_scan_settled(&self) -> bool {
        self.cache
            .lock()
            .map(|c| c.checked_at.is_some() && !c.scanning)
            .unwrap_or(true)
    }

    fn trigger_pnp_scan(&self, allow_wgi: bool) {
        #[cfg(windows)]
        {
            let should_spawn = {
                let Ok(mut guard) = self.cache.lock() else {
                    return;
                };
                if guard.scanning {
                    return;
                }
                if let Some(t) = guard.checked_at {
                    if t.elapsed() < Duration::from_secs(60) {
                        return;
                    }
                }
                guard.scanning = true;
                true
            };
            if !should_spawn {
                return;
            }
            let cache = Arc::clone(&self.cache);
            std::thread::spawn(move || {
                let (pnp_pct, pnp_wireless) = win_batt::query_pnp_controller_info();
                let (wgi_pct, wgi_wired) = if pnp_pct.is_none() && allow_wgi {
                    win_batt::query_wgi_controller_battery()
                } else {
                    (None, false)
                };
                if let Ok(mut guard) = cache.lock() {
                    guard.pnp_percent = pnp_pct;
                    guard.pnp_wireless = pnp_wireless;
                    if pnp_pct.is_none() && allow_wgi {
                        guard.wgi_percent = wgi_pct;
                        guard.wgi_wired = wgi_wired;
                    }
                    guard.checked_at = Some(Instant::now());
                    guard.scanning = false;
                }
            });
        }
        #[cfg(not(windows))]
        {
            let _ = allow_wgi;
        }
    }

    pub fn battery_info(&self) -> Option<BatteryStatus> {
        #[cfg(windows)]
        {
            use windows::Win32::UI::Input::XboxController::{
                XInputGetBatteryInformation, XInputGetCapabilities, BATTERY_DEVTYPE_GAMEPAD,
                BATTERY_LEVEL_EMPTY, BATTERY_LEVEL_FULL, BATTERY_LEVEL_LOW, BATTERY_LEVEL_MEDIUM,
                BATTERY_TYPE_ALKALINE, BATTERY_TYPE_NIMH, BATTERY_TYPE_WIRED,
                XINPUT_BATTERY_INFORMATION, XINPUT_CAPABILITIES,
            };

            if self.slots.is_empty() {
                return None;
            }

            let mut xinput_wired = false;
            let mut xinput_wireless = false;
            let mut xinput_pct: Option<u8> = None;

            for &slot in &self.slots {
                let mut caps = XINPUT_CAPABILITIES::default();
                if unsafe { XInputGetCapabilities(slot, Default::default(), &mut caps) } == 0 {
                    // XINPUT_CAPS_WIRELESS = 0x0002
                    if (caps.Flags.0 & 0x0002) != 0 {
                        xinput_wireless = true;
                    }
                }
                let mut batt = XINPUT_BATTERY_INFORMATION::default();
                if unsafe {
                    XInputGetBatteryInformation(slot, BATTERY_DEVTYPE_GAMEPAD, &mut batt)
                } == 0
                {
                    if (batt.BatteryType == BATTERY_TYPE_ALKALINE
                        || batt.BatteryType == BATTERY_TYPE_NIMH)
                        && xinput_pct.is_none()
                    {
                        let pct = match batt.BatteryLevel {
                            l if l == BATTERY_LEVEL_EMPTY => 5,
                            l if l == BATTERY_LEVEL_LOW => 25,
                            l if l == BATTERY_LEVEL_MEDIUM => 65,
                            l if l == BATTERY_LEVEL_FULL => 100,
                            _ => 80,
                        };
                        xinput_pct = Some(pct);
                    } else if batt.BatteryType == BATTERY_TYPE_WIRED {
                        xinput_wired = true;
                    }
                }
            }

            // Trigger PnP SetupAPI + WinRT Windows.Gaming.Input fallback scan in background.
            // Wireless 2.4GHz dongles & third-party adapters often misreport BATTERY_TYPE_WIRED in legacy XInput!
            self.trigger_pnp_scan(xinput_pct.is_none());

            let (pnp_pct, pnp_wireless, wgi_pct, wgi_wired, scanned_once) =
                if let Ok(guard) = self.cache.lock() {
                    (
                        guard.pnp_percent,
                        guard.pnp_wireless,
                        guard.wgi_percent,
                        guard.wgi_wired,
                        guard.checked_at.is_some(),
                    )
                } else {
                    (None, false, None, false, true)
                };

            if let Some(pct) = pnp_pct {
                return Some(BatteryStatus {
                    wired: false,
                    percent: Some(pct),
                });
            }
            if let Some(pct) = wgi_pct {
                return Some(BatteryStatus {
                    wired: false,
                    percent: Some(pct),
                });
            }
            if let Some(pct) = xinput_pct {
                return Some(BatteryStatus {
                    wired: false,
                    percent: Some(pct),
                });
            }
            if xinput_wireless || pnp_wireless {
                return Some(BatteryStatus {
                    wired: false,
                    percent: None,
                });
            }
            if (xinput_wired || wgi_wired) && scanned_once {
                return Some(BatteryStatus {
                    wired: true,
                    percent: None,
                });
            }
            None
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

#[cfg(windows)]
mod win_batt {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use windows::core::GUID;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DIGCF_PRESENT: u32 = 0x0000_0002;
    const DIGCF_ALLCLASSES: u32 = 0x0000_0004;

    #[repr(C)]
    struct DevPropKey {
        fmtid: GUID,
        pid: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SpDevInfoData {
        cb_size: u32,
        class_guid: GUID,
        dev_inst: u32,
        reserved: usize,
    }

    impl Default for SpDevInfoData {
        fn default() -> Self {
            Self {
                cb_size: size_of::<Self>() as u32,
                class_guid: GUID::zeroed(),
                dev_inst: 0,
                reserved: 0,
            }
        }
    }

    #[link(name = "setupapi")]
    extern "system" {
        fn SetupDiGetClassDevsW(
            class_guid: *const GUID,
            enumerator: *const u16,
            hwnd_parent: *mut c_void,
            flags: u32,
        ) -> *mut c_void;
        fn SetupDiEnumDeviceInfo(
            device_info_set: *mut c_void,
            member_index: u32,
            device_info_data: *mut SpDevInfoData,
        ) -> i32;
        fn SetupDiGetDevicePropertyW(
            device_info_set: *mut c_void,
            device_info_data: *const SpDevInfoData,
            property_key: *const DevPropKey,
            property_type: *mut u32,
            property_buffer: *mut u8,
            property_buffer_size: u32,
            required_size: *mut u32,
            flags: u32,
        ) -> i32;
        fn SetupDiGetDeviceInstanceIdW(
            device_info_set: *mut c_void,
            device_info_data: *const SpDevInfoData,
            device_instance_id: *mut u16,
            device_instance_id_size: u32,
            required_size: *mut u32,
        ) -> i32;
        fn SetupDiDestroyDeviceInfoList(device_info_set: *mut c_void) -> i32;
    }

    fn key(a: u32, b: u16, c: u16, d: [u8; 8], pid: u32) -> DevPropKey {
        DevPropKey {
            fmtid: GUID::from_values(a, b, c, d),
            pid,
        }
    }

    unsafe fn read_str_prop(
        hdev: *mut c_void,
        dev_data: &SpDevInfoData,
        prop_key: &DevPropKey,
        multi: bool,
    ) -> String {
        let mut prop_type = 0u32;
        let mut req = 0u32;
        let mut buf = [0u16; 512];
        let ok = SetupDiGetDevicePropertyW(
            hdev,
            dev_data,
            prop_key,
            &mut prop_type,
            buf.as_mut_ptr() as *mut u8,
            (buf.len() * 2) as u32,
            &mut req,
            0,
        );
        if ok == 0 || req == 0 {
            return String::new();
        }
        let u16_len = (req as usize / 2).min(buf.len());
        if multi {
            let parts: Vec<String> = buf[..u16_len]
                .split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .collect();
            parts.join(" ")
        } else {
            let end = buf[..u16_len].iter().position(|&c| c == 0).unwrap_or(u16_len);
            String::from_utf16_lossy(&buf[..end]).trim().to_string()
        }
    }

    unsafe fn read_batt_prop(
        hdev: *mut c_void,
        dev_data: &SpDevInfoData,
        key_battery: &DevPropKey,
    ) -> Option<u8> {
        let mut prop_type = 0u32;
        let mut req = 0u32;
        let mut buf = [0u8; 16];
        let ok = SetupDiGetDevicePropertyW(
            hdev,
            dev_data,
            key_battery,
            &mut prop_type,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut req,
            0,
        );
        if ok == 0 || req == 0 {
            return None;
        }
        let val = match req {
            1 => u32::from(buf[0]),
            2 => u32::from(u16::from_le_bytes([buf[0], buf[1]])),
            r if r >= 4 => u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
            _ => u32::from(buf[0]),
        };
        if val <= 100 {
            Some(val as u8)
        } else {
            None
        }
    }

    pub fn query_pnp_controller_info() -> (Option<u8>, bool) {
        unsafe {
            let hdev = SetupDiGetClassDevsW(
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_ALLCLASSES,
            );
            let invalid = (-1isize) as *mut c_void;
            if hdev.is_null() || hdev == invalid {
                return (None, false);
            }

            let key_battery = key(
                0x104EA319,
                0x6EE2,
                0x4701,
                [0xBD, 0x47, 0x8D, 0xDB, 0xF4, 0x25, 0xBB, 0xE5],
                2,
            );
            let key_desc = key(
                0xA45C254E,
                0xDF1C,
                0x4EFD,
                [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
                2,
            );
            let key_hwids = key(
                0xA45C254E,
                0xDF1C,
                0x4EFD,
                [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
                3,
            );
            let key_compatids = key(
                0xA45C254E,
                0xDF1C,
                0x4EFD,
                [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
                4,
            );
            let key_friendly = key(
                0xA45C254E,
                0xDF1C,
                0x4EFD,
                [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
                14,
            );
            let key_enum = key(
                0xA45C254E,
                0xDF1C,
                0x4EFD,
                [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
                24,
            );
            let key_parent = key(
                0x4340A6C5,
                0x93FA,
                0x4706,
                [0x97, 0x2C, 0x7B, 0x64, 0x80, 0x08, 0xA5, 0xA7],
                8,
            );

            let mut devices: HashMap<String, (String, String)> = HashMap::new();
            let mut children: HashMap<String, Vec<String>> = HashMap::new();
            let mut candidates: Vec<(String, u8)> = Vec::new();

            let mut idx = 0u32;
            let mut dev_data = SpDevInfoData::default();
            let mut id_buf = [0u16; 512];
            let mut id_req = 0u32;

            while SetupDiEnumDeviceInfo(hdev, idx, &mut dev_data) != 0 {
                idx += 1;
                if SetupDiGetDeviceInstanceIdW(
                    hdev,
                    &dev_data,
                    id_buf.as_mut_ptr(),
                    id_buf.len() as u32,
                    &mut id_req,
                ) == 0
                {
                    continue;
                }
                let len = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
                let inst_id = String::from_utf16_lossy(&id_buf[..len])
                    .trim()
                    .to_ascii_uppercase();
                if inst_id.is_empty() {
                    continue;
                }
                let label = [
                    read_str_prop(hdev, &dev_data, &key_friendly, false),
                    read_str_prop(hdev, &dev_data, &key_desc, false),
                    read_str_prop(hdev, &dev_data, &key_hwids, true),
                    read_str_prop(hdev, &dev_data, &key_compatids, true),
                    read_str_prop(hdev, &dev_data, &key_enum, false),
                    inst_id.clone(),
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();

                let parent = read_str_prop(hdev, &dev_data, &key_parent, false)
                    .to_ascii_uppercase();
                devices.insert(inst_id.clone(), (label, parent.clone()));
                if !parent.is_empty() {
                    children.entry(parent).or_default().push(inst_id.clone());
                }
                if let Some(pct) = read_batt_prop(hdev, &dev_data, &key_battery) {
                    candidates.push((inst_id, pct));
                }
            }

            let _ = SetupDiDestroyDeviceInfoList(hdev);

            let include_kw = [
                "xbox",
                "wireless controller",
                "gamepad",
                "joystick",
                "xinput",
                "xboxgip",
                "xusb",
                "dualsense",
                "dualshock",
                "controller",
                "mando",
                "controlador",
                "controladora",
                "dispositivo de juego",
                "juegos",
                "hid_device_system_game",
                "hid_device_up:0001_u:0005",
                "hid_device_up:0001_u:0004",
                "ig_00",
                "ig_01",
                "ig_02",
                "ig_03",
            ];
            let exclude_kw = [
                "headset",
                "headphone",
                "earbud",
                "audio",
                "speaker",
                "microphone",
                "mouse",
                "keyboard",
                "trackpad",
                "stylus",
                "pen",
                "auricular",
                "micrófono",
                "altavoz",
                "ratón",
                "teclado",
            ];
            let wireless_kw = [
                "wireless",
                "dongle",
                "receiver",
                "adapter",
                "2.4g",
                "bluetooth",
                "bthle",
                "bthenum",
                "xboxgip",
                "inalámbrico",
                "inalambrico",
                "receptor",
                "adaptador",
                "pid_02fe",
                "pid_02e6",
                "pid_02ff",
                "pid_0719",
                "pid_0291",
                "pid_02a9",
            ];

            let collect_context = |start_id: &str| -> String {
                let mut texts = Vec::new();
                let mut cur = start_id.to_string();
                for _ in 0..4 {
                    if let Some((lbl, par)) = devices.get(&cur) {
                        texts.push(lbl.clone());
                        cur = par.clone();
                    } else {
                        break;
                    }
                }
                if let Some((_, start_par)) = devices.get(start_id) {
                    if let Some(sibs) = children.get(start_par) {
                        for sib in sibs {
                            if sib != start_id {
                                if let Some((lbl, _)) = devices.get(sib) {
                                    texts.push(lbl.clone());
                                }
                            }
                        }
                    }
                }
                if let Some(chs) = children.get(start_id) {
                    for ch in chs {
                        if let Some((lbl, _)) = devices.get(ch) {
                            texts.push(lbl.clone());
                        }
                    }
                }
                texts.join(" ")
            };

            let mut found_pct = None;
            for (inst_id, pct) in candidates {
                let combined = collect_context(&inst_id);
                if exclude_kw.iter().any(|bad| combined.contains(bad)) {
                    continue;
                }
                if include_kw.iter().any(|good| combined.contains(good)) {
                    found_pct = Some(pct);
                    break;
                }
            }

            let mut is_wireless = false;
            for (inst_id, (label, _)) in &devices {
                if exclude_kw.iter().any(|bad| label.contains(bad)) {
                    continue;
                }
                if include_kw.iter().any(|good| label.contains(good)) {
                    let ctx = collect_context(inst_id);
                    if !exclude_kw.iter().any(|bad| ctx.contains(bad))
                        && wireless_kw.iter().any(|w| ctx.contains(w))
                    {
                        is_wireless = true;
                        break;
                    }
                }
            }

            (found_pct, is_wireless)
        }
    }

    pub fn query_wgi_controller_battery() -> (Option<u8>, bool) {
        let script = concat!(
            "$ErrorActionPreference='SilentlyContinue';",
            "Add-Type -AssemblyName System.Runtime.WindowsRuntime | Out-Null;",
            "$null=[Windows.Gaming.Input.Gamepad,Windows.Gaming.Input,ContentType=WindowsRuntime];",
            "$null=[Windows.Devices.Power.BatteryReport,Windows.Devices.Power,ContentType=WindowsRuntime];",
            "$null=[Windows.Gaming.Input.Gamepad]::Gamepads;",
            "Start-Sleep -Milliseconds 140;",
            "foreach($p in [Windows.Gaming.Input.Gamepad]::Gamepads){",
            "$r=$p.TryGetBatteryReport();",
            "if($r -and $r.FullChargeCapacityInMilliwattHours -and $r.RemainingCapacityInMilliwattHours -ne $null){",
            "$pct=[int][Math]::Round(($r.RemainingCapacityInMilliwattHours/$r.FullChargeCapacityInMilliwattHours)*100);",
            "Write-Output \"$pct,$([int]$r.Status)\";break",
            "}}"
        );
        let out = Command::new("powershell.exe")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if let Ok(o) = out {
            let stdout = String::from_utf8_lossy(&o.stdout);
            if let Some(last) = stdout.lines().rfind(|l| !l.trim().is_empty()) {
                if let Some((a, b)) = last.trim().split_once(',') {
                    if let (Ok(pct), Ok(status)) = (a.parse::<i32>(), b.parse::<i32>()) {
                        if status == 0 {
                            return (None, true);
                        }
                        return (Some(pct.clamp(0, 100) as u8), false);
                    }
                }
            }
        }
        (None, false)
    }
}
