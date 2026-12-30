//! The speech files: whisper.cpp's command-line recogniser and one small
//! English model. Neither ships with Loft. They are downloaded only when the
//! user asks, from the addresses below, and used only if size and SHA-256
//! match what the publisher lists.
//!
//! Provenance (both MIT licensed):
//! * engine: github.com/ggml-org/whisper.cpp release b5454 (version 1.9.5)
//! * model: huggingface.co/ggerganov/whisper.cpp, OpenAI Whisper `base.en`,
//!   quantised to 5 bits

use std::path::{Path, PathBuf};

use crate::installer::{self, Archive, Build};

pub const CLI: &str = "whisper-cli.exe";
pub const MODEL: &str = "ggml-base.en-q5_1.bin";

fn engine_archive() -> Archive {
    Archive {
        name: "whisper-bin-x64.zip".into(),
        size: 8_928_640,
        sha256: "6ba69e3482d7826214f90a6a9c84ca07782aec1e1d0c6a7c30c994fd5d816ccb".into(),
        url: "https://github.com/ggml-org/whisper.cpp/releases/download/b5454/whisper-bin-x64.zip".into(),
    }
}

fn model_file() -> Archive {
    Archive {
        name: MODEL.into(),
        size: 59_721_011,
        sha256: "4baf70dd0d7c4247ba2b81fafd9c01005ac77c2f9ef064e00dcf195d0e2fdd2f".into(),
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.en-q5_1.bin".into(),
    }
}

/// What an install downloads, in bytes.
pub fn download_bytes() -> u64 {
    engine_archive().size + model_file().size
}

pub fn cli(dir: &Path) -> PathBuf {
    dir.join("engine").join(CLI)
}

pub fn installed(dir: &Path) -> bool {
    cli(dir).is_file() && std::fs::metadata(dir.join(MODEL)).is_ok_and(|m| m.len() == model_file().size)
}

/// Download whatever is missing into `dir`. `on_progress` gets bytes received
/// and the total; `cancel` is asked between pieces.
pub async fn install(
    dir: &Path,
    cancel: &(dyn Fn() -> bool + Send + Sync),
    mut on_progress: impl FnMut(u64, u64) + Send,
) -> Result<(), String> {
    let (engine, model, total) = (engine_archive(), model_file(), download_bytes());
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    if !cli(dir).is_file() {
        let build = Build { optional: true, archives: vec![engine.clone()], note: None };
        installer::install(&build, &dir.join("engine"), CLI, cancel, |_, received, _| on_progress(received, total)).await?;
    }
    let dest = dir.join(MODEL);
    if !std::fs::metadata(&dest).is_ok_and(|m| m.len() == model.size) {
        let part = dest.with_extension("part");
        let done = engine.size;
        let result = installer::download(&model, &part, cancel, |received| on_progress(done + received, total)).await;
        if let Err(e) = result {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        std::fs::rename(&part, &dest).map_err(|e| format!("cannot put the speech model in place: {e}"))?;
    }
    on_progress(total, total);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_files_are_complete() {
        for file in [engine_archive(), model_file()] {
            assert!(file.url.starts_with("https://"), "{}", file.name);
            assert!(file.url.ends_with(&file.name), "{}", file.name);
            assert_eq!(file.sha256.len(), 64, "{}", file.name);
            assert!(file.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn an_empty_folder_has_nothing_installed() {
        assert!(!installed(Path::new("no-such-folder")));
    }
}
