//! Speaking: the voices Windows has installed (they work offline), rendered to
//! memory and played through `waveOut`, so that Stop drops what is queued at
//! once. There is no cloud voice to fall back to.

#[cfg(windows)]
pub use windows_voice::{synthesize, voice_problem, Playback};

#[cfg(not(windows))]
pub use other::{synthesize, voice_problem, Playback};

/// The samples of a PCM WAV file and how to play them.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Wave<'a> {
    pub channels: u16,
    pub rate: u32,
    pub bits: u16,
    pub data: &'a [u8],
}

/// Read the `fmt ` and `data` chunks. `None` for anything but plain PCM.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_wav(bytes: &[u8]) -> Option<Wave<'_>> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |b: &[u8], n: usize| b.get(n..n + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
    let u32_at = |b: &[u8], n: usize| b.get(n..n + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    let (mut at, mut format) = (12, None);
    while at + 8 <= bytes.len() {
        let size = u32_at(bytes, at + 4)? as usize;
        let body = &bytes[at + 8..bytes.len().min(at + 8 + size)];
        match &bytes[at..at + 4] {
            b"fmt " if u16_at(body, 0)? == 1 => format = Some((u16_at(body, 2)?, u32_at(body, 4)?, u16_at(body, 14)?)),
            b"data" => {
                let (channels, rate, bits) = format?;
                return Some(Wave { channels, rate, bits, data: body });
            }
            _ => {}
        }
        at += 8 + size + (size & 1); // chunks start on even offsets
    }
    None
}

#[cfg(windows)]
mod windows_voice {
    use std::mem::{size_of, zeroed};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, SystemTime};

    use windows::core::HSTRING;
    use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceInformation};
    use windows::Storage::Streams::DataReader;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Media::Audio::*;
    use windows_sys::Win32::Media::MMSYSERR_NOERROR;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    use super::parse_wav;

    const NO_VOICE: &str = "No offline English voice is installed. Add one in Settings > Time & language > Speech.";

    fn english(voice: &VoiceInformation) -> bool {
        voice.Language().is_ok_and(|l| l.to_string().to_ascii_lowercase().starts_with("en"))
    }

    /// Windows' default voice if it speaks English, else the first that does.
    fn pick_voice() -> windows::core::Result<Option<VoiceInformation>> {
        let default = SpeechSynthesizer::DefaultVoice()?;
        if english(&default) {
            return Ok(Some(default));
        }
        Ok(SpeechSynthesizer::AllVoices()?.into_iter().find(english))
    }

    /// Why answers cannot be read aloud, if they cannot.
    pub fn voice_problem() -> Option<String> {
        match pick_voice() {
            Ok(Some(_)) => None,
            _ => Some(NO_VOICE.into()),
        }
    }

    /// `text` as a WAV file in memory. Blocks while it is rendered.
    pub fn synthesize(text: &str) -> Result<Vec<u8>, String> {
        let voice = pick_voice().ok().flatten().ok_or(NO_VOICE)?;
        let render = || -> windows::core::Result<Vec<u8>> {
            let synthesizer = SpeechSynthesizer::new()?;
            synthesizer.SetVoice(&voice)?;
            let stream = synthesizer.SynthesizeTextToStreamAsync(&HSTRING::from(text))?.join()?;
            let size = stream.Size()? as u32;
            let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
            reader.LoadAsync(size)?.join()?;
            let mut bytes = vec![0; size as usize];
            reader.ReadBytes(&mut bytes)?;
            Ok(bytes)
        };
        render().map_err(|e| format!("The answer could not be turned into speech ({}).", e.message()))
    }

    /// Where a playback has got to. The lock is held while the audio is queued,
    /// so that Stop either prevents that or knows there is sound to flush.
    #[derive(Default)]
    struct Progress {
        stop: bool,
        queued: bool,
    }

    /// Audio being played. Dropping it stops the sound and closes the device.
    pub struct Playback {
        progress: Arc<Mutex<Progress>>,
        thread: Option<JoinHandle<()>>,
    }

    impl Playback {
        /// Start playing. `done` is told how it ended: played out, stopped, or
        /// what went wrong.
        pub fn start(wav: Vec<u8>, done: impl FnOnce(Result<(), String>) + Send + 'static) -> Self {
            let progress = Arc::new(Mutex::new(Progress::default()));
            let shared = progress.clone();
            let thread = std::thread::spawn(move || done(play(&wav, &shared)));
            Self { progress, thread: Some(thread) }
        }
    }

    impl Drop for Playback {
        fn drop(&mut self) {
            let queued = {
                let mut progress = self.progress.lock().unwrap();
                progress.stop = true;
                progress.queued
            };
            // Opening a device can take most of a second. With nothing queued
            // there is nothing to wait for: the thread sees `stop` and closes.
            if let Some(thread) = self.thread.take().filter(|_| queued) {
                let _ = thread.join();
            }
        }
    }

    fn play(wav: &[u8], progress: &Mutex<Progress>) -> Result<(), String> {
        let wave = parse_wav(wav).ok_or("The speech audio could not be read.")?;
        let block = wave.channels * wave.bits / 8;
        // SAFETY: the header and the samples (`wav` is borrowed for the whole
        // call) stay put until `waveOutReset` has returned them.
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: wave.channels,
                nSamplesPerSec: wave.rate,
                nAvgBytesPerSec: wave.rate * block as u32,
                nBlockAlign: block,
                wBitsPerSample: wave.bits,
                cbSize: 0,
            };
            let mut device: HWAVEOUT = zeroed();
            if waveOutOpen(&mut device, WAVE_MAPPER, &format, event as usize, 0, CALLBACK_EVENT) != MMSYSERR_NOERROR {
                CloseHandle(event);
                return Err("No speaker or headphones could be opened.".into());
            }
            let size = size_of::<WAVEHDR>() as u32;
            let mut header: WAVEHDR = zeroed();
            header.lpData = wave.data.as_ptr() as *mut u8;
            header.dwBufferLength = wave.data.len() as u32;
            let prepared = waveOutPrepareHeader(device, &mut header, size) == MMSYSERR_NOERROR;
            let (stopped, queued) = {
                let mut progress = progress.lock().unwrap();
                progress.queued = prepared && !progress.stop && waveOutWrite(device, &mut header, size) == MMSYSERR_NOERROR;
                (progress.stop, progress.queued)
            };

            // How long it should take, with room to spare: a device that goes
            // away never reports that it has finished.
            let length = Duration::from_secs_f64(wave.data.len() as f64 / (wave.rate * block as u32) as f64);
            let started = SystemTime::now();
            let mut lost = !stopped && !queued;
            while queued && !lost && !progress.lock().unwrap().stop && std::ptr::addr_of!(header.dwFlags).read_unaligned() & WHDR_DONE == 0 {
                WaitForSingleObject(event, 20);
                // Wall-clock time, so that waking from sleep ends it too.
                lost = started.elapsed().is_ok_and(|t| t > length + Duration::from_secs(5));
            }
            waveOutReset(device);
            waveOutUnprepareHeader(device, &mut header, size);
            waveOutClose(device);
            CloseHandle(event);
            if lost {
                return Err("Playback stopped. Check the speaker or headphones.".into());
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod other {
    const UNAVAILABLE: &str = "Voice is only available on Windows so far.";

    pub fn voice_problem() -> Option<String> {
        Some(UNAVAILABLE.into())
    }

    pub fn synthesize(_text: &str) -> Result<Vec<u8>, String> {
        Err(UNAVAILABLE.into())
    }

    pub struct Playback;

    impl Playback {
        pub fn start(_wav: Vec<u8>, done: impl FnOnce(Result<(), String>) + Send + 'static) -> Self {
            done(Err(UNAVAILABLE.into()));
            Self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wav_is_read_past_chunks_it_does_not_need() {
        let mut bytes = crate::voice::audio::wav(&[1, 2, 3]);
        // An odd-sized chunk, with its pad byte, between `fmt ` and `data`.
        bytes.splice(36..36, *b"junk\x01\x00\x00\x00x\x00");
        let wave = parse_wav(&bytes).unwrap();
        assert_eq!((wave.channels, wave.rate, wave.bits, wave.data.len()), (1, 16_000, 16, 6));
        assert!(parse_wav(b"not audio").is_none());
        assert!(parse_wav(&bytes[..30]).is_none());
    }

    /// Renders speech with an installed voice and plays silence of the same
    /// shape, so nothing is heard, then stops it half way.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs an installed voice and opens the speaker"]
    fn a_voice_renders_and_playback_stops_at_once() {
        use std::time::{Duration, Instant};
        let spoken = synthesize("Sales are queued locally, and points are added when the connection returns.").unwrap();
        let wave = parse_wav(&spoken).unwrap();
        assert!(wave.data.len() > wave.rate as usize * 4, "more than two seconds");

        let mut silent = spoken.clone();
        let from = silent.len() - wave.data.len();
        silent[from..].fill(0);
        // At once, while the device is still opening, and once it is playing.
        for after in [0, 1500] {
            let (ended, end) = std::sync::mpsc::channel();
            let playing = Playback::start(silent.clone(), move |r| ended.send(r).unwrap());
            std::thread::sleep(Duration::from_millis(after));
            assert!(end.try_recv().is_err(), "still going");
            let asked = Instant::now();
            drop(playing);
            println!("stopped after {after} ms in {:?}", asked.elapsed());
            assert!(asked.elapsed() < Duration::from_millis(250));
            assert_eq!(end.recv().unwrap(), Ok(()));
        }

        let started = Instant::now();
        let (ended, end) = std::sync::mpsc::channel();
        let playing = Playback::start(silent, move |r| ended.send(r).unwrap());
        assert_eq!(end.recv().unwrap(), Ok(()));
        println!("played out in {:?}", started.elapsed());
        drop(playing);
    }
}
