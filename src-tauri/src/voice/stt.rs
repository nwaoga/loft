//! Recognition: one run of whisper.cpp per recording. The audio goes in on
//! standard input and the text comes out on standard output, so nothing said
//! is written to disk or sent anywhere.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use super::{assets, audio, Cancel};

const TIMEOUT: Duration = Duration::from_secs(60);

/// The words in `samples`, or "" for silence. Cancelling ends the process.
pub async fn transcribe(dir: &Path, samples: Vec<i16>, cancel: &Cancel) -> Result<String, String> {
    if audio::is_silent(&samples) {
        return Ok(String::new());
    }
    let threads = std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(4).clamp(1, 8);
    let mut cmd = std::process::Command::new(assets::cli(dir));
    // The model is named relative to the folder: whisper.cpp cannot open a
    // path with letters outside the system's code page (a user name, say).
    cmd.current_dir(dir)
        .args(["-m", assets::MODEL, "-l", "en", "-nt", "-np", "-sns", "-t", &threads.to_string()])
        // Read standard input; `-of` without an output format writes no file,
        // and keeps the text on standard output.
        .args(["-f", "-", "-of", "unused"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::runtime::no_console_window(&mut cmd);
    let mut cmd = tokio::process::Command::from(cmd);
    cmd.kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("The speech recogniser could not be started ({e})."))?;

    let wav = audio::wav(&samples);
    let mut stdin = child.stdin.take().ok_or("The speech recogniser could not be fed.")?;
    let run = async move {
        stdin.write_all(&wav).await.map_err(|e| e.to_string())?;
        drop(stdin);
        child.wait_with_output().await.map_err(|e| e.to_string())
    };
    // Dropping `run` (cancelled or too slow) kills the process.
    let output = tokio::select! {
        output = tokio::time::timeout(TIMEOUT, run) => output.map_err(|_| "Recognition took too long.".to_string())??,
        _ = cancel.cancelled() => return Err("Cancelled.".into()),
    };
    if !output.status.success() {
        return Err("The recording could not be recognised.".into());
    }
    Ok(audio::clean_transcript(&String::from_utf8_lossy(&output.stdout)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the speech files. `LOFT_VOICE_DIR` names the folder that holds
    /// them, and `LOFT_VOICE_WAV` a 16 kHz mono recording saying "till".
    #[tokio::test]
    #[ignore = "needs the speech files and a recording"]
    async fn end_to_end() {
        let dir = std::env::var("LOFT_VOICE_DIR").expect("LOFT_VOICE_DIR");
        let wav = std::fs::read(std::env::var("LOFT_VOICE_WAV").expect("LOFT_VOICE_WAV")).unwrap();
        let data = wav.windows(4).position(|w| w == b"data").expect("a data chunk") + 8;
        let samples: Vec<i16> = wav[data..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let started = std::time::Instant::now();
        let text = transcribe(Path::new(&dir), samples.clone(), &Cancel::default()).await.unwrap();
        println!("{text:?} in {:?}", started.elapsed());
        assert!(text.to_lowercase().contains("till"), "{text}");

        let cancel = Cancel::default();
        cancel.cancel();
        assert_eq!(transcribe(Path::new(&dir), samples, &cancel).await, Err("Cancelled.".into()));
    }
}
