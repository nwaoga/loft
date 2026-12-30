//! The parts of speech handling that need no device: what counts as silence,
//! WAV in memory, and tidying what the recogniser returns.

/// Everything is captured as mono 16-bit at the recogniser's rate.
pub const SAMPLE_RATE: u32 = 16_000;

/// Shorter than this is a slip of the finger, not a question.
const MIN_SAMPLES: usize = SAMPLE_RATE as usize * 3 / 10;
/// 100 ms, the stretch whose loudness is judged.
const WINDOW: usize = SAMPLE_RATE as usize / 10;
/// About -46 dBFS. The recogniser invents words ("you") for silence and hiss,
/// so audio that never gets louder than this is not sent to it.
const SILENCE_RMS: f32 = 0.005;

/// Root mean square of `samples`, 0..1.
pub fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64 / 32768.0).powi(2)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// Too short or too quiet to hold speech.
pub fn is_silent(samples: &[i16]) -> bool {
    samples.len() < MIN_SAMPLES || samples.chunks(WINDOW).all(|w| rms(w) < SILENCE_RMS)
}

/// How tall the level bars stand, 0..1. Speech sits low on a linear scale,
/// hence the square root.
pub fn level(samples: &[i16]) -> f32 {
    (rms(samples) * 4.0).min(1.0).sqrt()
}

/// `samples` as a WAV file in memory.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// The recogniser's output as one line, with its notes about sounds
/// (`[BLANK_AUDIO]`, `(coughs)`) removed. Empty when nothing intelligible
/// is left, including the words it is known to invent for noise.
pub fn clean_transcript(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut depth = 0u32;
    for c in raw.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => text.push(c),
            _ => {}
        }
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let bare: String = text.chars().filter(|c| c.is_alphanumeric() || *c == ' ').collect::<String>().to_lowercase();
    if matches!(bare.trim(), "" | "you" | "thank you" | "thanks for watching") {
        return String::new();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amplitude: i16, seconds: f32) -> Vec<i16> {
        (0..(SAMPLE_RATE as f32 * seconds) as usize).map(|n| if n % 40 < 20 { amplitude } else { -amplitude }).collect()
    }

    #[test]
    fn silence_hiss_and_slips_are_not_speech() {
        assert!(is_silent(&[]));
        assert!(is_silent(&tone(0, 2.0)));
        assert!(is_silent(&tone(100, 2.0))); // hiss
        assert!(is_silent(&tone(8000, 0.1))); // a click of the button
        assert!(!is_silent(&tone(2000, 1.0)));
    }

    #[test]
    fn a_word_in_a_long_quiet_recording_still_counts() {
        let mut samples = tone(0, 5.0);
        samples.extend(tone(3000, 0.4));
        assert!(!is_silent(&samples));
    }

    #[test]
    fn the_wav_header_describes_the_samples() {
        let bytes = wav(&[1, -1, 2]);
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), SAMPLE_RATE);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 6);
        assert_eq!(bytes.len(), 50);
    }

    #[test]
    fn notes_and_inventions_are_not_questions() {
        assert_eq!(clean_transcript("\n What if the till is offline?\n"), "What if the till is offline?");
        assert_eq!(clean_transcript(" [BLANK_AUDIO]\n"), "");
        assert_eq!(clean_transcript(" (keyboard clicking) When are\n the points added?"), "When are the points added?");
        assert_eq!(clean_transcript(" you\n"), "");
        assert_eq!(clean_transcript(" Thank you."), "");
        assert_eq!(clean_transcript(" Do you open on Sunday?"), "Do you open on Sunday?");
    }
}
