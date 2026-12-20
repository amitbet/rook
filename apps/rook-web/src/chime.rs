//! A sound the page makes itself: a short two-note chime, synthesized
//! here and handed to the content resolver as `rbxasset://sounds/rook/
//! chime.wav` (rook-content's `own_files`), so the sample world has a
//! sound to play with nothing fetched and nothing of Roblox's shipped.

use std::f32::consts::TAU;

/// Where the chime is under `rbxasset://`.
pub const PATH: &str = "sounds/rook/chime.wav";

const RATE: u32 = 44_100;

/// The chime as a 16-bit mono WAV file.
pub fn wav() -> Vec<u8> {
    let seconds = 0.45;
    let count = (seconds * RATE as f32) as usize;
    let mut samples = Vec::with_capacity(count);
    for i in 0..count {
        let t = i as f32 / RATE as f32;
        // Two notes a fifth apart, the second starting 80 ms in, each
        // fading out.
        let note = |freq: f32, start: f32| {
            let t = t - start;
            if t < 0.0 {
                0.0
            } else {
                (TAU * freq * t).sin() * (-t * 9.0).exp() * (t * 400.0).min(1.0)
            }
        };
        let s = 0.35 * note(880.0, 0.0) + 0.3 * note(1318.5, 0.08);
        samples.push((s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16);
    }
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Hand the chime to the content resolver.
pub fn install() {
    rook_content::resolver::own_files::add_own_file(PATH, wav().into());
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_as_a_sound() {
        let audio = rook_content::decode::audio::Audio::decode(&super::wav()).expect("a WAV");
        assert!(audio.seconds() > 0.4, "{}", audio.seconds());
    }
}
