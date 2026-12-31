//! M4 — indexer core.
//!
//! Walks a folder, and for every supported file that is new or changed:
//! parse -> chunk -> embed -> store. Unchanged files are skipped (mtime+size
//! fast path, then a blake3 content hash) unless marked for a refresh of their
//! vectors (see `refresh`), and files that disappeared are
//! removed from the index. Free of Tauri types so it can be tested directly;
//! `jobs.rs` wraps it with queuing, watching and UI events.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;

use crate::chunk::{chunk_sections, CHUNK_MAX, CHUNK_OVERLAP};
use crate::embed::EmbedError;
use crate::parse::{self, Kind};
use crate::store::{ChunkInput, FileRecord, Store};
use crate::vision::Describer;

/// Chunks sent to the embedding server per request.
const EMBED_BATCH: usize = 16;

/// Most chunks indexed from one file (about 3 MB of text). A data export can
/// hold far more: a 6 MB spreadsheet of orders became 40,000 chunks, one
/// file took many minutes on a graphics card (far longer on a processor), and
/// rows of figures make poor answers anyway. Beyond this the first part of the
/// file is indexed and the folder says so.
pub const MAX_CHUNKS_PER_FILE: usize = 2000;

/// Directories never worth indexing (dependencies and build output).
pub const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "obj",
    "__pycache__",
    "venv",
    ".venv",
    ".git",
];

/// Generated files that are huge and useless for questions.
const SKIP_FILES: &[&str] = &[
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "cargo.lock",
    "composer.lock",
    "poetry.lock",
];

/// Where and how to embed document chunks.
#[derive(Debug, Clone)]
pub struct EmbedTarget {
    pub port: u16,
    pub doc_prefix: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub done: u32,
    pub total: u32,
    pub current: String,
    /// Within the current file: chunks embedded so far, of how many (0 of 0
    /// while it is being read).
    pub chunks_done: u32,
    pub chunks_total: u32,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Summary {
    pub indexed: u32,
    pub unchanged: u32,
    pub removed: u32,
    pub failed: u32,
    /// Places in the folder that could not be listed this time. Whatever was
    /// indexed from them before is kept.
    pub unscanned: u32,
    /// Files so large that only their first `MAX_CHUNKS_PER_FILE` chunks were indexed.
    pub partial: u32,
    pub chunks: u32,
    pub cancelled: bool,
}

enum Outcome {
    Unchanged,
    /// Chunks stored, and whether the file was cut short (too large).
    Indexed(u32, bool),
}

enum FileError {
    /// This file could not be indexed; carry on with the rest.
    Skip(String),
    /// The file's contents cannot be parsed, and that has been recorded. (The
    /// run counts these from the store when it ends, old and new alike.)
    Unreadable(String),
    /// The whole job cannot continue (store or embedding server is down).
    Fatal(String),
    /// The run was stopped in the middle of this file; nothing new of it is stored.
    Cancelled,
}

/// Keep the first `max` chunks; true if any were left out.
fn cap_chunks(chunks: &mut Vec<ChunkInput>, max: usize) -> bool {
    let cut = chunks.len() > max;
    chunks.truncate(max);
    cut
}

/// The `kind` a file is recorded under when its contents could not be parsed.
/// It has no chunks; the record is there so the same bytes are not parsed
/// (and perhaps put through OCR) again on every run.
pub const UNREADABLE_KIND: &str = "unreadable";

enum PrepareError {
    /// The file could not be read off the disk (locked, gone, no permission).
    /// That can change without the file changing, so nothing is remembered.
    Read(String),
    /// These exact bytes cannot be parsed.
    Parse { hash: String, reason: String },
}

enum Prepared {
    Unchanged,
    /// Unchanged, but marked for its vectors to be made again. `chunks` is
    /// `None` when the stored text is to be used as it is.
    Refresh { hash: String, chunks: Option<Vec<ChunkInput>> },
    Ready {
        hash: String,
        chunks: Vec<ChunkInput>,
        /// For a picture that is going to be described: its bytes and the
        /// text OCR read off it (possibly none).
        picture: Option<(Vec<u8>, String)>,
    },
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// True when `path` (relative to a watched root) is inside a skipped or
/// hidden directory, or is itself hidden / a lock or temp file.
pub fn is_ignored_relative(rel: &Path) -> bool {
    rel.components().any(|c| {
        let name = c.as_os_str().to_string_lossy();
        name.starts_with('.') || name.starts_with("~$") || SKIP_DIRS.contains(&name.as_ref())
    })
}

/// What a walk of a folder found.
#[derive(Debug, Default)]
pub struct Scan {
    /// Every indexable file, sorted by path.
    pub files: Vec<(PathBuf, Kind)>,
    /// Directories and files the walk could not read (a share that dropped, a
    /// cloud folder that is offline, a permission error). Their absence from
    /// `files` says nothing about whether they still exist.
    pub unreadable: Vec<PathBuf>,
    /// An error that named no path: the whole listing may be short.
    pub incomplete: bool,
}

impl Scan {
    /// True when `path` not being in `files` is no proof that it is gone.
    pub fn may_have_missed(&self, path: &Path) -> bool {
        self.incomplete || self.unreadable.iter().any(|bad| path.starts_with(bad))
    }

    /// How many places could not be read.
    pub fn problems(&self) -> u32 {
        self.unreadable.len() as u32 + u32::from(self.incomplete)
    }
}

/// The path a walk error is about, when it names one.
fn error_path(err: &ignore::Error) -> Option<PathBuf> {
    match err {
        ignore::Error::WithPath { path, .. } => Some(path.clone()),
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => error_path(err),
        _ => None,
    }
}

/// Indexed paths that are really gone: not found by the scan, and not under
/// anything the scan failed to read.
fn gone<'a>(known: &'a [String], scan: &Scan) -> Vec<&'a str> {
    let on_disk: HashSet<String> = scan.files.iter().map(|(p, _)| path_str(p)).collect();
    known
        .iter()
        .filter(|path| !on_disk.contains(*path) && !scan.may_have_missed(Path::new(path)))
        .map(String::as_str)
        .collect()
}

/// File-level checks shared by the walker and desktop drop feedback.
pub fn indexable_kind(path: &Path, size: u64) -> Option<Kind> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    if name.starts_with('.') || name.starts_with("~$") || name.ends_with(".min.js")
        || SKIP_FILES.contains(&name.as_str())
    {
        return None;
    }
    let kind = parse::kind_for(path)?;
    (size > 0 && size <= kind.max_bytes()).then_some(kind)
}

/// Every indexable file under `root`, honouring .gitignore, skipping hidden
/// files, dependency/build folders, lock files and oversized files.
pub fn walk(root: &Path) -> Scan {
    let walker = ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|entry| {
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let name = entry.file_name().to_string_lossy();
            !(is_dir && SKIP_DIRS.contains(&name.as_ref()))
        })
        .build();

    let mut scan = Scan::default();
    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                // Only a failure to read the disk matters here (a malformed
                // .gitignore line is not one).
                if err.io_error().is_some() {
                    match error_path(&err) {
                        Some(path) => scan.unreadable.push(path),
                        None => scan.incomplete = true,
                    }
                    eprintln!("Loft: could not scan part of {}: {err}", root.display());
                }
                continue;
            }
        };
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        let size = match entry.metadata() {
            Ok(meta) => meta.len(),
            Err(_) => {
                scan.unreadable.push(path.to_path_buf());
                continue;
            }
        };
        if let Some(kind) = indexable_kind(path, size) {
            scan.files.push((path.to_path_buf(), kind));
        }
    }
    scan.files.sort_by(|a, b| a.0.cmp(&b.0));
    scan
}

/// Read, hash, and (if changed) parse + chunk a file. Blocking. With
/// `keep_picture`, a picture's bytes are handed back for describing. With
/// `refresh`, an unchanged file is parsed again so that chunks dropped
/// earlier come back, except PDFs and pictures: their stored text is used,
/// which spares OCR and describing the picture again.
fn prepare(
    path: &Path,
    kind: Kind,
    known_hash: Option<String>,
    keep_picture: bool,
    refresh: bool,
) -> Result<Prepared, PrepareError> {
    let bytes = std::fs::read(path).map_err(|e| PrepareError::Read(format!("read failed: {e}")))?;
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let same = known_hash.as_deref() == Some(hash.as_str());
    if same && !refresh {
        return Ok(Prepared::Unchanged);
    }
    if same && matches!(kind, Kind::Pdf | Kind::Image) {
        return Ok(Prepared::Refresh { hash, chunks: None });
    }
    let sections = match parse::parse(kind, &bytes) {
        Ok(sections) => sections,
        Err(_) if same => return Ok(Prepared::Refresh { hash, chunks: None }),
        Err(reason) => return Err(PrepareError::Parse { hash, reason }),
    };
    let chunks = chunk_sections(&sections, CHUNK_MAX, CHUNK_OVERLAP);
    if same {
        return Ok(Prepared::Refresh { hash, chunks: Some(chunks) });
    }
    let picture = (keep_picture && kind == Kind::Image).then(|| {
        let text = sections.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n");
        (bytes, text)
    });
    Ok(Prepared::Ready { hash, chunks, picture })
}

pub(crate) fn embed_input(embed: &EmbedTarget, file_name: &str, text: &str) -> String {
    // The file name gives the vector a little context ("budget.xlsx").
    format!("{}{}\n{}", embed.doc_prefix, file_name, text)
}

fn truncate_chars(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// How long a server that failed to answer is given to show it is still up.
const EMBED_HEALTH_WAIT: Duration = Duration::from_secs(5);

/// Embed `inputs`, telling a refusal apart from a server that is not there.
/// `Ok(None)` means the server answered and refused these inputs. A request
/// that got no usable answer is tried once more if the server is still up;
/// after that the file is given up on for this run (`Skip`, so nothing of it
/// is stored and the next run reads it again), or the whole run is (`Fatal`)
/// when the server has gone.
async fn embed_or_stop(
    port: u16,
    inputs: &[String],
    cancel: &AtomicBool,
) -> Result<Option<Vec<Vec<f32>>>, FileError> {
    let mut retried = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }
        match crate::embed::try_embed_until(port, inputs, Some(cancel)).await {
            Ok(vectors) => return Ok(Some(vectors)),
            Err(EmbedError::Rejected(_)) => return Ok(None),
            Err(EmbedError::Cancelled) => return Err(FileError::Cancelled),
            Err(EmbedError::Unavailable(reason)) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(FileError::Cancelled);
                }
                if !crate::runtime::wait_healthy(port, EMBED_HEALTH_WAIT).await {
                    return Err(FileError::Fatal("The embedding model stopped responding.".into()));
                }
                if retried {
                    return Err(FileError::Skip(format!("could not be embedded: {reason}")));
                }
                retried = true;
            }
        }
    }
}

/// A refused chunk shorter than this many bytes is not halved again. A piece
/// this short fits in a 512-token batch even at one token per byte.
const MIN_SPLIT: usize = 300;

/// Cut `text` in two near its middle, at a line break or a space where there
/// is one. `None` when it is too short to be worth cutting.
fn halve(text: &str) -> Option<(&str, &str)> {
    if text.len() < MIN_SPLIT {
        return None;
    }
    let middle = truncate_chars(text, text.len() / 2).len();
    // Look for a natural break in the middle half only.
    let from = truncate_chars(text, text.len() / 4).len();
    let to = truncate_chars(text, text.len() - text.len() / 4).len();
    let nearest = |is_break: fn(char) -> bool| {
        text[from..to]
            .char_indices()
            .filter(|&(_, c)| is_break(c))
            .map(|(i, _)| from + i)
            .min_by_key(|&i| i.abs_diff(middle))
    };
    let cut = |at: usize| {
        let (head, tail) = (text[..at].trim(), text[at..].trim());
        (!head.is_empty() && !tail.is_empty()).then_some((head, tail))
    };
    nearest(|c| c == '\n')
        .or_else(|| nearest(char::is_whitespace))
        .and_then(cut)
        .or_else(|| cut(middle))
}

/// Embed a chunk the server refused by halving it until every piece is
/// accepted. Each piece keeps only the text its vector was made from.
/// `Ok(None)` when even a small piece is refused: length is then unlikely to
/// be the trouble.
async fn embed_in_pieces(
    embed: &EmbedTarget,
    file_name: &str,
    text: &str,
    cancel: &AtomicBool,
) -> Result<Option<Vec<(String, Vec<f32>)>>, FileError> {
    let Some((head, tail)) = halve(text) else {
        return Ok(None);
    };
    let mut pieces = Vec::new();
    let mut todo = vec![tail, head]; // the next piece is last
    while let Some(piece) = todo.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }
        let input = [embed_input(embed, file_name, piece)];
        if let Some(vector) = embed_or_stop(embed.port, &input, cancel).await?.and_then(|mut v| v.pop()) {
            pieces.push((piece.to_string(), vector));
            continue;
        }
        let Some((head, tail)) = halve(piece) else {
            return Ok(None);
        };
        todo.extend([tail, head]);
    }
    Ok(Some(pieces))
}

/// Embed a file's chunks in batches. A chunk the server rejects (e.g. too many
/// tokens) is retried alone, then split into smaller chunks. If that does not
/// help it is truncated, then dropped — the rest survive.
/// Only a refusal drops a chunk: when the server stops answering, the file is
/// not stored at all, so it cannot be left half-indexed and then skipped as
/// unchanged for ever after.
/// `on_chunks(done, total)` follows the batches; a cancel is honoured between them.
async fn embed_chunks(
    embed: &EmbedTarget,
    file_name: &str,
    chunks: Vec<ChunkInput>,
    cancel: &AtomicBool,
    on_chunks: &mut (dyn FnMut(usize, usize) + Send),
) -> Result<(Vec<ChunkInput>, Vec<Vec<f32>>), FileError> {
    if chunks.is_empty() {
        return Ok((chunks, Vec::new()));
    }
    let (kept, vectors) = embed_batches(embed, file_name, &chunks, cancel, on_chunks, &mut Vec::new()).await?;
    if kept.is_empty() {
        return Err(FileError::Skip("no chunk could be embedded".into()));
    }
    Ok((kept, vectors))
}

/// The work of `embed_chunks`. For each chunk returned, `sources` gets the
/// index in `chunks` it came from.
async fn embed_batches(
    embed: &EmbedTarget,
    file_name: &str,
    chunks: &[ChunkInput],
    cancel: &AtomicBool,
    on_chunks: &mut (dyn FnMut(usize, usize) + Send),
    sources: &mut Vec<usize>,
) -> Result<(Vec<ChunkInput>, Vec<Vec<f32>>), FileError> {
    if chunks.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut kept = Vec::with_capacity(chunks.len());
    let mut vectors = Vec::with_capacity(chunks.len());
    on_chunks(0, chunks.len());
    for (i, batch) in chunks.chunks(EMBED_BATCH).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }
        if i > 0 {
            on_chunks(i * EMBED_BATCH, chunks.len());
        }
        let inputs: Vec<String> = batch
            .iter()
            .map(|c| embed_input(embed, file_name, &c.text))
            .collect();
        match embed_or_stop(embed.port, &inputs, cancel).await? {
            Some(batch_vectors) => {
                kept.extend(batch.iter().cloned());
                vectors.extend(batch_vectors);
                sources.extend(i * EMBED_BATCH..i * EMBED_BATCH + batch.len());
            }
            // Something in the batch was refused: find out which chunk.
            None => {
                for (j, chunk) in batch.iter().enumerate() {
                    let source = i * EMBED_BATCH + j;
                    let whole = [embed_input(embed, file_name, &chunk.text)];
                    let mut result = embed_or_stop(embed.port, &whole, cancel).await?;
                    if result.is_none() {
                        if let Some(pieces) = embed_in_pieces(embed, file_name, &chunk.text, cancel).await? {
                            for (text, vector) in pieces {
                                kept.push(ChunkInput { text, page: chunk.page });
                                vectors.push(vector);
                                sources.push(source);
                            }
                            continue;
                        }
                        let shorter = [embed_input(embed, file_name, truncate_chars(&chunk.text, 600))];
                        result = embed_or_stop(embed.port, &shorter, cancel).await?;
                    }
                    if let Some(vector) = result.and_then(|mut v| v.pop()) {
                        kept.push(chunk.clone());
                        vectors.push(vector);
                        sources.push(source);
                    }
                }
            }
        }
    }
    on_chunks(chunks.len(), chunks.len());
    Ok((kept, vectors))
}

/// Embed again those chunks of an unchanged file whose stored vectors fell
/// short (see `refresh`). `Ok(None)` when there is nothing to replace. No
/// stored text is lost: if the file now parses differently its stored chunks
/// are used, and a chunk the server refuses keeps its old vector.
async fn refresh_chunks(
    embed: &EmbedTarget,
    file_name: &str,
    parsed: Option<Vec<ChunkInput>>,
    stored: Vec<(ChunkInput, Vec<f32>)>,
    cancel: &AtomicBool,
    on_chunks: &mut (dyn FnMut(usize, usize) + Send),
) -> Result<Option<(Vec<ChunkInput>, Vec<Vec<f32>>, bool)>, FileError> {
    let old: std::collections::HashMap<&str, &Vec<f32>> = stored.iter().map(|(c, v)| (c.text.as_str(), v)).collect();
    let (chunks, partial) = parsed
        .and_then(|mut chunks| {
            let partial = cap_chunks(&mut chunks, MAX_CHUNKS_PER_FILE);
            let texts: HashSet<&str> = chunks.iter().map(|c| c.text.as_str()).collect();
            let complete = !chunks.is_empty() && old.keys().all(|t| texts.contains(t));
            complete.then_some((chunks, partial))
        })
        .unwrap_or_else(|| (stored.iter().map(|(c, _)| c.clone()).collect(), false));
    let keep = crate::refresh::reusable_vectors(embed, file_name, &chunks, &stored, cancel)
        .await
        .ok_or(FileError::Cancelled)?;
    let todo: Vec<ChunkInput> = chunks.iter().zip(&keep).filter(|(_, k)| k.is_none()).map(|(c, _)| c.clone()).collect();
    let mut sources = Vec::new();
    let (fresh, fresh_vectors) = embed_batches(embed, file_name, &todo, cancel, on_chunks, &mut sources).await?;
    if fresh.is_empty() {
        return Ok(None);
    }
    let mut made: Vec<Vec<(ChunkInput, Vec<f32>)>> = vec![Vec::new(); todo.len()];
    for (source, pair) in sources.into_iter().zip(fresh.into_iter().zip(fresh_vectors)) {
        made[source].push(pair);
    }
    let mut made = made.into_iter();
    let (mut out, mut vectors) = (Vec::with_capacity(chunks.len()), Vec::with_capacity(chunks.len()));
    for (chunk, kept) in chunks.into_iter().zip(keep) {
        if let Some(vector) = kept {
            out.push(chunk);
            vectors.push(vector);
            continue;
        }
        let pieces = made.next().unwrap_or_default();
        if pieces.is_empty() {
            if let Some(vector) = old.get(chunk.text.as_str()) {
                vectors.push((*vector).clone());
                out.push(chunk);
            }
        }
        for (piece, vector) in pieces {
            out.push(piece);
            vectors.push(vector);
        }
    }
    Ok(Some((out, vectors, partial)))
}

async fn index_one(
    store: &Arc<Mutex<Store>>,
    folder_id: i64,
    path: &Path,
    path_key: &str,
    file_name: &str,
    kind: Kind,
    embed: &EmbedTarget,
    vision: Option<&Describer>,
    cancel: &AtomicBool,
    on_chunks: &mut (dyn FnMut(usize, usize) + Send),
) -> Result<Outcome, FileError> {
    let meta = std::fs::metadata(path).map_err(|e| FileError::Skip(e.to_string()))?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let size = meta.len() as i64;

    let (record, stale) = {
        let store = store.lock().unwrap();
        let record = store.file_record(folder_id, path_key).map_err(FileError::Fatal)?;
        let stale = record.is_some() && store.has_stale_embeddings(folder_id, path_key).map_err(FileError::Fatal)?;
        (record, stale)
    };
    if let Some(r) = &record {
        if !stale && r.mtime == mtime && r.size == size {
            return Ok(Outcome::Unchanged); // fast path: not touched
        }
    }

    let known_hash = record.map(|r| r.hash);
    let owned = path.to_path_buf();
    let keep_picture = vision.is_some();
    let prepared = tokio::task::spawn_blocking(move || prepare(&owned, kind, known_hash, keep_picture, stale))
        .await
        .map_err(|e| FileError::Skip(format!("parser task failed: {e}")))?;
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(PrepareError::Read(reason)) => return Err(FileError::Skip(reason)),
        Err(PrepareError::Parse { hash, reason }) => {
            // Remember the failure against these bytes: the file is skipped
            // as unchanged from now on, and read again once it changes.
            let record = FileRecord { hash, mtime, size };
            store
                .lock()
                .unwrap()
                .replace_file(folder_id, path_key, &record, UNREADABLE_KIND, &[], &[])
                .map_err(FileError::Fatal)?;
            return Err(FileError::Unreadable(reason));
        }
    };

    match prepared {
        Prepared::Unchanged => {
            // Touched but identical content: remember the new mtime.
            store
                .lock()
                .unwrap()
                .touch_file(folder_id, path_key, mtime, size)
                .map_err(FileError::Fatal)?;
            Ok(Outcome::Unchanged)
        }
        Prepared::Refresh { hash, chunks } => {
            // The old chunks stay in the index until `replace_file` swaps
            // them, which also clears the mark. A failure or a cancel leaves
            // both for the next run.
            let stored = store.lock().unwrap().stored_chunks(folder_id, path_key).map_err(FileError::Fatal)?;
            let refreshed = refresh_chunks(embed, file_name, chunks, stored, cancel, on_chunks).await?;
            let mut store = store.lock().unwrap();
            let Some((chunks, vectors, partial)) = refreshed else {
                store.touch_file(folder_id, path_key, mtime, size).map_err(FileError::Fatal)?;
                store.clear_stale_embeddings(folder_id, path_key).map_err(FileError::Fatal)?;
                return Ok(Outcome::Unchanged);
            };
            let record = FileRecord { hash, mtime, size };
            store
                .replace_file(folder_id, path_key, &record, kind.as_str(), &chunks, &vectors)
                .map_err(FileError::Fatal)?;
            Ok(Outcome::Indexed(chunks.len() as u32, partial))
        }
        Prepared::Ready { hash, mut chunks, picture } => {
            // A picture is indexed under what the picture model says it shows,
            // plus any text read off it. Without a description (no model, or
            // it failed) it keeps the OCR text alone.
            if let (Some((bytes, ocr_text)), Some(describer)) = (picture, vision) {
                if let Some(description) = describer.describe(&bytes, file_name).await {
                    let text = crate::vision::picture_text(Some(&description), &ocr_text);
                    chunks = chunk_sections(&[parse::Section { text, page: None }], CHUNK_MAX, CHUNK_OVERLAP);
                }
            }
            let total = chunks.len();
            let partial = cap_chunks(&mut chunks, MAX_CHUNKS_PER_FILE);
            if partial {
                eprintln!("Loft: {path_key} would make {total} chunks; indexing the first {MAX_CHUNKS_PER_FILE}");
            }
            let (chunks, vectors) = embed_chunks(embed, file_name, chunks, cancel, on_chunks).await?;
            let record = FileRecord { hash, mtime, size };
            store
                .lock()
                .unwrap()
                .replace_file(folder_id, path_key, &record, kind.as_str(), &chunks, &vectors)
                .map_err(FileError::Fatal)?;
            Ok(Outcome::Indexed(chunks.len() as u32, partial))
        }
    }
}

/// Bring the index for `root` up to date. Returns what changed; `Err` means
/// the job could not continue at all.
#[cfg_attr(not(test), allow(dead_code))] // the app always goes through `index_folder_with`
pub async fn index_folder(
    store: Arc<Mutex<Store>>,
    folder_id: i64,
    root: PathBuf,
    embed: EmbedTarget,
    cancel: Arc<AtomicBool>,
    on_progress: impl FnMut(&Progress) + Send,
) -> Result<Summary, String> {
    index_folder_with(store, folder_id, root, embed, None, cancel, on_progress).await
}

/// `index_folder`, with an optional picture model: when `vision` is given,
/// pictures are described by it as they are indexed.
pub async fn index_folder_with(
    store: Arc<Mutex<Store>>,
    folder_id: i64,
    root: PathBuf,
    embed: EmbedTarget,
    vision: Option<&Describer>,
    cancel: Arc<AtomicBool>,
    mut on_progress: impl FnMut(&Progress) + Send,
) -> Result<Summary, String> {
    let walk_root = root.clone();
    let scan = tokio::task::spawn_blocking(move || walk(&walk_root))
        .await
        .map_err(|e| format!("folder scan failed: {e}"))?;

    let mut summary = Summary {
        unscanned: scan.problems(),
        ..Summary::default()
    };

    // Drop files that are gone (or no longer indexable) — but not those the
    // scan merely failed to reach: a share that dropped for a moment must not
    // cost the folder its index.
    let known = store.lock().unwrap().file_paths(folder_id)?;
    for path in gone(&known, &scan) {
        store.lock().unwrap().delete_file(folder_id, path)?;
        summary.removed += 1;
    }
    let files = scan.files;

    let mut progress = Progress {
        total: files.len() as u32,
        ..Progress::default()
    };
    on_progress(&progress);

    for (path, kind) in files {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        let path_key = path_str(&path);
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        progress.current = file_name.clone();
        progress.chunks_done = 0;
        progress.chunks_total = 0;
        on_progress(&progress);

        // A large file reports its chunks as they are embedded, so it is
        // seen to move.
        let outcome = {
            let mut on_chunks = |done: usize, total: usize| {
                progress.chunks_done = done as u32;
                progress.chunks_total = total as u32;
                on_progress(&progress);
            };
            index_one(&store, folder_id, &path, &path_key, &file_name, kind, &embed, vision, &cancel, &mut on_chunks).await
        };
        match outcome {
            Ok(Outcome::Unchanged) => summary.unchanged += 1,
            Ok(Outcome::Indexed(n, partial)) => {
                summary.indexed += 1;
                summary.chunks += n;
                if partial {
                    summary.partial += 1;
                }
            }
            Err(FileError::Skip(reason)) => {
                summary.failed += 1;
                eprintln!("Loft: skipped {path_key}: {reason}");
            }
            Err(FileError::Unreadable(reason)) => eprintln!("Loft: cannot read {path_key}: {reason}"),
            Err(FileError::Fatal(reason)) => return Err(reason),
            Err(FileError::Cancelled) => {
                summary.cancelled = true;
                break;
            }
        }
        progress.done += 1;
        progress.chunks_done = 0;
        progress.chunks_total = 0;
        on_progress(&progress);
    }
    // Files recorded as unreadable are skipped as unchanged above; they still
    // count, so the folder goes on saying that something was left out.
    summary.failed += store.lock().unwrap().unreadable_files(folder_id)?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::fixtures;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("loft-idx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_huge_file_keeps_only_its_first_chunks() {
        let chunk = |i: usize| ChunkInput { text: format!("row {i}"), page: Some(1) };
        let mut few: Vec<ChunkInput> = (0..10).map(chunk).collect();
        assert!(!cap_chunks(&mut few, MAX_CHUNKS_PER_FILE));
        assert_eq!(few.len(), 10);
        // A 40,000-row export: the first 2,000 rows, in order.
        let mut many: Vec<ChunkInput> = (0..40_000).map(chunk).collect();
        assert!(cap_chunks(&mut many, MAX_CHUNKS_PER_FILE));
        assert_eq!(many.len(), MAX_CHUNKS_PER_FILE);
        assert_eq!((many[0].text.as_str(), many[MAX_CHUNKS_PER_FILE - 1].text.as_str()), ("row 0", "row 1999"));
        // Exactly at the limit is not "cut".
        let mut exact: Vec<ChunkInput> = (0..MAX_CHUNKS_PER_FILE).map(chunk).collect();
        assert!(!cap_chunks(&mut exact, MAX_CHUNKS_PER_FILE));
    }

    /// A file far over the cap, against the real embedding server: only the
    /// first chunks are stored, the run says so, progress moves within the
    /// file, and a cancel in the middle of it stops the run at once.
    ///   cargo test --lib indexer::tests::a_huge_file_is_capped -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "requires the Nomic model + bundled llama-server"]
    async fn a_huge_file_is_capped() {
        use crate::runtime::{wait_healthy, Runtime, ServerKind};
        let model = PathBuf::from(std::env::var("APPDATA").unwrap_or_default())
            .join("com.loft.desktop")
            .join("models")
            .join("nomic-embed-text-v1.5.f16.gguf");
        if !model.exists() {
            eprintln!("skip: model not found at {}", model.display());
            return;
        }
        let mut rt = Runtime::new();
        let port = rt.spawn(ServerKind::Embed, &model, "nomic-embed-text-v1.5", 8192).expect("spawn embed server");
        assert!(wait_healthy(port, Duration::from_secs(60)).await);
        let embed = EmbedTarget { port, doc_prefix: "search_document: ".into() };

        // A spreadsheet export of 100,000 order rows, like the one that made
        // 40,000 chunks in a real folder.
        let dir = temp_dir("huge");
        let rows: Vec<[String; 3]> = (0..100_000)
            .map(|i| [format!("order {i}"), format!("store {}", i % 97), format!("delivery charge {}.{:02}", i % 7, i % 100)])
            .collect();
        let cells: Vec<Vec<&str>> = rows.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
        let sheet: Vec<&[&str]> = cells.iter().map(Vec::as_slice).collect();
        std::fs::write(dir.join("orders.xlsx"), fixtures::xlsx("Orders", &sheet)).unwrap();
        std::fs::write(dir.join("notes.md"), "The pilot starts in February.").unwrap();

        let db = std::env::temp_dir().join(format!("loft-idx-huge-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let store = Arc::new(Mutex::new(Store::open(&db).unwrap()));
        let dim = crate::embed::embed_one(port, "probe").await.unwrap().len();
        store.lock().unwrap().ensure_embedding_space("nomic-embed-text-v1.5", dim).unwrap();

        // First run: cancelled part-way through the big file.
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let started = std::time::Instant::now();
        let summary = index_folder(store.clone(), folder, dir.clone(), embed.clone(), cancel, move |p| {
            if p.current == "orders.xlsx" && p.chunks_done >= 400 {
                stop.store(true, Ordering::Relaxed);
            }
        })
        .await
        .unwrap();
        eprintln!("cancelled run: {summary:?} in {:.1}s", started.elapsed().as_secs_f32());
        assert!(summary.cancelled);
        assert!(store.lock().unwrap().file_paths(folder).unwrap().iter().all(|p| !p.ends_with("orders.xlsx")), "a cancelled file is not stored");

        // Second run, to the end: capped, reported, and seen to move.
        let mut seen: Vec<(u32, u32)> = Vec::new();
        let started = std::time::Instant::now();
        let summary = index_folder(store.clone(), folder, dir.clone(), embed.clone(), Arc::new(AtomicBool::new(false)), |p| {
            if p.current == "orders.xlsx" && p.chunks_total > 0 {
                seen.push((p.chunks_done, p.chunks_total));
            }
        })
        .await
        .unwrap();
        eprintln!("full run: {summary:?} in {:.1}s, {} progress ticks within the file", started.elapsed().as_secs_f32(), seen.len());
        assert_eq!(summary.partial, 1);
        // (The note was stored by the first run, before the cancel.)
        assert_eq!((summary.indexed, summary.unchanged), (1, 1));
        assert_eq!(summary.chunks as usize, MAX_CHUNKS_PER_FILE, "only the capped file was indexed this time");
        assert!(seen.iter().all(|&(_, total)| total as usize == MAX_CHUNKS_PER_FILE));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "progress only goes forward");
        assert_eq!(seen.last().map(|s| s.0 as usize), Some(MAX_CHUNKS_PER_FILE));
        assert!(seen.len() > 50, "progress was reported batch by batch");
        // The start of the file is what was kept.
        let q = crate::embed::embed_one(port, "search_query: order 5 store 5").await.unwrap();
        let hits = store.lock().unwrap().search(&q, 3).unwrap();
        assert!(hits.iter().any(|h| h.path.ends_with("orders.xlsx")));

        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- a stand-in embedding server, for the failure cases ----

    /// What the stand-in does with a request: `Some((status, body))` answers
    /// it, `None` drops the connection (a server that has gone).
    type Handler = Arc<dyn Fn(&str, &str) -> Option<(u16, String)> + Send + Sync>;

    /// A valid embeddings answer for the request `body` (4 dimensions).
    fn vectors_for(body: &str) -> String {
        let request: serde_json::Value = serde_json::from_str(body).unwrap();
        let count = request["input"].as_array().map(Vec::len).unwrap_or(0);
        let data: Vec<_> = (0..count)
            .map(|i| serde_json::json!({ "index": i, "embedding": [0.1, 0.2, 0.3, 0.4] }))
            .collect();
        serde_json::json!({ "data": data }).to_string()
    }

    /// Serve HTTP on a free local port, one thread per connection.
    fn fake_server(handler: Handler) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let handler = handler.clone();
                std::thread::spawn(move || {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 8192];
                    let (head_end, length) = loop {
                        let Ok(n) = stream.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&raw[..at]).to_lowercase();
                            let length = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            break (at + 4, length);
                        }
                    };
                    while raw.len() < head_end + length {
                        let Ok(n) = stream.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let body = String::from_utf8_lossy(&raw[head_end..head_end + length]).into_owned();
                    if let Some((status, answer)) = handler(&path, &body) {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                            answer.len()
                        );
                    }
                });
            }
        });
        port
    }

    fn fresh_store(name: &str) -> (Arc<Mutex<Store>>, PathBuf) {
        let db = std::env::temp_dir().join(format!("loft-idx-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let store = Store::open(&db).unwrap();
        let store = Arc::new(Mutex::new(store));
        store.lock().unwrap().ensure_embedding_space("fake", 4).unwrap();
        (store, db)
    }

    async fn run(store: &Arc<Mutex<Store>>, folder: i64, dir: &Path, port: u16) -> Result<Summary, String> {
        let embed = EmbedTarget { port, doc_prefix: String::new() };
        index_folder(store.clone(), folder, dir.to_path_buf(), embed, Arc::new(AtomicBool::new(false)), |_| {}).await
    }

    /// Enough text for several embedding batches.
    fn long_text() -> String {
        (0..900).map(|i| format!("Line {i}: the warehouse inventory count for aisle {i} was verified.\n")).collect()
    }

    /// The embedding server dies after the first batch of a large file. The
    /// file must not be stored with only that batch (it would then be skipped
    /// as unchanged for good); the run fails, and the next one indexes it whole.
    #[tokio::test]
    async fn a_server_that_stops_never_leaves_a_file_half_indexed() {
        use std::sync::atomic::AtomicUsize;
        let dir = temp_dir("dies");
        std::fs::write(dir.join("inventory.txt"), long_text()).unwrap();
        let (store, db) = fresh_store("dies");
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();

        let dies_after = Arc::new(AtomicUsize::new(1));
        let served = Arc::new(AtomicUsize::new(0));
        let (limit, count) = (dies_after.clone(), served.clone());
        let port = fake_server(Arc::new(move |path, body| {
            if count.load(Ordering::SeqCst) >= limit.load(Ordering::SeqCst) {
                return None; // gone: embeddings and /health alike
            }
            if path == "/health" {
                return Some((200, "{}".into()));
            }
            count.fetch_add(1, Ordering::SeqCst);
            Some((200, vectors_for(body)))
        }));

        let err = run(&store, folder, &dir, port).await.unwrap_err();
        assert_eq!(err, "The embedding model stopped responding.");
        assert!(store.lock().unwrap().file_paths(folder).unwrap().is_empty(), "nothing of the file is stored");

        // The server is back.
        dies_after.store(usize::MAX, Ordering::SeqCst);
        let summary = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((summary.indexed, summary.failed), (1, 0));
        assert!(summary.chunks as usize > EMBED_BATCH * 2, "the whole file, not one batch: {summary:?}");

        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The server is up but its answer is unusable. That is not a refusal of
    /// the text, so no chunk is dropped: the file is left for the next run.
    #[tokio::test]
    async fn an_unusable_answer_leaves_the_file_for_the_next_run() {
        let dir = temp_dir("garbled");
        std::fs::write(dir.join("inventory.txt"), long_text()).unwrap();
        let (store, db) = fresh_store("garbled");
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();

        let garbled = Arc::new(AtomicBool::new(true));
        let flag = garbled.clone();
        let port = fake_server(Arc::new(move |path, body| {
            if path == "/health" {
                return Some((200, "{}".into()));
            }
            if flag.load(Ordering::SeqCst) {
                return Some((200, "<html>not an embedding</html>".into()));
            }
            Some((200, vectors_for(body)))
        }));

        let summary = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((summary.indexed, summary.failed), (0, 1));
        assert!(store.lock().unwrap().file_paths(folder).unwrap().is_empty());

        garbled.store(false, Ordering::SeqCst);
        let summary = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((summary.indexed, summary.failed), (1, 0));

        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A refusal is still handled as before: the refused chunks are left out
    /// and the rest of the file is stored.
    #[tokio::test]
    async fn refused_chunks_are_left_out_and_the_rest_kept() {
        let dir = temp_dir("refused");
        let text = format!("{}{}{}", long_text(), "POISON ".repeat(1200), long_text());
        std::fs::write(dir.join("inventory.txt"), text).unwrap();
        let (store, db) = fresh_store("refused");
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();

        let port = fake_server(Arc::new(|path, body| {
            if path == "/health" {
                return Some((200, "{}".into()));
            }
            if body.contains("POISON") {
                return Some((500, r#"{"error":{"message":"input is too large to process"}}"#.into()));
            }
            Some((200, vectors_for(body)))
        }));

        let summary = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((summary.indexed, summary.failed), (1, 0));
        let stored = store.lock().unwrap().list_folders().unwrap()[0].chunk_count;
        assert_eq!(stored, summary.chunks);
        assert!(stored as usize > EMBED_BATCH * 4, "both ends of the file survive: {stored}");

        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rows of single digits: about one token per byte for the tokenizer.
    fn dense_csv(rows: usize) -> String {
        (0..rows)
            .map(|i| format!("{i},{},{},{},{},{},{}\n", i % 7, (i * 3) % 10, (i * 7) % 10, i % 5, (i * 9) % 10, (i * 13) % 100))
            .collect()
    }

    #[test]
    fn halving_keeps_all_the_text() {
        assert_eq!(halve("too short to cut"), None);
        let csv = dense_csv(100);
        let (head, tail) = halve(csv.trim()).unwrap();
        assert_eq!(format!("{head}\n{tail}"), csv.trim(), "cut at a line break");
        // No break at all: cut on a character boundary.
        let unbroken = "語".repeat(300);
        let (head, tail) = halve(&unbroken).unwrap();
        assert_eq!(format!("{head}{tail}"), unbroken);
    }

    /// Text too dense for the server's batch is stored as smaller chunks, each
    /// with the vector of its own text, and none of it is lost.
    #[tokio::test]
    async fn a_chunk_too_long_for_the_batch_is_split() {
        let sent: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = sent.clone();
        let port = fake_server(Arc::new(move |path, body| {
            if path == "/health" {
                return Some((200, "{}".into()));
            }
            let request: serde_json::Value = serde_json::from_str(body).unwrap();
            let inputs: Vec<String> = request["input"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
            if inputs.iter().any(|input| input.len() > 512) {
                return Some((500, r#"{"error":{"message":"input (1500 tokens) is too large to process."}}"#.into()));
            }
            log.lock().unwrap().extend(inputs);
            Some((200, vectors_for(body)))
        }));
        let embed = EmbedTarget { port, doc_prefix: String::new() };
        let text = dense_csv(100).trim().to_string();
        assert!(text.len() > 1400 && text.len() <= CHUNK_MAX, "{}", text.len());
        let chunks = vec![
            ChunkInput { text: "short enough".into(), page: Some(1) },
            ChunkInput { text: text.clone(), page: Some(2) },
        ];
        let (kept, vectors) = embed_chunks(&embed, "data.csv", chunks, &AtomicBool::new(false), &mut |_, _| {})
            .await
            .unwrap_or_else(|_| panic!("embedding failed"));

        assert_eq!(kept.len(), vectors.len());
        assert_eq!(kept[0].text, "short enough");
        let pieces = &kept[1..];
        assert!(pieces.len() >= 4, "{} pieces", pieces.len());
        assert!(pieces.iter().all(|c| c.page == Some(2)));
        let joined = pieces.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join("\n");
        assert_eq!(joined, text, "every row is kept, in order");
        let expected: Vec<String> = kept.iter().map(|c| embed_input(&embed, "data.csv", &c.text)).collect();
        assert_eq!(*sent.lock().unwrap(), expected, "each vector is of the text stored with it");
    }

    /// Stop during a long embedding request: the run ends without waiting
    /// for that request, and the unfinished file is not stored.
    #[tokio::test]
    async fn stop_interrupts_an_embedding_request() {
        let port = fake_server(Arc::new(|path, body| {
            if path == "/health" {
                return Some((200, "{}".into()));
            }
            std::thread::sleep(Duration::from_secs(3));
            Some((200, vectors_for(body)))
        }));
        let dir = temp_dir("stop-embed");
        std::fs::write(dir.join("notes.md"), "The interim report is due in March.").unwrap();
        let (store, db) = fresh_store("stop-embed");
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let started = std::time::Instant::now();
        let embed = EmbedTarget { port, doc_prefix: String::new() };
        let run = index_folder(store.clone(), folder, dir.clone(), embed, cancel, |_| {});
        let stopper = async {
            tokio::time::sleep(Duration::from_millis(150)).await;
            stop.store(true, Ordering::Relaxed);
        };
        let (summary, _) = tokio::join!(run, stopper);
        let summary = summary.unwrap();
        assert!(summary.cancelled);
        assert!(started.elapsed() < Duration::from_secs(2), "Stop waited for the embedding request");
        assert!(
            store.lock().unwrap().file_paths(folder).unwrap().is_empty(),
            "a cancelled file is not stored as complete"
        );
        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Store `path` as an older version might have: with `chunks` (or the
    /// file's own) and the vector `old`. Returns the path's key.
    fn store_as_old(store: &Arc<Mutex<Store>>, folder: i64, path: &Path, chunks: Option<Vec<ChunkInput>>, old: &[f32]) -> String {
        let meta = std::fs::metadata(path).unwrap();
        let mtime = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let kind = parse::kind_for(path).unwrap();
        let bytes = std::fs::read(path).unwrap();
        let chunks = chunks.unwrap_or_else(|| chunk_sections(&parse::parse(kind, &bytes).unwrap(), CHUNK_MAX, CHUNK_OVERLAP));
        let record = FileRecord { hash: blake3::hash(&bytes).to_hex().to_string(), mtime, size: meta.len() as i64 };
        let key = path_str(path);
        store.lock().unwrap().replace_file(folder, &key, &record, kind.as_str(), &chunks, &vec![old.to_vec(); chunks.len()]).unwrap();
        key
    }

    fn mark_stale(store: &Arc<Mutex<Store>>) -> usize {
        let mut store = store.lock().unwrap();
        store.forget_embed_index_version();
        store.upgrade_embeddings(crate::refresh::EMBED_INDEX_VERSION).unwrap()
    }

    fn prose_lines(n: usize) -> String {
        let words = ["harbour", "meadow", "orchard", "lantern", "cottage", "valley", "willow", "garden"];
        (0..n)
            .map(|i| format!("We walked past the {} and the {} before the {} came into view.\n", words[i % 8], words[(i / 8) % 8], words[(i / 64) % 8]))
            .collect()
    }

    /// Only the chunks that were too long, or dropped, are embedded again.
    /// The old ones stay searchable meanwhile and survive a cancel.
    #[tokio::test]
    async fn stale_files_are_refreshed_in_place() {
        let dir = temp_dir("refresh");
        let text = format!("{}\n{}\n{}", prose_lines(80), dense_csv(400), prose_lines(80).replace("walked", "cycled"));
        std::fs::write(dir.join("mixed.txt"), &text).unwrap();
        std::fs::write(dir.join("walk.txt"), prose_lines(100)).unwrap();
        std::fs::write(dir.join("sound.csv"), dense_csv(100)).unwrap();
        let (store, db) = fresh_store("refresh");
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();
        let (old, new) = (vec![1.0, 0.0, 0.0, 0.0], vec![0.1, 0.2, 0.3, 0.4]);

        let all = chunk_sections(&parse::parse(Kind::Text, text.as_bytes()).unwrap(), CHUNK_MAX, CHUNK_OVERLAP);
        let dense = |t: &str| t.matches(',').count() > 100;
        let dropped = all.iter().position(|c| dense(&c.text)).unwrap() + 1;
        let mut before = all.clone();
        before.remove(dropped);
        let mixed = store_as_old(&store, folder, &dir.join("mixed.txt"), Some(before.clone()), &old);
        store_as_old(&store, folder, &dir.join("walk.txt"), None, &old);
        store_as_old(&store, folder, &dir.join("sound.csv"), None, &old);
        assert_eq!(mark_stale(&store), 2, "ordinary prose is left alone");

        let sent: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen_meanwhile = Arc::new(Mutex::new(0u32));
        let (log, seen, watched) = (sent.clone(), seen_meanwhile.clone(), store.clone());
        let port = fake_server(Arc::new(move |path, body| {
            if path == "/health" {
                return Some((200, "{}".into()));
            }
            let request: serde_json::Value = serde_json::from_str(body).unwrap();
            if path == "/tokenize" {
                let content = request["content"].as_str().unwrap();
                let n = if dense(content) && content.contains("mixed.txt") { 900 } else { 300 };
                return Some((200, serde_json::json!({ "tokens": vec![1; n] }).to_string()));
            }
            *seen.lock().unwrap() = watched.lock().unwrap().chunk_count().unwrap();
            log.lock().unwrap().extend(request["input"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()));
            Some((200, vectors_for(body)))
        }));
        let total = store.lock().unwrap().chunk_count().unwrap();

        // Cancelled: the old chunks and the mark remain.
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let embed = EmbedTarget { port, doc_prefix: String::new() };
        let summary = index_folder(store.clone(), folder, dir.clone(), embed, cancel, move |p| {
            if p.chunks_total > 0 {
                stop.store(true, Ordering::Relaxed);
            }
        })
        .await
        .unwrap();
        assert!(summary.cancelled);
        assert!(store.lock().unwrap().has_stale_embeddings(folder, &mixed).unwrap());
        assert_eq!(store.lock().unwrap().stored_chunks(folder, &mixed).unwrap().len(), before.len());

        let summary = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((summary.indexed, summary.unchanged, summary.failed), (1, 2, 0));
        assert_eq!(*seen_meanwhile.lock().unwrap(), total, "searchable while being replaced");
        let after = store.lock().unwrap().stored_chunks(folder, &mixed).unwrap();
        assert_eq!(after.len(), all.len(), "the dropped chunk is back");
        for ((chunk, vector), expected) in after.iter().zip(&all) {
            assert_eq!(chunk.text, expected.text);
            assert_eq!(vector, if dense(&chunk.text) { &new } else { &old });
        }
        assert_eq!(sent.lock().unwrap().len(), all.iter().filter(|c| dense(&c.text)).count());
        assert!(!store.lock().unwrap().has_stale_embeddings(folder, &mixed).unwrap());
        assert!(!store.lock().unwrap().has_stale_embeddings(folder, &path_str(&dir.join("sound.csv"))).unwrap());

        let summary = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((summary.indexed, summary.unchanged), (0, 3), "done once");

        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Without a token count every long chunk is embedded again. PDFs and
    /// pictures are refreshed from their stored text, and nothing is lost
    /// when a file no longer parses or a chunk is refused.
    #[tokio::test]
    async fn a_refresh_never_loses_stored_text() {
        let dir = temp_dir("refresh-safe");
        let (store, db) = fresh_store("refresh-safe");
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();
        let old = vec![1.0, 0.0, 0.0, 0.0];
        let chunk = |text: &str| ChunkInput { text: text.trim().to_string(), page: Some(1) };
        let csv = dense_csv(90);
        let mut keys = Vec::new();
        for name in ["scan.pdf", "photo.png", "broken.docx"] {
            std::fs::write(dir.join(name), b"not parsed for a refresh").unwrap();
            keys.push(store_as_old(&store, folder, &dir.join(name), Some(vec![chunk(&csv)]), &old));
        }
        let refused = format!("POISON\n{csv}");
        std::fs::write(dir.join("refused.txt"), &refused).unwrap();
        let refused_key = store_as_old(&store, folder, &dir.join("refused.txt"), None, &old);
        assert_eq!(mark_stale(&store), 4);

        let port = fake_server(Arc::new(|path, body| {
            if path == "/health" {
                return Some((200, "{}".into()));
            }
            if path == "/tokenize" {
                return Some((404, "{}".into()));
            }
            if body.contains("POISON") {
                return Some((500, r#"{"error":{"message":"input is too large to process"}}"#.into()));
            }
            Some((200, vectors_for(body)))
        }));
        let summary = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((summary.indexed, summary.unchanged, summary.failed), (3, 1, 0));
        let store_now = store.lock().unwrap();
        for key in &keys {
            let after = store_now.stored_chunks(folder, key).unwrap();
            assert_eq!((after.len(), after[0].0.text.as_str(), after[0].0.page), (1, csv.trim(), Some(1)));
            assert_eq!(after[0].1, vec![0.1, 0.2, 0.3, 0.4]);
        }
        let after = store_now.stored_chunks(folder, &refused_key).unwrap();
        assert_eq!((after[0].0.text.as_str(), &after[0].1), (refused.trim(), &old));
        assert!(!store_now.has_stale_embeddings(folder, &refused_key).unwrap());

        drop(store_now);
        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dense text against the real embedding servers: a whole chunk fits in
    /// the batch they are started with, and with llama-server's default
    /// 512-token batch the same text is split and kept.
    ///   cargo test --lib indexer::tests::dense_text_is_embedded_whole -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "requires an embedding model + bundled llama-server"]
    async fn dense_text_is_embedded_whole() {
        use crate::runtime::{wait_healthy, Runtime, ServerKind};
        let models = PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("com.loft.desktop").join("models");
        let text = dense_csv(1500);
        let expected = crate::chunk::split_text(&text, CHUNK_MAX, CHUNK_OVERLAP).len() as u32;
        let dir = temp_dir("dense");
        std::fs::write(dir.join("readings.csv"), &text).unwrap();
        let too_large = |log: Vec<String>| log.iter().filter(|l| l.contains("too large")).cloned().collect::<Vec<_>>();

        for (file, id, ctx, prefix) in [
            ("nomic-embed-text-v1.5.f16.gguf", "nomic-embed-text-v1.5", 8192, "search_document: "),
            ("embeddinggemma-300M-Q8_0.gguf", "embeddinggemma-300m", 2048, "title: none | text: "),
        ] {
            let model = models.join(file);
            if !model.exists() {
                eprintln!("skip: model not found at {}", model.display());
                continue;
            }
            let mut rt = Runtime::new();
            let port = rt.spawn(ServerKind::Embed, &model, id, ctx).expect("spawn embed server");
            assert!(wait_healthy(port, Duration::from_secs(60)).await);
            let db = std::env::temp_dir().join(format!("loft-idx-dense-{}.db", std::process::id()));
            let _ = std::fs::remove_file(&db);
            let store = Arc::new(Mutex::new(Store::open(&db).unwrap()));
            let dim = crate::embed::embed_one(port, "probe").await.unwrap().len();
            store.lock().unwrap().ensure_embedding_space(id, dim).unwrap();
            let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();
            let index = |port| {
                let embed = EmbedTarget { port, doc_prefix: prefix.into() };
                index_folder(store.clone(), folder, dir.clone(), embed, Arc::new(AtomicBool::new(false)), |_| {})
            };

            let summary = index(port).await.unwrap();
            let refused = too_large(rt.log_tail_of(ServerKind::Embed, 300));
            eprintln!("{id}: {summary:?}, {} refusals in the log", refused.len());
            assert!(refused.is_empty(), "{refused:?}");
            assert_eq!((summary.indexed, summary.failed, summary.chunks), (1, 0, expected));

            // An older index's vectors for the same file are replaced.
            let file = dir.join("readings.csv");
            let mut placeholder = vec![0.0f32; dim];
            placeholder[0] = 1.0;
            let key = store_as_old(&store, folder, &file, None, &placeholder);
            assert_eq!(mark_stale(&store), 1);
            let summary = index(port).await.unwrap();
            assert_eq!((summary.indexed, summary.failed, summary.chunks), (1, 0, expected));
            let refreshed = store.lock().unwrap().stored_chunks(folder, &key).unwrap();
            assert!(refreshed.iter().filter(|(c, _)| c.text.len() > 1200).all(|(_, v)| *v != placeholder));

            // The same model with the default batch size.
            let resolved = rt.resolved_of(ServerKind::Embed).unwrap();
            rt.stop(ServerKind::Embed);
            let small = rt.start(&model, id, ctx, &resolved, &["--embeddings"]).expect("spawn embed server");
            assert!(wait_healthy(small.port, Duration::from_secs(60)).await);

            // The token count a refresh relies on agrees with that limit.
            let client = reqwest::Client::new();
            let words = "one two three four five six seven ".repeat(200);
            let mut input = String::new();
            let mut count = 0;
            for word in words.split_inclusive(' ') {
                input.push_str(word);
                if input.len() > 1200 {
                    count = crate::embed::count_tokens(&client, small.port, &input).await.expect("token count");
                    if count >= crate::refresh::OLD_MAX_TOKENS {
                        break;
                    }
                }
            }
            assert_eq!(count, crate::refresh::OLD_MAX_TOKENS);
            assert!(crate::embed::try_embed(small.port, &[input.clone()]).await.is_ok());
            input.push_str("eight nine");
            assert!(matches!(crate::embed::try_embed(small.port, &[input]).await, Err(EmbedError::Rejected(_))));

            store.lock().unwrap().delete_folder_index(folder).unwrap();
            let summary = index(small.port).await.unwrap();
            eprintln!("{id} with the default batch: {summary:?}");
            assert_eq!((summary.indexed, summary.failed), (1, 0));
            assert!(summary.chunks > expected, "the chunks were split");
            let q = crate::embed::embed_one(small.port, "probe").await.unwrap();
            let hits = store.lock().unwrap().search(&q, summary.chunks as usize).unwrap();
            let last_row = text.trim().lines().last().unwrap();
            assert!(hits.iter().any(|h| h.text.ends_with(last_row)), "the last row is kept");

            drop(store);
            let _ = std::fs::remove_file(&db);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file whose bytes cannot be parsed is remembered, so it is not parsed
    /// again on every run; the folder goes on saying so; and it is read again
    /// as soon as it changes.
    #[tokio::test]
    async fn an_unreadable_file_is_parsed_once_until_it_changes() {
        let dir = temp_dir("unreadable");
        std::fs::write(dir.join("notes.md"), "The pilot starts in February.").unwrap();
        std::fs::write(dir.join("report.docx"), b"this is not a Word document").unwrap();
        let (store, db) = fresh_store("unreadable");
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();
        let port = fake_server(Arc::new(|path, body| {
            Some((200, if path == "/health" { "{}".into() } else { vectors_for(body) }))
        }));

        let first = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((first.indexed, first.unchanged, first.failed), (1, 0, 1));
        assert_eq!(store.lock().unwrap().unreadable_files(folder).unwrap(), 1);
        assert_eq!(store.lock().unwrap().list_folders().unwrap()[0].file_count, 1, "only the readable file counts");

        // Nothing changed: the bad file is skipped without being parsed, and
        // is still reported.
        let second = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((second.indexed, second.unchanged, second.failed), (0, 2, 1));

        // Replaced with a real document: read again, and no longer reported.
        std::fs::write(dir.join("report.docx"), fixtures::docx(&["Annual report", "Customer churn fell to three percent."])).unwrap();
        let third = run(&store, folder, &dir, port).await.unwrap();
        assert_eq!((third.indexed, third.unchanged, third.failed), (1, 1, 0));
        assert_eq!(store.lock().unwrap().list_folders().unwrap()[0].file_count, 2);

        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that was not found counts as deleted only when the scan could
    /// actually see where it was.
    #[test]
    fn files_under_an_unreadable_place_are_not_taken_for_deleted() {
        let root = Path::new("share");
        let p = |rel: &str| path_str(&root.join(rel));
        let known = vec![p("a.md"), p("deleted.md"), p("offline/b.md"), p("offline/deep/c.md"), p("offline-not/d.md")];
        let found = |rels: &[&str]| rels.iter().map(|r| (root.join(r), Kind::Text)).collect::<Vec<_>>();

        // A clean scan: whatever was not found is gone.
        let clean = Scan { files: found(&["a.md"]), ..Scan::default() };
        assert_eq!(gone(&known, &clean).len(), 4);

        // One directory could not be listed: its files are kept, a sibling
        // whose name merely starts the same way is not.
        let partial = Scan { files: found(&["a.md"]), unreadable: vec![root.join("offline")], incomplete: false };
        assert_eq!(gone(&known, &partial), vec![p("deleted.md"), p("offline-not/d.md")]);
        assert_eq!(partial.problems(), 1);

        // The root itself failed, or an error named no path: nothing is removed.
        let root_failed = Scan { unreadable: vec![root.to_path_buf()], ..Scan::default() };
        assert!(gone(&known, &root_failed).is_empty());
        let unknown = Scan { incomplete: true, ..Scan::default() };
        assert!(gone(&known, &unknown).is_empty());
    }

    #[test]
    fn walk_filters_what_is_indexable() {
        let dir = temp_dir("walk");
        std::fs::write(dir.join("notes.md"), "hello").unwrap();
        std::fs::write(dir.join("movie.mp4"), [1, 2, 3]).unwrap();
        std::fs::write(dir.join("empty.txt"), "").unwrap();
        std::fs::write(dir.join(".secret.txt"), "hidden").unwrap();
        std::fs::write(dir.join("package-lock.json"), "{}").unwrap();
        std::fs::write(dir.join("~$draft.docx"), "lock").unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join("node_modules/pkg/index.js"), "x").unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(dir.join("ignored.txt"), "nope").unwrap();

        let found: Vec<String> = walk(&dir)
            .files
            .into_iter()
            .map(|(p, _)| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(found, vec!["notes.md", "src/main.rs"]);

        assert!(is_ignored_relative(Path::new("node_modules/x/y.js")));
        assert!(is_ignored_relative(Path::new(".git/HEAD")));
        assert!(!is_ignored_relative(Path::new("src/main.rs")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Full pipeline against the real embedding server: index a folder holding
    /// every supported format, query it, then change/delete files and confirm
    /// the incremental pass does the minimum work. Run with:
    ///   cargo test --lib indexer::tests::end_to_end -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "requires the Nomic model + bundled llama-server"]
    async fn end_to_end() {
        use crate::runtime::{wait_healthy, Runtime, ServerKind};

        let model = PathBuf::from(std::env::var("APPDATA").unwrap_or_default())
            .join("com.loft.desktop")
            .join("models")
            .join("nomic-embed-text-v1.5.f16.gguf");
        if !model.exists() {
            eprintln!("skip: model not found at {}", model.display());
            return;
        }
        let mut rt = Runtime::new();
        let port = rt
            .spawn(ServerKind::Embed, &model, "nomic-embed-text-v1.5", 8192)
            .expect("spawn embed server");
        assert!(wait_healthy(port, Duration::from_secs(60)).await);
        let embed = EmbedTarget {
            port,
            doc_prefix: "search_document: ".into(),
        };

        // A folder with one file of every supported kind (+ things to skip).
        let dir = temp_dir("e2e");
        std::fs::write(
            dir.join("notes.md"),
            "# Garden log\n\nThe tomato seedlings were moved to the greenhouse on the 4th of May.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("report.docx"),
            fixtures::docx(&["Annual report", "Customer churn fell to three percent after the loyalty scheme launched."]),
        )
        .unwrap();
        std::fs::write(
            dir.join("budget.xlsx"),
            fixtures::xlsx("Budget", &[&["Item", "Cost"], &["Forklift lease", "4800"], &["Warehouse heating", "950"]]),
        )
        .unwrap();
        std::fs::write(
            dir.join("deck.pptx"),
            fixtures::pptx(&["Kickoff", "The mobile app launches in Lisbon first, then Madrid."]),
        )
        .unwrap();
        std::fs::write(
            dir.join("manual.pdf"),
            fixtures::pdf("Descale the espresso machine every ninety days using citric acid."),
        )
        .unwrap();
        // A long file that must split into several chunks.
        let long: String = (0..400)
            .map(|i| format!("Line {i}: the warehouse inventory count for aisle {i} was verified.\n"))
            .collect();
        std::fs::write(dir.join("inventory.txt"), &long).unwrap();
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        std::fs::write(dir.join("node_modules/junk.js"), "skip me").unwrap();
        std::fs::write(dir.join("image.png"), [0u8, 1, 2]).unwrap();

        let db = std::env::temp_dir().join(format!("loft-idx-e2e-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let store = Arc::new(Mutex::new(Store::open(&db).unwrap()));
        let dim = crate::embed::embed_one(port, "probe").await.unwrap().len();
        store.lock().unwrap().ensure_embedding_space("nomic-embed-text-v1.5", dim).unwrap();
        let folder = store.lock().unwrap().add_folder(&path_str(&dir)).unwrap();

        let run = |store: Arc<Mutex<Store>>, embed: EmbedTarget, dir: PathBuf| async move {
            let mut last = Progress::default();
            let summary = index_folder(store, folder, dir, embed, Arc::new(AtomicBool::new(false)), |p| {
                last = p.clone();
            })
            .await
            .expect("index");
            (summary, last)
        };

        // --- first pass: everything is new ---
        let (summary, last) = run(store.clone(), embed.clone(), dir.clone()).await;
        eprintln!("first pass: {summary:?}");
        // The image is tracked even when its invalid bytes yield no OCR text.
        assert_eq!(summary.indexed, 7);
        assert_eq!(summary.failed, 0);
        assert_eq!((last.done, last.total), (7, 7));
        assert!(summary.chunks > 10, "the long file should produce many chunks");

        // --- every format is retrievable ---
        for (question, expect_file, expect_text) in [
            ("where did the tomato plants go", "notes.md", "greenhouse"),
            ("what happened to customer churn", "report.docx", "three percent"),
            ("how much is the forklift lease", "budget.xlsx", "4800"),
            ("which city gets the mobile app first", "deck.pptx", "Lisbon"),
            ("how often should I descale the coffee machine", "manual.pdf", "ninety days"),
        ] {
            let q = crate::embed::embed_one(port, &format!("search_query: {question}")).await.unwrap();
            let hits = store.lock().unwrap().search(&q, 3).unwrap();
            eprintln!("Q: {question}\n   -> {:.3} {} | {}", hits[0].score, hits[0].path, hits[0].text.replace('\n', " "));
            assert!(hits[0].path.ends_with(expect_file), "expected {expect_file}, got {}", hits[0].path);
            assert!(hits[0].text.contains(expect_text));
        }
        // Page / sheet / slide numbers survive for citations.
        let q = crate::embed::embed_one(port, "search_query: which city gets the mobile app first").await.unwrap();
        assert_eq!(store.lock().unwrap().search(&q, 1).unwrap()[0].page, Some(2), "slide 2");

        // --- second pass: nothing changed, nothing re-embedded ---
        let (summary, _) = run(store.clone(), embed.clone(), dir.clone()).await;
        eprintln!("second pass: {summary:?}");
        assert_eq!((summary.indexed, summary.unchanged, summary.removed), (0, 7, 0));

        // --- edit one file, delete another ---
        std::fs::write(dir.join("notes.md"), "# Garden log\n\nThe beehive was relocated next to the orchard in June.\n").unwrap();
        std::fs::remove_file(dir.join("deck.pptx")).unwrap();
        let (summary, _) = run(store.clone(), embed.clone(), dir.clone()).await;
        eprintln!("third pass: {summary:?}");
        assert_eq!((summary.indexed, summary.unchanged, summary.removed), (1, 5, 1));

        let q = crate::embed::embed_one(port, "search_query: where is the beehive").await.unwrap();
        let hits = store.lock().unwrap().search(&q, 3).unwrap();
        assert!(hits[0].text.contains("orchard"));
        assert!(hits.iter().all(|h| !h.path.ends_with("deck.pptx")), "deleted file is gone");
        assert!(hits.iter().all(|h| !h.text.contains("tomato")), "old content is gone");

        // --- cancellation stops promptly ---
        store.lock().unwrap().delete_folder_index(folder).unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let summary = index_folder(store.clone(), folder, dir.clone(), embed.clone(), cancel, |_| {})
            .await
            .unwrap();
        assert!(summary.cancelled);
        assert_eq!(summary.indexed, 0);

        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
