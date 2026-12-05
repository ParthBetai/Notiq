//! Tiny synth: renders the original Web-Audio tones into a WAV in memory and plays it with PlaySoundW.
use std::sync::Mutex;

const RATE: f32 = 22050.0;

#[derive(Clone, Copy)]
pub enum Wave {
    Sine,
    Square,
    Triangle,
}

/// (from Hz, to Hz, duration s, volume, delay s)
type Note = (f32, f32, f32, f32, f32);

fn osc(w: Wave, phase: f32) -> f32 {
    let p = phase.fract();
    match w {
        Wave::Sine => (p * std::f32::consts::TAU).sin(),
        Wave::Square => if p < 0.5 { 1.0 } else { -1.0 },
        Wave::Triangle => 4.0 * (p - 0.5).abs() - 1.0,
    }
}

fn render(notes: &[Note], wave: Wave, attack: f32, gain: f32) -> Vec<f32> {
    let end = notes.iter().map(|n| n.4 + n.2).fold(0.0, f32::max) + 0.02;
    let mut buf = vec![0f32; (end * RATE) as usize];
    for &(from, to, dur, vol, delay) in notes {
        let start = (delay * RATE) as usize;
        let len = (dur * RATE) as usize;
        let mut phase = 0.0f32;
        for i in 0..len {
            let t = i as f32 / RATE;
            // exponential frequency ramp from -> to over the note
            let f = from * (to / from).powf(t / dur);
            phase += f / RATE;
            // envelope: 0.0001 -> vol (attack), then exponential decay to 0.0001 at dur
            let env = if t < attack {
                vol * (t / attack)
            } else {
                vol * (0.0001f32 / vol).powf((t - attack) / (dur - attack).max(0.001))
            };
            if let Some(s) = buf.get_mut(start + i) {
                *s += osc(wave, phase) * env * gain;
            }
        }
    }
    buf
}

fn wav(samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + data_len as usize);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes()); // PCM
    v.extend_from_slice(&1u16.to_le_bytes()); // mono
    v.extend_from_slice(&(RATE as u32).to_le_bytes());
    v.extend_from_slice(&((RATE as u32) * 2).to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        // Web Audio volumes are tiny (0.01–0.03); scale up so they are audible at a normal level
        let x = (s * 18.0).clamp(-1.0, 1.0);
        v.extend_from_slice(&((x * 32767.0) as i16).to_le_bytes());
    }
    v
}

static PLAYING: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn play(samples: Vec<f32>) {
    use windows::core::PCWSTR;
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    let mut guard = PLAYING.lock().unwrap();
    *guard = wav(&samples); // buffer must outlive the async playback: kept until the next sound replaces it
    unsafe {
        let _ = PlaySoundW(PCWSTR(guard.as_ptr() as *const u16), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

/// UI tones (volume-scaled). `volume` 0..1; 0 = silent.
pub fn tone(name: &str, volume: f32) {
    if volume <= 0.0 {
        return;
    }
    let notes: &[Note] = match name {
        "intro" => &[(340.0, 540.0, 0.12, 0.022, 0.0), (540.0, 740.0, 0.16, 0.018, 0.10)],
        "peek" => &[(350.0, 520.0, 0.07, 0.011, 0.0)],
        "open" => &[(310.0, 570.0, 0.12, 0.017, 0.0)],
        "close" => &[(510.0, 290.0, 0.11, 0.015, 0.0)],
        "click" => &[(630.0, 430.0, 0.055, 0.015, 0.0)],
        "angry" => &[(160.0, 95.0, 0.17, 0.025, 0.0)],
        "dizzy" => &[(430.0, 760.0, 0.19, 0.021, 0.0)],
        _ => return,
    };
    play(render(notes, Wave::Sine, 0.01, volume * 1.4));
}

/// Traffic-light chimes with a sound pack: klassiek/Classic, 8bit, soft, bells.
pub fn chime(kind: &str, pack: &str) {
    let (wave, pvol, pitch, len) = match pack {
        "8bit" => (Wave::Square, 0.45, 1.0, 0.8),
        "soft" => (Wave::Sine, 0.55, 0.75, 1.4),
        "bells" => (Wave::Triangle, 0.9, 2.0, 1.8),
        _ => (Wave::Sine, 1.0, 1.0, 1.0),
    };
    let arp = |fs: &[f32], up: f32, dur: f32, vol: f32, step: f32| -> Vec<Note> {
        fs.iter().enumerate().map(|(i, &f)| (f, f * up, dur, vol, i as f32 * step)).collect()
    };
    let notes: Vec<Note> = match kind {
        "done" => vec![(660.0, 880.0, 0.12, 0.02, 0.0), (880.0, 1320.0, 0.18, 0.018, 0.12)],
        "question" => vec![(520.0, 600.0, 0.09, 0.018, 0.0), (600.0, 820.0, 0.14, 0.016, 0.1)],
        "error" => vec![(300.0, 220.0, 0.18, 0.022, 0.0), (220.0, 160.0, 0.22, 0.02, 0.16)],
        "party" => arp(&[523.0, 659.0, 784.0, 1047.0], 1.01, 0.12, 0.016, 0.09),
        "warn" => vec![(440.0, 440.0, 0.1, 0.02, 0.0), (440.0, 440.0, 0.1, 0.02, 0.18)],
        "hello" => arp(&[392.0, 523.0, 659.0, 784.0], 1.02, 0.1, 0.014, 0.07),
        "pop" => vec![(700.0, 1100.0, 0.06, 0.012, 0.0)],
        "badge" => arp(&[784.0, 988.0, 1175.0, 1568.0], 1.01, 0.1, 0.014, 0.06),
        "yum" => vec![(500.0, 760.0, 0.08, 0.016, 0.0), (760.0, 620.0, 0.08, 0.014, 0.09)],
        "send" => vec![(480.0, 960.0, 0.07, 0.011, 0.0)],
        "reply" => vec![(880.0, 1175.0, 0.08, 0.012, 0.0), (1175.0, 1568.0, 0.12, 0.01, 0.08)],
        "fix" => arp(&[523.0, 659.0, 784.0, 1047.0, 1319.0], 1.01, 0.13, 0.015, 0.075),
        _ => return,
    };
    let notes: Vec<Note> = notes.into_iter().map(|(a, b, d, v, at)| (a * pitch, b * pitch, d * len, v * pvol, at * len)).collect();
    play(render(&notes, wave, 0.012, 1.0));
}

/// Nova's voice: "hi~" / "bye-bye~" chirps (sine + a little triangle overtone).
pub fn voice(kind: &str, volume: f32) {
    if volume <= 0.0 {
        return;
    }
    let notes: &[Note] = match kind {
        "hi" => &[(760.0, 1180.0, 0.09, 0.055, 0.0), (1180.0, 1580.0, 0.2, 0.055, 0.085)],
        "bye" => &[(1180.0, 940.0, 0.11, 0.055, 0.0), (1080.0, 640.0, 0.26, 0.055, 0.17)],
        _ => return,
    };
    let mut a = render(notes, Wave::Sine, 0.015, volume * 0.5);
    let over: Vec<Note> = notes.iter().map(|&(f, t, d, v, at)| (f * 2.0, t * 2.0, d, v * 0.18, at)).collect();
    let b = render(&over, Wave::Triangle, 0.015, volume * 0.5);
    for (x, y) in a.iter_mut().zip(b) {
        *x += y;
    }
    play(a);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wav_header_and_length() {
        let s = render(&[(440.0, 440.0, 0.1, 0.02, 0.0)], Wave::Sine, 0.01, 1.0);
        let w = wav(&s);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(w.len(), 44 + s.len() * 2);
        assert!(s.iter().any(|x| x.abs() > 0.001));
    }
}
