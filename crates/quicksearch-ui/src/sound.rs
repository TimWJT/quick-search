//! Short, soft UI sounds (the same tones as the Mouse Settings app): sine sweeps made in code
//! and played from memory, so there are no sound files to ship.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT, SND_NOSTOP};
use windows::core::PCWSTR;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Sfx {
    /// The mouse moved onto something clickable.
    Hover,
    Click,
    /// A page, tab or type filter changed.
    Tab,
    /// Something was turned on, saved or opened.
    Bind,
    Undo,
    /// Something was removed or reset.
    Del,
    /// A step: arrow keys, a slider.
    Tick,
}

const RATE: u32 = 44_100;

/// One tone: (start Hz, end Hz, seconds, loudness, delay in seconds).
type Tone = (f32, f32, f32, f32, f32);

fn tones(s: Sfx) -> &'static [Tone] {
    match s {
        Sfx::Hover => &[(300.0, 235.0, 0.024, 0.014, 0.0)],
        Sfx::Click => &[(280.0, 155.0, 0.028, 0.036, 0.0)],
        Sfx::Tab => &[(260.0, 325.0, 0.036, 0.028, 0.0)],
        Sfx::Bind => &[(340.0, 250.0, 0.045, 0.036, 0.0)],
        Sfx::Undo => &[(330.0, 270.0, 0.036, 0.028, 0.0), (250.0, 210.0, 0.048, 0.026, 0.03)],
        Sfx::Del => &[(170.0, 105.0, 0.055, 0.04, 0.0)],
        Sfx::Tick => &[(410.0, 310.0, 0.015, 0.016, 0.0)],
    }
}

/// A mono 16-bit WAV of `s` at `volume` (10–100; 60 is the tones' own loudness).
pub fn wav(s: Sfx, volume: u32) -> Vec<u8> {
    let parts = tones(s);
    let len = parts.iter().map(|t| t.4 + t.2 + 0.01).fold(0.0, f32::max);
    let n = (len * RATE as f32) as usize;
    let mut buf = vec![0f32; n];
    let scale = volume as f32 / 60.0;
    for &(f1, f2, dur, vol, delay) in parts {
        let start = (delay * RATE as f32) as usize;
        let count = (dur * RATE as f32) as usize;
        let peak = (vol * scale).max(0.0002);
        let mut phase = 0f32;
        for i in 0..count {
            let t = i as f32 / RATE as f32;
            // Frequency glides exponentially from f1 to f2.
            let f = f1 * (f2.max(40.0) / f1).powf(t / dur);
            phase += std::f32::consts::TAU * f / RATE as f32;
            // 4 ms fade in, then an exponential fade to silence.
            let g = if t < 0.004 { 0.0001 + (peak - 0.0001) * t / 0.004 } else { peak * (0.0001 / peak).powf((t - 0.004) / (dur - 0.004)) };
            if let Some(x) = buf.get_mut(start + i) {
                *x += phase.sin() * g;
            }
        }
    }
    let data: Vec<u8> = buf.iter().flat_map(|x| ((x.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

/// Made sounds, by (sound, volume).
type Cache = HashMap<(Sfx, u32), Box<[u8]>>;

thread_local! {
    /// Made sounds stay alive here: Windows plays them from this memory.
    static CACHE: RefCell<Cache> = RefCell::new(HashMap::new());
    static LAST: RefCell<HashMap<Sfx, Instant>> = RefCell::new(HashMap::new());
}

/// Plays `s`. Hover and tick sounds are skipped when they come too fast or while another
/// sound plays.
pub fn play(s: Sfx, volume: u32) {
    let gap_ms = match s {
        Sfx::Hover => 65,
        Sfx::Tick => 38,
        _ => 0,
    };
    if gap_ms > 0 {
        let too_soon = LAST.with(|l| {
            let mut l = l.borrow_mut();
            let soon = l.get(&s).is_some_and(|t| t.elapsed().as_millis() < gap_ms);
            if !soon {
                l.insert(s, Instant::now());
            }
            soon
        });
        if too_soon {
            return;
        }
    }
    let volume = volume.clamp(10, 100);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let bytes = c.entry((s, volume)).or_insert_with(|| wav(s, volume).into_boxed_slice());
        let mut flags = SND_MEMORY | SND_ASYNC | SND_NODEFAULT;
        if gap_ms > 0 {
            flags |= SND_NOSTOP;
        }
        unsafe {
            let _ = PlaySoundW(PCWSTR(bytes.as_ptr() as *const u16), None, flags);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_is_well_formed() {
        let w = wav(Sfx::Undo, 60);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize, w.len() - 8);
        let data_len = u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize;
        assert_eq!(data_len, w.len() - 44);
        // Two tones, the second starting 30 ms in: about 88 ms of sound.
        assert!((3500..4500).contains(&(data_len / 2)));
        let loudest = w[44..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs()).max().unwrap();
        assert!(loudest > 500 && loudest < 3000, "{loudest}");
    }
}
