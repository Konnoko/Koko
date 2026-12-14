use std::f32::consts::PI;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundKind {
    Connect,
    GameMove,
}

struct ToneLayer {
    start_ms: f32,
    f0: f32,
    f1: f32,
    dur_ms: f32,
    amp: f32,
    h2: f32,
    h3: f32,
    decay: f32,
}

fn synthesize_wav(total_ms: f32, layers: &[ToneLayer]) -> Vec<u8> {
    let rate = 44_100u32;
    let rate_f = rate as f32;
    let total_n = ((rate_f * total_ms) / 1000.0).max(1.0) as usize;
    let mut buf = vec![0.0f32; total_n];

    for layer in layers {
        let s_idx = ((rate_f * layer.start_ms) / 1000.0).max(0.0) as usize;
        let n = ((rate_f * layer.dur_ms) / 1000.0).max(1.0) as usize;
        let attack = (rate_f * 0.0055).max(1.0);
        let mut phase = 0.0f32;

        for i in 0..n {
            let idx = s_idx + i;
            if idx >= total_n {
                break;
            }
            let t = i as f32 / n as f32;
            let freq = layer.f0 + (layer.f1 - layer.f0) * t.powf(0.7);
            phase += 2.0 * PI * freq / rate_f;
            let env_in = (0.5 * PI * ((i as f32) / attack).min(1.0)).sin();
            let env_out = (-layer.decay * t).exp() * (1.0 - t.powf(2.6));
            let wave = phase.sin()
                + layer.h2 * (2.0 * phase).sin()
                + layer.h3 * (3.0 * phase).sin();
            buf[idx] += wave * env_in * env_out * layer.amp;
        }
    }

    let data_bytes = (buf.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());

    for s in buf {
        let clamped = s.clamp(-0.92, 0.92);
        let sample = (clamped * 32767.0) as i16;
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

static CONNECT_WAV: OnceLock<Vec<u8>> = OnceLock::new();
static MOVE_WAV: OnceLock<Vec<u8>> = OnceLock::new();

pub fn wav_bytes(kind: SoundKind) -> &'static [u8] {
    match kind {
        SoundKind::Connect => CONNECT_WAV.get_or_init(|| {
            // Reconstructed warm Xbox-inspired D5 -> A5 -> D6 chime + sub bloom
            synthesize_wav(
                460.0,
                &[
                    ToneLayer { start_ms: 0.0,   f0: 587.33,  f1: 587.33,  dur_ms: 240.0, amp: 0.25, h2: 0.14, h3: 0.04, decay: 4.2 },
                    ToneLayer { start_ms: 55.0,  f0: 880.00,  f1: 880.00,  dur_ms: 270.0, amp: 0.26, h2: 0.16, h3: 0.05, decay: 4.0 },
                    ToneLayer { start_ms: 115.0, f0: 1174.66, f1: 1174.66, dur_ms: 340.0, amp: 0.30, h2: 0.18, h3: 0.04, decay: 3.6 },
                    ToneLayer { start_ms: 115.0, f0: 293.66,  f1: 293.66,  dur_ms: 260.0, amp: 0.11, h2: 0.05, h3: 0.00, decay: 4.5 },
                ],
            )
        }),
        SoundKind::GameMove => MOVE_WAV.get_or_init(|| {
            // Reconstructed crisp low-mid dashboard focus thock
            synthesize_wav(
                64.0,
                &[
                    ToneLayer { start_ms: 0.0, f0: 330.0, f1: 165.0, dur_ms: 52.0, amp: 0.34, h2: 0.08, h3: 0.00, decay: 7.2 },
                    ToneLayer { start_ms: 0.0, f0: 960.0, f1: 680.0, dur_ms: 18.0, amp: 0.12, h2: 0.04, h3: 0.00, decay: 9.0 },
                ],
            )
        }),
    }
}

pub fn play_sound(kind: SoundKind) {
    let bytes = wav_bytes(kind);
    crate::windows_api::play_memory_wav(bytes);
}
