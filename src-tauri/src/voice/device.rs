//! The microphone. Windows only for now: elsewhere Voice says it is not
//! available. Sound stays in memory.

#[cfg(windows)]
pub use windows::{microphone_problem, Recording};

#[cfg(not(windows))]
pub use other::{microphone_problem, Recording};

/// Longest recording; the microphone is closed when it is reached.
pub const MAX_SECONDS: usize = 30;

/// Why capturing stopped without being asked to.
pub const LIMIT: &str = "limit";
pub const LOST: &str = "lost";

#[cfg(windows)]
mod windows {
    use std::mem::{size_of, zeroed};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Media::Audio::*;
    use windows_sys::Win32::Media::MMSYSERR_NOERROR;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    use super::{LIMIT, LOST, MAX_SECONDS};
    use crate::voice::audio::{self, SAMPLE_RATE};

    /// 50 ms per buffer: the level is reported about twenty times a second.
    const BUFFER: usize = SAMPLE_RATE as usize / 20;
    const BUFFERS: usize = 8;
    /// No sound at all for this long: the device is gone, or the computer slept.
    const STALL: Duration = Duration::from_secs(2);

    const DENIED: &str = "Windows is blocking the microphone. Turn it on in Settings > Privacy & security > Microphone, \
including access for desktop apps.";

    fn denied(root: windows_sys::Win32::System::Registry::HKEY, key: &str) -> bool {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (key, name) = (wide(key), wide("Value"));
        let mut value = [0u16; 16];
        let mut bytes = size_of::<[u16; 16]>() as u32;
        // SAFETY: the buffers outlive the call and `bytes` is their size.
        let status = unsafe {
            RegGetValueW(root, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), value.as_mut_ptr().cast(), &mut bytes)
        };
        status == 0 && String::from_utf16_lossy(&value).trim_end_matches('\0') == "Deny"
    }

    /// Why the microphone cannot be used, without opening it.
    pub fn microphone_problem() -> Option<String> {
        const CONSENT: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
        let blocked = denied(HKEY_LOCAL_MACHINE, CONSENT)
            || denied(HKEY_CURRENT_USER, CONSENT)
            || denied(HKEY_CURRENT_USER, &format!(r"{CONSENT}\NonPackaged"));
        if blocked {
            return Some(DENIED.into());
        }
        // SAFETY: takes no arguments.
        (unsafe { waveInGetNumDevs() } == 0).then(|| "No microphone was found. Connect one and try again.".into())
    }

    /// A recording in progress. Dropping it closes the microphone.
    pub struct Recording {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<Result<Vec<i16>, String>>>,
    }

    impl Recording {
        /// Open the default input and start capturing. Blocks until it is
        /// capturing. `on_ended` is told if it stops by itself.
        pub fn start(
            on_level: impl FnMut(f32) + Send + 'static,
            on_ended: impl FnOnce(&'static str) + Send + 'static,
        ) -> Result<Self, String> {
            let stop = Arc::new(AtomicBool::new(false));
            let (opened, ready) = mpsc::channel();
            let flag = stop.clone();
            let thread = std::thread::spawn(move || record(&flag, opened, on_level, on_ended));
            match ready.recv() {
                Ok(Ok(())) => Ok(Self { stop, thread: Some(thread) }),
                Ok(Err(e)) => Err(e),
                Err(_) => Err("The microphone could not be opened.".into()),
            }
        }

        /// Close the microphone and hand over what was heard.
        pub fn finish(mut self) -> Result<Vec<i16>, String> {
            self.stop.store(true, Ordering::SeqCst);
            let thread = self.thread.take().ok_or("Nothing was recorded.")?;
            thread.join().map_err(|_| "Recording failed.".to_string())?
        }
    }

    impl Drop for Recording {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn record(
        stop: &AtomicBool,
        opened: mpsc::Sender<Result<(), String>>,
        mut on_level: impl FnMut(f32),
        on_ended: impl FnOnce(&'static str),
    ) -> Result<Vec<i16>, String> {
        let limit = SAMPLE_RATE as usize * MAX_SECONDS;
        let mut heard: Vec<i16> = Vec::new();
        let mut ended = None;
        // SAFETY: the headers and buffers are allocated before they are handed
        // to Windows, never moved afterwards, and freed only after
        // `waveInReset` has returned every one of them.
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut device: HWAVEIN = zeroed();
            // The mapper converts from whatever the default input records at.
            if waveInOpen(&mut device, WAVE_MAPPER, &format, event as usize, 0, CALLBACK_EVENT) != MMSYSERR_NOERROR {
                CloseHandle(event);
                let why = microphone_problem().unwrap_or_else(|| "The microphone could not be opened.".into());
                let _ = opened.send(Err(why));
                return Err("not opened".into());
            }
            let header = size_of::<WAVEHDR>() as u32;
            let mut samples = vec![[0i16; BUFFER]; BUFFERS];
            let mut headers: Vec<WAVEHDR> = (0..BUFFERS).map(|_| zeroed()).collect();
            let mut ok = true;
            for (h, buffer) in headers.iter_mut().zip(samples.iter_mut()) {
                h.lpData = buffer.as_mut_ptr().cast();
                h.dwBufferLength = (BUFFER * 2) as u32;
                ok &= waveInPrepareHeader(device, h, header) == MMSYSERR_NOERROR;
                ok &= waveInAddBuffer(device, h, header) == MMSYSERR_NOERROR;
            }
            ok = ok && waveInStart(device) == MMSYSERR_NOERROR;
            let _ = opened.send(if ok { Ok(()) } else { Err("The microphone could not be started.".into()) });

            let mut next = 0;
            let mut last = Instant::now();
            while ok && !stop.load(Ordering::SeqCst) && ended.is_none() {
                WaitForSingleObject(event, 20);
                // Buffers come back in the order they were given.
                while std::ptr::addr_of!(headers[next].dwFlags).read_unaligned() & WHDR_DONE != 0 && ended.is_none() {
                    let got = headers[next].dwBytesRecorded as usize / 2;
                    let chunk = &samples[next][..got.min(BUFFER)];
                    heard.extend_from_slice(&chunk[..chunk.len().min(limit - heard.len())]);
                    on_level(audio::level(chunk));
                    last = Instant::now();
                    if heard.len() >= limit {
                        ended = Some(LIMIT);
                    } else if waveInAddBuffer(device, &mut headers[next], header) != MMSYSERR_NOERROR {
                        ended = Some(LOST);
                    }
                    next = (next + 1) % BUFFERS;
                }
                if ended.is_none() && last.elapsed() > STALL {
                    ended = Some(LOST);
                }
            }
            // What is in the part-filled buffer is the end of the last word.
            waveInReset(device);
            if ended.is_none() {
                for n in 0..BUFFERS {
                    let h = &headers[(next + n) % BUFFERS];
                    let got = (h.dwBytesRecorded as usize / 2).min(BUFFER);
                    heard.extend_from_slice(&samples[(next + n) % BUFFERS][..got.min(limit.saturating_sub(heard.len()))]);
                }
            }
            for h in headers.iter_mut() {
                waveInUnprepareHeader(device, h, header);
            }
            waveInClose(device);
            CloseHandle(event);
        }
        if let Some(why) = ended {
            if !stop.load(Ordering::SeqCst) {
                on_ended(why);
            }
        }
        match ended {
            Some(LOST) => Err("The microphone stopped responding. Check that it is still connected.".into()),
            _ => Ok(heard),
        }
    }
}

#[cfg(not(windows))]
mod other {
    const UNAVAILABLE: &str = "Voice is only available on Windows so far.";

    pub fn microphone_problem() -> Option<String> {
        Some(UNAVAILABLE.into())
    }

    pub struct Recording;

    impl Recording {
        pub fn start(
            _on_level: impl FnMut(f32) + Send + 'static,
            _on_ended: impl FnOnce(&'static str) + Send + 'static,
        ) -> Result<Self, String> {
            Err(UNAVAILABLE.into())
        }

        pub fn finish(self) -> Result<Vec<i16>, String> {
            Err(UNAVAILABLE.into())
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// Opens the default microphone for a second and discards what it hears.
    #[test]
    #[ignore = "uses the microphone"]
    fn the_microphone_delivers_sound_and_closes() {
        let levels = Arc::new(AtomicUsize::new(0));
        let seen = levels.clone();
        let recording = Recording::start(
            move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
            },
            |why| panic!("capture ended by itself: {why}"),
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let samples = recording.finish().unwrap();
        println!("{} samples, {} level reports, rms {:.4}", samples.len(), levels.load(Ordering::SeqCst), crate::voice::audio::rms(&samples));
        assert!((12_000..=20_000).contains(&samples.len()));
        // Dropping an unfinished recording closes the device too.
        drop(Recording::start(|_| {}, |_| {}).unwrap());
    }
}
