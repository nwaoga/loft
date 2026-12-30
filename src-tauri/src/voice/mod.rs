//! Voice: push-to-talk capture, local recognition and speaking. The commands here are
//! the native half of `VoiceAdapter` (src/lib/voice/types.ts). Raw audio
//! stays in this module, nothing said or heard is logged or stored, and no
//! speech process runs unless the user has just asked for one.

mod assets;
mod audio;
mod device;
mod speech;
mod stt;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use device::Recording;
use speech::Playback;

/// Tells a turn's work to stop.
#[derive(Default)]
pub struct Cancel {
    flag: AtomicBool,
    notify: tokio::sync::Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Resolves once `cancel` has been called.
    pub async fn cancelled(&self) {
        let notified = self.notify.notified();
        if !self.is_cancelled() {
            notified.await;
        }
    }
}

/// The one turn that may hold the microphone or the speaker.
struct Turn {
    id: String,
    cancel: Arc<Cancel>,
    recording: Option<Recording>,
    playback: Option<Playback>,
}

pub struct Voice {
    dir: PathBuf,
    turn: Mutex<Option<Turn>>,
    installing: AtomicBool,
    install_cancel: AtomicBool,
}

impl Voice {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, turn: Mutex::new(None), installing: AtomicBool::new(false), install_cancel: AtomicBool::new(false) }
    }

    /// Make `id` the current turn, ending whatever the last one held.
    fn begin(&self, id: &str) -> Arc<Cancel> {
        let cancel = Arc::new(Cancel::default());
        let previous = self.turn.lock().unwrap().replace(Turn { id: id.into(), cancel: cancel.clone(), recording: None, playback: None });
        end(previous);
        cancel
    }

    /// Release the turn called `id`; any other turn is left alone.
    fn cancel(&self, id: &str) {
        let mut turn = self.turn.lock().unwrap();
        let ended = if turn.as_ref().is_some_and(|t| t.id == id) { turn.take() } else { None };
        drop(turn);
        end(ended);
    }

    /// Release the microphone and the speaker, whoever holds them.
    pub fn cancel_all(&self) {
        let ended = self.turn.lock().unwrap().take();
        end(ended);
    }
}

fn end(turn: Option<Turn>) {
    if let Some(turn) = turn {
        turn.cancel.cancel();
        drop(turn.recording); // closes the microphone
        drop(turn.playback); // flushes what is queued and closes the speaker
    }
}

#[derive(Serialize)]
pub struct Status {
    /// As in types.ts, except "off", which the UI decides by itself.
    readiness: &'static str,
    reason: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Assets {
    installed: bool,
    installing: bool,
    download_bytes: u64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Level {
    turn_id: String,
    amplitude: f32,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Ended {
    turn_id: String,
    /// "limit" or "lost".
    why: &'static str,
}

#[tauri::command]
pub fn voice_status(voice: State<Voice>) -> Status {
    let status = |readiness, reason: String| Status { readiness, reason };
    if cfg!(not(windows)) {
        status("unavailable", device::microphone_problem().unwrap_or_default())
    } else if !assets::installed(&voice.dir) {
        status("missing-assets", "Speech files are not installed yet. Install them in Settings.".into())
    } else if let Some(problem) = device::microphone_problem() {
        status("unavailable", problem)
    } else if let Some(problem) = speech::voice_problem() {
        // Asking out loud still works; only the spoken reply is missing.
        status("ready", format!("Ready to listen. {problem}"))
    } else {
        status("ready", String::new())
    }
}

#[tauri::command]
pub fn voice_assets(voice: State<Voice>) -> Assets {
    Assets {
        installed: assets::installed(&voice.dir),
        installing: voice.installing.load(Ordering::SeqCst),
        download_bytes: assets::download_bytes(),
    }
}

/// Download the speech files. Emits `voice:install` with (received, total).
#[tauri::command]
pub async fn voice_install(app: AppHandle) -> Result<(), String> {
    let voice = app.state::<Voice>();
    if cfg!(not(windows)) {
        return Err("Voice is only available on Windows so far.".into());
    }
    if voice.installing.swap(true, Ordering::SeqCst) {
        return Err("The speech files are already being installed.".into());
    }
    voice.install_cancel.store(false, Ordering::SeqCst);
    let cancel = || app.state::<Voice>().install_cancel.load(Ordering::SeqCst);
    let mut percent = u64::MAX;
    let result = assets::install(&voice.dir, &cancel, |received, total| {
        let now = received * 100 / total.max(1);
        if now != percent {
            percent = now;
            let _ = app.emit("voice:install", (received, total));
        }
    })
    .await;
    voice.installing.store(false, Ordering::SeqCst);
    result
}

#[tauri::command]
pub fn voice_cancel_install(voice: State<Voice>) {
    voice.install_cancel.store(true, Ordering::SeqCst);
}

/// Open the microphone for a turn. Resolves once it is capturing. Emits
/// `voice:level` while it is, and `voice:ended` if it stops by itself.
#[tauri::command]
pub async fn voice_start_capture(app: AppHandle, turn_id: String) -> Result<(), String> {
    let voice = app.state::<Voice>();
    if !assets::installed(&voice.dir) {
        return Err("Speech files are not installed.".into());
    }
    if let Some(problem) = device::microphone_problem() {
        return Err(problem);
    }
    let cancel = voice.begin(&turn_id);
    let (level_app, level_id) = (app.clone(), turn_id.clone());
    let (end_app, end_id) = (app.clone(), turn_id.clone());
    let recording = tokio::task::spawn_blocking(move || {
        Recording::start(
            move |amplitude| {
                let _ = level_app.emit("voice:level", Level { turn_id: level_id.clone(), amplitude });
            },
            move |why| {
                let _ = end_app.emit("voice:ended", Ended { turn_id: end_id, why });
            },
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut turn = voice.turn.lock().unwrap();
    match turn.as_mut() {
        Some(t) if t.id == turn_id && !cancel.is_cancelled() => {
            t.recording = Some(recording);
            Ok(())
        }
        // Stopped while the microphone was opening: close it again.
        _ => Err("Cancelled.".into()),
    }
}

/// Close the microphone, then recognise. "" for silence.
#[tauri::command]
pub async fn voice_finish_capture(voice: State<'_, Voice>, turn_id: String) -> Result<String, String> {
    let taken = {
        let mut turn = voice.turn.lock().unwrap();
        turn.as_mut().filter(|t| t.id == turn_id).and_then(|t| Some((t.recording.take()?, t.cancel.clone())))
    };
    let Some((recording, cancel)) = taken else {
        return Err("That recording has ended.".into());
    };
    let samples = tokio::task::spawn_blocking(move || recording.finish()).await.map_err(|e| e.to_string())??;
    stt::transcribe(&voice.dir, samples, &cancel).await
}

/// Read `text` aloud. Resolves when it has been said, or was cancelled.
#[tauri::command]
pub async fn voice_speak(voice: State<'_, Voice>, turn_id: String, text: String) -> Result<(), String> {
    let cancel = voice.begin(&turn_id);
    let wav = tokio::task::spawn_blocking(move || speech::synthesize(&text)).await.map_err(|e| e.to_string())?;
    let (done, finished) = tokio::sync::oneshot::channel();
    {
        let mut turn = voice.turn.lock().unwrap();
        // Stopped while the speech was being rendered: stay quiet.
        let Some(turn) = turn.as_mut().filter(|t| t.id == turn_id && !cancel.is_cancelled()) else {
            return Ok(());
        };
        turn.playback = Some(Playback::start(wav?, move |result| {
            let _ = done.send(result);
        }));
    }
    let result = finished.await.unwrap_or(Ok(()));
    voice.cancel(&turn_id); // done with the speaker
    result
}

/// Let go of the microphone and speaker when the computer goes to sleep.
#[cfg(windows)]
pub fn watch_suspend(app: AppHandle) {
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Power::{PowerRegisterSuspendResumeNotification, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS};
    use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMSUSPEND};

    static APP: OnceLock<AppHandle> = OnceLock::new();

    unsafe extern "system" fn notified(_context: *const c_void, kind: u32, _setting: *const c_void) -> u32 {
        if let (PBT_APMSUSPEND, Some(app)) = (kind, APP.get()) {
            app.state::<Voice>().cancel_all();
            let _ = app.emit("voice:suspended", ());
        }
        0
    }

    if APP.set(app).is_err() {
        return;
    }
    let parameters = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(notified), Context: std::ptr::null_mut() };
    let mut registration: *mut c_void = std::ptr::null_mut();
    // SAFETY: with DEVICE_NOTIFY_CALLBACK the "recipient" is a pointer to the
    // parameters, which the call copies; `notified` lives for ever.
    let result = unsafe {
        PowerRegisterSuspendResumeNotification(
            DEVICE_NOTIFY_CALLBACK,
            HANDLE(&parameters as *const _ as *mut c_void),
            &mut registration,
        )
    };
    if result.is_err() {
        eprintln!("Loft: suspend notifications are unavailable ({result:?})");
    }
}

/// Release whatever the turn holds. Safe to call twice, or for an old turn.
#[tauri::command]
pub fn voice_cancel(voice: State<Voice>, turn_id: String) {
    voice.cancel(&turn_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_is_idempotent_and_spares_other_turns() {
        let voice = Voice::new(PathBuf::from("unused"));
        let first = voice.begin("a");
        let second = voice.begin("b");
        assert!(first.is_cancelled(), "a new turn ends the one before");
        voice.cancel("a");
        assert!(!second.is_cancelled(), "a late cancel of an old turn");
        voice.cancel("b");
        voice.cancel("b");
        assert!(second.is_cancelled());
        assert!(voice.turn.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn a_waiter_hears_a_cancel_whenever_it_comes() {
        let cancel = Arc::new(Cancel::default());
        let waiter = tokio::spawn({
            let cancel = cancel.clone();
            async move { cancel.cancelled().await }
        });
        tokio::task::yield_now().await;
        cancel.cancel();
        waiter.await.unwrap();
        cancel.cancelled().await; // already cancelled: at once
    }
}
