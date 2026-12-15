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

pub struct XboxPad {
    slots: Vec<u32>,
    stick_dirs: [u16; 4],
    last_scan: Instant,
}

impl Default for XboxPad {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            stick_dirs: [0; 4],
            last_scan: Instant::now() - Duration::from_secs(5),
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
}
