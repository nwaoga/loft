//! M4 — indexing jobs, file watching and the folder commands.
//!
//! Wraps the Tauri-free indexer core with:
//!  * a per-folder job queue (one index run at a time across all folders;
//!    requests made while a run is in flight coalesce into one follow-up run),
//!  * file-system watchers with debouncing, so edits re-index automatically,
//!  * the `list/add/reindex/cancel/delete_index/remove` folder commands,
//!  * `folders:changed` events so the UI can refresh.
//!
//! Folder statuses: `pending` (waiting to be indexed), `indexing`, `ready`,
//! `error`, `idle` (the user deleted its index — left alone until they
//! ask for a re-index or add the folder again), and `stopped` (the user
//! stopped indexing — left alone until they ask for a re-index).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{EventKind, RecursiveMode, Watcher};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::indexer::{self, EmbedTarget, Progress};
use crate::runtime::ServerState;
use crate::AppState;

struct Job {
    /// A run is wanted; the bool is "force a full re-index".
    pending: Option<bool>,
    /// Set to stop the run currently in flight.
    cancel: Arc<AtomicBool>,
}

pub struct IndexState {
    jobs: Mutex<HashMap<i64, Job>>,
    /// Serialises index runs and index-deleting operations.
    lock: Arc<tokio::sync::Mutex<()>>,
    progress: Mutex<HashMap<i64, Progress>>,
    errors: Mutex<HashMap<i64, String>>,
    /// Soft notes (partial index, etc.) — not failures.
    notes: Mutex<HashMap<i64, String>>,
    watchers: Mutex<HashMap<i64, notify::RecommendedWatcher>>,
    /// Folders whose path was missing when Rebuild was asked for. The poller
    /// for missing folders takes these in, so a path that returns before the
    /// poller saw it gone is still picked up.
    awaiting_path: Mutex<HashSet<i64>>,
    watch_tx: UnboundedSender<i64>,
}

impl IndexState {
    pub fn new() -> (Self, UnboundedReceiver<i64>) {
        let (watch_tx, watch_rx) = unbounded_channel();
        (
            IndexState {
                jobs: Mutex::new(HashMap::new()),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                progress: Mutex::new(HashMap::new()),
                errors: Mutex::new(HashMap::new()),
                notes: Mutex::new(HashMap::new()),
                watchers: Mutex::new(HashMap::new()),
                awaiting_path: Mutex::new(HashSet::new()),
                watch_tx,
            },
            watch_rx,
        )
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FolderInfo {
    id: String,
    path: String,
    status: String,
    file_count: u32,
    chunk_count: u32,
    is_library: bool,
    progress: Option<Progress>,
    error: Option<String>,
    note: Option<String>,
}

fn parse_id(id: &str) -> Result<i64, String> {
    id.parse::<i64>().map_err(|_| format!("bad folder id: {id}"))
}

fn emit_changed(app: &AppHandle) {
    let _ = app.emit("folders:changed", ());
}

fn set_status(app: &AppHandle, folder_id: i64, status: &str) {
    let state = app.state::<AppState>();
    let _ = state.store.lock().unwrap().set_folder_status(folder_id, status);
}

fn set_error(app: &AppHandle, folder_id: i64, error: Option<String>) {
    let state = app.state::<AppState>();
    let mut errors = state.index.errors.lock().unwrap();
    match error {
        Some(e) => {
            errors.insert(folder_id, e);
        }
        None => {
            errors.remove(&folder_id);
        }
    }
}

fn set_note(app: &AppHandle, folder_id: i64, note: Option<String>) {
    let state = app.state::<AppState>();
    let mut notes = state.index.notes.lock().unwrap();
    match note {
        Some(n) => {
            notes.insert(folder_id, n);
        }
        None => {
            notes.remove(&folder_id);
        }
    }
}

/// The running embedding server, if it is ready.
fn embed_target(app: &AppHandle) -> Option<EmbedTarget> {
    let state = app.state::<AppState>();
    let (port, model_id) = {
        let rt = state.runtime.lock().unwrap();
        if rt.embed_state != ServerState::Ready {
            return None;
        }
        let server = rt.embed.as_ref()?;
        (server.port, server.model_id.clone())
    };
    let doc_prefix = state
        .entry(&model_id)
        .map(|e| e.doc_prefix.clone())
        .unwrap_or_default();
    Some(EmbedTarget { port, doc_prefix })
}

/// The picture model chosen in Settings, ready to be started on first use.
/// `None` when picture descriptions are off or the model is not downloaded.
fn picture_describer(app: &AppHandle) -> Option<crate::vision::Describer> {
    let state = app.state::<AppState>();
    let id = state.selection.lock().unwrap().vision.clone()?;
    let entry = state.entry(&id)?;
    if entry.mmproj_file.is_empty() || !state.is_installed(entry) {
        return None;
    }
    let (model, mmproj) = (state.model_path(entry), state.models_dir.join(&entry.mmproj_file));
    let app = app.clone();
    Some(crate::vision::Describer::new(move || {
        let state = app.state::<AppState>();
        let mut runtime = state.runtime.lock().unwrap();
        runtime.spawn_vision(&model, &mmproj, &id)
    }))
}

/// Read the indexed pictures again: called when picture descriptions are
/// turned on, off, or switched to another model. Returns how many pictures.
/// Stopped and idle folders keep their existing picture records.
pub fn reread_pictures(app: &AppHandle) -> Result<usize, String> {
    let (forgotten, folders) = {
        let state = app.state::<AppState>();
        let mut store = state.store.lock().unwrap();
        pictures_to_reread(&mut store)?
    };
    for folder in folders {
        request_index(app, folder.id, false);
    }
    emit_changed(app);
    Ok(forgotten)
}

/// Forget pictures only in folders that will actually be reindexed.
fn pictures_to_reread(
    store: &mut crate::store::Store,
) -> Result<(usize, Vec<crate::store::FolderRow>), String> {
    let folders = store.list_folders()?;
    let mut forgotten = 0;
    let mut reindex = Vec::new();
    for folder in folders {
        if should_reindex_after_picture_change(&folder.status) {
            forgotten += store.forget_kind_in_folder(folder.id, "image")?;
            reindex.push(folder);
        }
    }
    Ok((forgotten, reindex))
}

// ------------------------------- jobs ------------------------------------

/// Ask for `folder_id` to be (re)indexed. `force` rebuilds it from scratch.
pub fn request_index(app: &AppHandle, folder_id: i64, force: bool) {
    let spawn_worker = {
        let state = app.state::<AppState>();
        let mut jobs = state.index.jobs.lock().unwrap();
        match jobs.get_mut(&folder_id) {
            Some(job) => {
                // Coalesce with the queued/running job.
                job.pending = Some(job.pending.unwrap_or(false) || force);
                if force {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                false
            }
            None => {
                jobs.insert(
                    folder_id,
                    Job {
                        pending: Some(force),
                        cancel: Arc::new(AtomicBool::new(false)),
                    },
                );
                true
            }
        }
    };
    if spawn_worker {
        tauri::async_runtime::spawn(worker(app.clone(), folder_id));
    }
}

/// Stop any run for this folder and drop queued requests.
fn cancel_folder(app: &AppHandle, folder_id: i64) {
    let state = app.state::<AppState>();
    let mut jobs = state.index.jobs.lock().unwrap();
    if let Some(job) = jobs.get_mut(&folder_id) {
        job.pending = None;
        job.cancel.store(true, Ordering::Relaxed);
    }
}

async fn worker(app: AppHandle, folder_id: i64) {
    loop {
        // Take the next request, or retire this worker.
        let next = {
            let state = app.state::<AppState>();
            let mut jobs = state.index.jobs.lock().unwrap();
            let taken = jobs.get_mut(&folder_id).and_then(|job| {
                job.pending.take().map(|force| {
                    job.cancel = Arc::new(AtomicBool::new(false));
                    (force, job.cancel.clone())
                })
            });
            if taken.is_none() {
                jobs.remove(&folder_id);
            }
            taken
        };
        let Some((force, cancel)) = next else {
            break;
        };

        let lock = app.state::<AppState>().index.lock.clone();
        let guard = lock.lock().await;
        run_job(&app, folder_id, force, cancel).await;
        drop(guard);
    }
}

fn follow_up_queued(app: &AppHandle, folder_id: i64) -> bool {
    let state = app.state::<AppState>();
    let jobs = state.index.jobs.lock().unwrap();
    jobs.get(&folder_id).and_then(|job| job.pending).is_some()
}

fn mark_stopped(app: &AppHandle, folder_id: i64) {
    set_status(app, folder_id, "stopped");
    set_error(app, folder_id, None);
}

async fn run_job(app: &AppHandle, folder_id: i64, force: bool, cancel: Arc<AtomicBool>) {
    if cancel.load(Ordering::Relaxed) {
        if !follow_up_queued(app, folder_id) {
            mark_stopped(app, folder_id);
            emit_changed(app);
        }
        return;
    }
    // An indexing run keeps the embedding server where it is: a change of
    // engine waits until the run has ended.
    let _busy = crate::engine::begin(app, &[crate::inference::Engine::Embed]);
    let (store, folder) = {
        let state = app.state::<AppState>();
        let folder = state.store.lock().unwrap().folder(folder_id).ok().flatten();
        (state.store.clone(), folder)
    };
    let Some(folder) = folder else {
        return; // removed in the meantime
    };

    if cancel.load(Ordering::Relaxed) {
        if !follow_up_queued(app, folder_id) {
            mark_stopped(app, folder_id);
            emit_changed(app);
        }
        return;
    }
    // Before the embedding check, so a Rebuild asked for while no model is
    // running still gets its watcher.
    if force {
        watch_for_rebuild(app, folder_id, &folder.path);
    }
    let Some(target) = embed_target(app) else {
        set_status(app, folder_id, "pending");
        set_note(app, folder_id, None);
        set_error(
            app,
            folder_id,
            Some("Choose an embedding model in Settings to index this folder.".into()),
        );
        emit_changed(app);
        return;
    };
    let root = PathBuf::from(&folder.path);
    if !root.is_dir() {
        set_status(app, folder_id, "error");
        set_note(app, folder_id, None);
        set_error(app, folder_id, Some("Folder not found.".into()));
        emit_changed(app);
        return;
    }

    if force {
        if let Err(err) = store.lock().unwrap().delete_folder_index(folder_id) {
            set_status(app, folder_id, "error");
            set_note(app, folder_id, None);
            set_error(app, folder_id, Some(err));
            emit_changed(app);
            return;
        }
    }
    if cancel.load(Ordering::Relaxed) {
        if !follow_up_queued(app, folder_id) {
            mark_stopped(app, folder_id);
            emit_changed(app);
        }
        return;
    }
    set_status(app, folder_id, "indexing");
    set_error(app, folder_id, None);
    set_note(app, folder_id, None);
    emit_changed(app);

    // Started only if a picture actually needs describing; stopped when this
    // run ends (it is dropped below).
    let describer = picture_describer(app);
    let progress_app = app.clone();
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let result = indexer::index_folder_with(store, folder_id, root, target, describer.as_ref(), cancel, move |p| {
        let state = progress_app.state::<AppState>();
        state.index.progress.lock().unwrap().insert(folder_id, p.clone());
        // Throttle UI refreshes; always send the final tick.
        if last_emit.elapsed() >= Duration::from_millis(300) || p.done == p.total {
            last_emit = Instant::now();
            emit_changed(&progress_app);
        }
    })
    .await;
    drop(describer);

    app.state::<AppState>()
        .index
        .progress
        .lock()
        .unwrap()
        .remove(&folder_id);

    match result {
        Ok(summary) if summary.cancelled => {
            if follow_up_queued(app, folder_id) {
                set_status(app, folder_id, "pending");
            } else {
                mark_stopped(app, folder_id);
            }
        }
        Ok(summary) => {
            set_status(app, folder_id, "ready");
            set_error(app, folder_id, None);
            // Partial / skipped-file messages are informational, not failures.
            set_note(app, folder_id, run_note(summary.failed, summary.partial, summary.unscanned));
        }
        Err(err) => {
            set_status(app, folder_id, "error");
            set_note(app, folder_id, None);
            set_error(app, folder_id, Some(err));
        }
    }
    emit_changed(app);
}

/// What the folder shows after a run, when something was left out.
fn run_note(failed: u32, partial: u32, unscanned: u32) -> Option<String> {
    let files = |n: u32| if n == 1 { "file" } else { "files" };
    let mut notes = Vec::new();
    if failed > 0 {
        notes.push(format!("{failed} {} could not be read.", files(failed)));
    }
    if partial > 0 {
        let (verb, each) = if partial == 1 { ("was", "") } else { ("were", " each") };
        notes.push(format!(
            "{partial} very large {} {verb} only partly indexed (the first {} chunks{each}).",
            files(partial),
            indexer::MAX_CHUNKS_PER_FILE,
        ));
    }
    if unscanned > 0 {
        notes.push("Part of this folder could not be opened, so what was indexed from it before has been kept.".to_string());
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

#[cfg(test)]
mod note_tests {
    use super::{
        auto_index_on_embed_ready, folders_returned_from_missing, left_alone_until_rebuild,
        folder_note, missing_folder_ids, needs_resuming, pictures_to_reread, process_drop, run_note,
        should_index_when_added, should_reindex_after_picture_change, status_after_user_cancel,
    };

    #[test]
    fn only_unfinished_folders_are_resumed() {
        for status in ["error", "pending", "indexing"] {
            assert!(needs_resuming(status), "{status}");
        }
        // 'idle' is an index the user deleted on purpose.
        // 'stopped' is indexing the user cancelled on purpose.
        for status in ["ready", "idle", "stopped"] {
            assert!(!needs_resuming(status), "{status}");
        }
    }

    #[test]
    fn a_cancelled_folder_is_not_resumed() {
        assert_eq!(status_after_user_cancel(), "stopped");
        assert!(left_alone_until_rebuild("stopped"));
        assert!(left_alone_until_rebuild("idle"));
        assert!(!left_alone_until_rebuild("pending"));
        assert!(!needs_resuming(status_after_user_cancel()));
        assert!(!auto_index_on_embed_ready(status_after_user_cancel()));
        let offer = folder_note(None, true).unwrap();
        assert!(offer.contains("Rebuild"), "{offer}");
        assert_eq!(folder_note(Some("1 file could not be read.".into()), false).as_deref(), Some("1 file could not be read."));
        let both = folder_note(Some("1 file could not be read.".into()), true).unwrap();
        assert!(both.starts_with("1 file could not be read."));
        assert!(both.contains("Rebuild"));
        assert!(folder_note(None, false).is_none());

        let path = std::env::temp_dir().join(format!(
            "loft-cancel-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&path);
        let store = crate::store::Store::open(&path).unwrap();
        let folder = store.add_folder("/docs").unwrap();
        store.set_folder_status(folder, "pending").unwrap();
        // Stop works even after the worker has retired: persist the cancelled
        // status, then treat that folder as finished for resume / embed-ready.
        store
            .set_folder_status(folder, status_after_user_cancel())
            .unwrap();
        let row = store.folder(folder).unwrap().unwrap();
        assert_eq!(row.status, "stopped");
        assert!(!needs_resuming(&row.status));
        assert!(!auto_index_on_embed_ready(&row.status));
        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_stopped_folder_is_not_restarted_by_pictures_or_a_model_change() {
        assert!(!should_reindex_after_picture_change("stopped"));
        assert!(!should_reindex_after_picture_change("idle"));
        assert!(should_reindex_after_picture_change("ready"));
        assert!(should_reindex_after_picture_change("pending"));

        let path = std::env::temp_dir().join(format!(
            "loft-stopped-model-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&path);
        let mut store = crate::store::Store::open(&path).unwrap();
        store.ensure_embedding_space("model-a", 2).unwrap();
        let stopped = store.add_folder("/stopped").unwrap();
        let ready = store.add_folder("/ready").unwrap();
        store.set_folder_status(stopped, "stopped").unwrap();
        store.set_folder_status(ready, "ready").unwrap();

        assert!(store.ensure_embedding_space("model-b", 4).unwrap());
        let stopped_row = store.folder(stopped).unwrap().unwrap();
        let ready_row = store.folder(ready).unwrap().unwrap();
        assert_eq!(stopped_row.status, "stopped");
        assert_eq!(ready_row.status, "pending");
        assert!(!auto_index_on_embed_ready(&stopped_row.status));
        assert!(auto_index_on_embed_ready(&ready_row.status));
        assert!(!should_reindex_after_picture_change(&stopped_row.status));

        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_drop_does_not_reindex_a_stopped_library() {
        assert!(!should_index_when_added("stopped"));
        assert!(should_index_when_added("idle"));
        assert!(should_index_when_added("ready"));
        assert!(should_index_when_added("pending"));

        let db = std::env::temp_dir().join(format!(
            "loft-drop-stop-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&db);
        let store = crate::store::Store::open(&db).unwrap();
        let library_id = store.add_folder("/library").unwrap();
        store.set_folder_status(library_id, "stopped").unwrap();

        let root = std::env::temp_dir().join(format!(
            "loft-drop-stop-files-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir(&root).unwrap();
        let library = root.join("Library");
        std::fs::create_dir(&library).unwrap();
        let note = root.join("note.txt");
        std::fs::write(&note, "dropped while stopped").unwrap();
        let (result, job) = process_drop(
            vec![note.to_string_lossy().into_owned()],
            &library,
            || Ok(library_id),
            |_| panic!("unexpected folder"),
        );
        assert_eq!(result.added, ["note.txt"]);
        assert_eq!(job, Some(library_id));
        assert!(library.join("note.txt").is_file());

        let row = store.folder(library_id).unwrap().unwrap();
        assert_eq!(row.status, "stopped");
        assert!(!should_index_when_added(&row.status));

        // Delete Index leaves the library idle; a later duplicate drop still
        // asks for indexing so the missing records can be recovered.
        store.set_folder_status(library_id, "idle").unwrap();
        let idle = store.folder(library_id).unwrap().unwrap();
        assert_eq!(idle.status, "idle");
        assert!(should_index_when_added(&idle.status));

        drop(store);
        let _ = std::fs::remove_file(&db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_picture_change_keeps_pictures_in_a_stopped_folder() {
        let path = std::env::temp_dir().join(format!(
            "loft-stopped-pictures-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&path);
        let mut store = crate::store::Store::open(&path).unwrap();
        store.ensure_embedding_space("model-a", 2).unwrap();
        let stopped = store.add_folder("/stopped").unwrap();
        let idle = store.add_folder("/idle").unwrap();
        let ready = store.add_folder("/ready").unwrap();
        store.set_folder_status(stopped, "stopped").unwrap();
        store.set_folder_status(idle, "idle").unwrap();
        store.set_folder_status(ready, "ready").unwrap();

        let record = crate::store::FileRecord {
            hash: "h".into(),
            mtime: 1,
            size: 1,
        };
        let picture = crate::store::ChunkInput {
            text: "a chart".into(),
            page: None,
        };
        store
            .replace_file(stopped, "/stopped/chart.png", &record, "image", &[picture.clone()], &[vec![0.1, 0.2]])
            .unwrap();
        store
            .replace_file(idle, "/idle/chart.png", &record, "image", &[picture.clone()], &[vec![0.3, 0.4]])
            .unwrap();
        store
            .replace_file(ready, "/ready/chart.png", &record, "image", &[picture], &[vec![0.5, 0.6]])
            .unwrap();

        let (forgotten, reindex) = pictures_to_reread(&mut store).unwrap();
        assert_eq!(forgotten, 1);
        assert_eq!(reindex.iter().map(|folder| folder.id).collect::<Vec<_>>(), vec![ready]);
        assert_eq!(store.file_paths(stopped).unwrap(), vec!["/stopped/chart.png".to_string()]);
        assert_eq!(store.file_paths(idle).unwrap(), vec!["/idle/chart.png".to_string()]);
        assert!(store.file_paths(ready).unwrap().is_empty());
        assert_eq!(store.folder(stopped).unwrap().unwrap().status, "stopped");
        assert_eq!(store.folder(idle).unwrap().unwrap().status, "idle");

        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_missing_folder_is_resumed_when_its_path_returns() {
        let root = std::env::temp_dir().join(format!(
            "loft-missing-drive-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let gone = root.join("gone");
        let stopped_path = root.join("stopped");
        let idle_path = root.join("idle");
        std::fs::create_dir_all(&stopped_path).unwrap();
        std::fs::create_dir_all(&idle_path).unwrap();

        let db = root.join("index.db");
        let store = crate::store::Store::open(&db).unwrap();
        let missing = store.add_folder(&gone.to_string_lossy()).unwrap();
        let stopped = store.add_folder(&stopped_path.to_string_lossy()).unwrap();
        let idle = store.add_folder(&idle_path.to_string_lossy()).unwrap();
        store.set_folder_status(missing, "error").unwrap();
        store.set_folder_status(stopped, "stopped").unwrap();
        store.set_folder_status(idle, "idle").unwrap();

        let folders = store.list_folders().unwrap();
        let missing_ids = missing_folder_ids(&folders);
        assert!(missing_ids.contains(&missing));
        assert!(!missing_ids.contains(&stopped));
        assert!(folders_returned_from_missing(&folders, &missing_ids).is_empty());

        std::fs::create_dir_all(&gone).unwrap();
        std::fs::remove_dir_all(&stopped_path).unwrap();
        std::fs::remove_dir_all(&idle_path).unwrap();
        let gone_again = missing_folder_ids(&store.list_folders().unwrap());
        assert!(gone_again.contains(&stopped));
        assert!(gone_again.contains(&idle));

        std::fs::create_dir_all(&stopped_path).unwrap();
        std::fs::create_dir_all(&idle_path).unwrap();
        let returned = store.list_folders().unwrap();
        let resumed = folders_returned_from_missing(&returned, &missing_ids);
        assert_eq!(resumed.iter().map(|folder| folder.id).collect::<Vec<_>>(), vec![missing]);
        assert_eq!(store.folder(missing).unwrap().unwrap().status, "error");
        assert_eq!(store.folder(stopped).unwrap().unwrap().status, "stopped");
        assert_eq!(store.folder(idle).unwrap().unwrap().status, "idle");

        let stopped_and_idle_returned = folders_returned_from_missing(&returned, &gone_again);
        assert!(stopped_and_idle_returned.is_empty());

        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn adding_a_stopped_folder_again_leaves_it_stopped() {
        use super::{index_library_after_drop, register_folder, AddDocumentsResult};
        let db = std::env::temp_dir().join(format!("loft-readd-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let store = crate::store::Store::open(&db).unwrap();

        let (id, index) = register_folder(&store, "/docs").unwrap();
        assert!(index, "a new folder is indexed");
        for status in ["pending", "indexing", "ready", "error", "idle"] {
            store.set_folder_status(id, status).unwrap();
            assert_eq!(register_folder(&store, "/docs").unwrap(), (id, true), "{status}");
        }
        store.set_folder_status(id, "stopped").unwrap();
        assert_eq!(register_folder(&store, "/docs").unwrap(), (id, false));
        assert_eq!(store.folder(id).unwrap().unwrap().status, "stopped");

        // The drop's result says when the library was left stopped.
        let mut result = AddDocumentsResult { added: vec!["note.txt".into()], ..Default::default() };
        assert!(index_library_after_drop(&mut result, Some("ready")));
        assert!(!result.library_stopped);
        assert!(!index_library_after_drop(&mut result, None));
        assert!(!result.library_stopped);
        assert!(!index_library_after_drop(&mut result, Some("stopped")));
        result.folders_stopped.push("docs".into());
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["added"][0], "note.txt");
        assert_eq!(json["libraryStopped"], true);
        assert_eq!(json["foldersStopped"][0], "docs");
        assert!(json["foldersAdded"].as_array().unwrap().is_empty());

        drop(store);
        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn rebuild_starts_a_watcher_the_folder_lacks() {
        use super::{left_alone_returned_from_missing, rebuild_watch, RebuildWatch};
        use std::collections::HashSet;
        let root = std::env::temp_dir().join(format!("loft-rebuild-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dir = root.join("drive");
        let path = dir.to_string_lossy().into_owned();
        let store = crate::store::Store::open(&root.join("index.db")).unwrap();
        let id = store.add_folder(&path).unwrap();

        // Missing at Rebuild, with or without a leftover watcher.
        assert_eq!(rebuild_watch(false, &path), RebuildWatch::WaitForPath);
        assert_eq!(rebuild_watch(true, &path), RebuildWatch::WaitForPath);

        // The path returns before the poller saw it gone: what Rebuild noted
        // is enough for it to be picked up.
        store.set_folder_status(id, "error").unwrap();
        std::fs::create_dir(&dir).unwrap();
        let folders = store.list_folders().unwrap();
        let noted = HashSet::from([id]);
        assert_eq!(folders_returned_from_missing(&folders, &noted).len(), 1);
        assert!(left_alone_returned_from_missing(&folders, &noted).is_empty());

        // A stopped folder that returns loses its old watcher, and is not resumed.
        store.set_folder_status(id, "stopped").unwrap();
        let folders = store.list_folders().unwrap();
        assert_eq!(left_alone_returned_from_missing(&folders, &noted), vec![id]);
        assert!(left_alone_returned_from_missing(&folders, &HashSet::new()).is_empty());
        assert!(folders_returned_from_missing(&folders, &noted).is_empty());

        assert_eq!(rebuild_watch(false, &path), RebuildWatch::Start);
        assert_eq!(rebuild_watch(true, &path), RebuildWatch::Keep, "no second watcher");

        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_tree_includes_sample_docs() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("sample-docs");
        assert!(path.is_dir(), "sample-docs is packaged from the repository root");
        assert!(super::first_existing_dir([path]).is_some());
    }

    #[test]
    fn a_run_says_what_was_left_out() {
        assert_eq!(run_note(0, 0, 0), None);
        assert_eq!(run_note(1, 0, 0).as_deref(), Some("1 file could not be read."));
        assert_eq!(
            run_note(0, 0, 2).as_deref(),
            Some("Part of this folder could not be opened, so what was indexed from it before has been kept.")
        );
        assert_eq!(run_note(0, 1, 0).as_deref(), Some("1 very large file was only partly indexed (the first 2000 chunks)."));
        assert_eq!(
            run_note(3, 2, 0).as_deref(),
            Some("3 files could not be read. 2 very large files were only partly indexed (the first 2000 chunks each).")
        );
    }
}

// ------------------------------ watching ---------------------------------

/// Watch `path` recursively; changes are debounced into index requests.
pub fn start_watcher(app: &AppHandle, folder_id: i64, path: &str) {
    let state = app.state::<AppState>();
    let tx = state.index.watch_tx.clone();
    let root = PathBuf::from(path);
    let watch_root = root.clone();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(event) = res else { return };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        // Ignore churn inside hidden / dependency / build directories.
        let relevant = event.paths.iter().any(|p| match p.strip_prefix(&root) {
            Ok(rel) => !indexer::is_ignored_relative(rel),
            Err(_) => true,
        });
        if relevant {
            let _ = tx.send(folder_id);
        }
    });
    match watcher {
        Ok(mut watcher) => {
            if let Err(err) = watcher.watch(Path::new(&watch_root), RecursiveMode::Recursive) {
                eprintln!("Loft: cannot watch {path}: {err}");
                return;
            }
            state.index.watchers.lock().unwrap().insert(folder_id, watcher);
        }
        Err(err) => eprintln!("Loft: cannot create watcher for {path}: {err}"),
    }
}

fn is_watched(app: &AppHandle, folder_id: i64) -> bool {
    app.state::<AppState>().index.watchers.lock().unwrap().contains_key(&folder_id)
}

/// What Rebuild does about a folder's file watcher.
#[derive(Debug, PartialEq)]
enum RebuildWatch {
    /// It has one already.
    Keep,
    /// It has none: its path was missing at launch, or went away since.
    Start,
    /// Its path is missing. Watching starts when the path returns.
    WaitForPath,
}

fn rebuild_watch(watched: bool, path: &str) -> RebuildWatch {
    if !folder_path_available(path) {
        RebuildWatch::WaitForPath
    } else if watched {
        RebuildWatch::Keep
    } else {
        RebuildWatch::Start
    }
}

/// Make sure a folder being rebuilt is watched for later changes.
fn watch_for_rebuild(app: &AppHandle, folder_id: i64, path: &str) {
    match rebuild_watch(is_watched(app, folder_id), path) {
        RebuildWatch::Keep => {}
        RebuildWatch::Start => start_watcher(app, folder_id, path),
        RebuildWatch::WaitForPath => {
            stop_watcher(app, folder_id); // one left over from before the path went
            app.state::<AppState>().index.awaiting_path.lock().unwrap().insert(folder_id);
        }
    }
}

fn stop_watcher(app: &AppHandle, folder_id: i64) {
    let state = app.state::<AppState>();
    state.index.watchers.lock().unwrap().remove(&folder_id);
}

/// Collect watcher events until things go quiet, then index the dirty folders.
pub fn spawn_debouncer(app: AppHandle, mut rx: UnboundedReceiver<i64>) {
    tauri::async_runtime::spawn(async move {
        while let Some(first) = rx.recv().await {
            let mut dirty = HashSet::from([first]);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                let quiet = tokio::time::sleep(Duration::from_millis(1500));
                tokio::select! {
                    more = rx.recv() => match more {
                        Some(id) => { dirty.insert(id); }
                        None => return,
                    },
                    _ = quiet => break,
                }
                if tokio::time::Instant::now() >= deadline {
                    break; // constant churn: index anyway
                }
            }
            for folder_id in dirty {
                let status = {
                    let state = app.state::<AppState>();
                    let folder = state.store.lock().unwrap().folder(folder_id).ok().flatten();
                    folder.map(|f| f.status)
                };
                // 'idle' / 'stopped' = the user deleted the index or stopped
                // indexing; don't rebuild it behind their back.
                if matches!(status.as_deref(), Some(s) if !left_alone_until_rebuild(s)) {
                    request_index(&app, folder_id, false);
                }
            }
        }
    });
}

/// Called whenever the embedding server becomes ready (app start, or a model
/// switch): make the vector table match the model, then bring every folder up
/// to date except idle and stopped ones. A model change resets the index, so
/// those passes re-embed everything.
///
/// Returns false when the index could not be prepared (the probe failed, say),
/// so the caller knows to try again the next time the server is ready.
pub async fn on_embed_ready(app: AppHandle) -> bool {
    let (port, model_id) = {
        let state = app.state::<AppState>();
        let rt = state.runtime.lock().unwrap();
        match rt.embed.as_ref() {
            Some(server) => (server.port, server.model_id.clone()),
            None => return false,
        }
    };
    let dim = match crate::embed::embed_one(port, "dimension probe").await {
        Ok(v) => v.len(),
        Err(err) => {
            eprintln!("Loft: embedding probe failed: {err}");
            return false;
        }
    };
    let folders = {
        let state = app.state::<AppState>();
        let mut store = state.store.lock().unwrap();
        if let Err(err) = store.ensure_embedding_space(&model_id, dim) {
            eprintln!("Loft: could not prepare the vector index: {err}");
            return false;
        }
        let rows = store.list_folders().unwrap_or_default();
        rows
    };
    for folder in folders {
        let watching = app
            .state::<AppState>()
            .index
            .watchers
            .lock()
            .unwrap()
            .contains_key(&folder.id);
        if !watching {
            start_watcher(&app, folder.id, &folder.path);
        }
        if auto_index_on_embed_ready(&folder.status) {
            request_index(&app, folder.id, false);
        }
    }
    emit_changed(&app);
    true
}

/// Called when the embedding server is ready again with the model the index
/// was already built with: after a crash and restart, or a change of device.
/// The index itself is fine, but a run that the server's stopping cut short
/// left its folder in `error` (or `pending`, or `indexing`), and nothing else
/// would start it again. Folders that are `ready`, `idle`, or `stopped` are left alone.
pub fn resume_interrupted(app: &AppHandle) {
    let folders = {
        let state = app.state::<AppState>();
        let rows = state.store.lock().unwrap().list_folders().unwrap_or_default();
        rows
    };
    let mut resumed = false;
    for folder in folders {
        if !needs_resuming(&folder.status) {
            continue;
        }
        let watching = app
            .state::<AppState>()
            .index
            .watchers
            .lock()
            .unwrap()
            .contains_key(&folder.id);
        if !watching {
            start_watcher(app, folder.id, &folder.path);
        }
        request_index(app, folder.id, false);
        resumed = true;
    }
    if resumed {
        emit_changed(app);
    }
}

/// How often to look for a drive or folder path that was missing and is back.
const MISSING_FOLDER_POLL: Duration = Duration::from_secs(5);

fn folder_path_available(path: &str) -> bool {
    Path::new(path).is_dir()
}

fn missing_folder_ids(folders: &[crate::store::FolderRow]) -> HashSet<i64> {
    folders
        .iter()
        .filter(|folder| !folder_path_available(&folder.path))
        .map(|folder| folder.id)
        .collect()
}

/// Folders whose path was missing and is a directory again. Idle and stopped
/// folders stay put until Rebuild.
fn folders_returned_from_missing(
    folders: &[crate::store::FolderRow],
    previously_missing: &HashSet<i64>,
) -> Vec<crate::store::FolderRow> {
    folders
        .iter()
        .filter(|folder| {
            previously_missing.contains(&folder.id)
                && folder_path_available(&folder.path)
                && !left_alone_until_rebuild(&folder.status)
        })
        .cloned()
        .collect()
}

/// Idle and stopped folders whose path was missing and is back. They are not
/// resumed, but a watcher from before the path went no longer works, so it
/// is dropped and a later Rebuild starts a new one.
fn left_alone_returned_from_missing(
    folders: &[crate::store::FolderRow],
    previously_missing: &HashSet<i64>,
) -> Vec<i64> {
    folders
        .iter()
        .filter(|folder| {
            previously_missing.contains(&folder.id)
                && left_alone_until_rebuild(&folder.status)
                && folder_path_available(&folder.path)
        })
        .map(|folder| folder.id)
        .collect()
}

/// Watch for a drive or folder that was missing at launch, or disappeared
/// later, and pick it up when the path is available again.
pub fn spawn_missing_folder_watch(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut missing = {
            let state = app.state::<AppState>();
            let folders = state.store.lock().unwrap().list_folders().unwrap_or_default();
            missing_folder_ids(&folders)
        };
        loop {
            tokio::time::sleep(MISSING_FOLDER_POLL).await;
            let folders = {
                let state = app.state::<AppState>();
                let rows = state.store.lock().unwrap().list_folders().unwrap_or_default();
                rows
            };
            missing.extend(app.state::<AppState>().index.awaiting_path.lock().unwrap().drain());
            let returned = folders_returned_from_missing(&folders, &missing);
            for folder_id in left_alone_returned_from_missing(&folders, &missing) {
                stop_watcher(&app, folder_id);
            }
            missing = missing_folder_ids(&folders);
            if returned.is_empty() {
                continue;
            }
            for folder in returned {
                stop_watcher(&app, folder.id);
                start_watcher(&app, folder.id, &folder.path);
                request_index(&app, folder.id, false);
            }
            emit_changed(&app);
        }
    });
}

/// True for a folder whose last run did not finish.
fn needs_resuming(status: &str) -> bool {
    matches!(status, "error" | "pending" | "indexing")
}

/// Status stored when the user stops indexing.
fn status_after_user_cancel() -> &'static str {
    "stopped"
}

/// Folders the user deleted the index of, or stopped, stay put until Rebuild.
fn left_alone_until_rebuild(status: &str) -> bool {
    matches!(status, "idle" | "stopped")
}

/// App start / embed-ready indexing skips folders the user left alone.
/// A model change resets the vector table but leaves stopped folders stopped.
fn auto_index_on_embed_ready(status: &str) -> bool {
    status != "idle" && status != "stopped"
}

/// Picture-description changes re-read indexed pictures, except in folders
/// the user deleted the index of or stopped.
fn should_reindex_after_picture_change(status: &str) -> bool {
    !left_alone_until_rebuild(status)
}

/// A drop may copy files into the library, and a folder already in Loft may
/// be dropped or picked again, but a stopped folder stays stopped until
/// Rebuild. New folders (`pending`) are indexed, and idle ones still recover
/// after Delete Index.
fn should_index_when_added(status: &str) -> bool {
    status != "stopped"
}

// ------------------------------ commands ---------------------------------

fn folder_note(run: Option<String>, uncertain: bool) -> Option<String> {
    let rebuild = uncertain.then_some(crate::store::Store::refresh_rebuild_note());
    match (run, rebuild) {
        (Some(run), Some(rebuild)) => Some(format!("{run} {rebuild}")),
        (Some(run), None) => Some(run),
        (None, Some(rebuild)) => Some(rebuild.to_string()),
        (None, None) => None,
    }
}

fn folder_info(state: &AppState, row: crate::store::FolderRow) -> FolderInfo {
    let is_library = Path::new(&row.path) == state.library_dir.as_path();
    let uncertain = state.store.lock().unwrap().needs_refresh_rebuild(row.id).unwrap_or(false);
    FolderInfo {
        id: row.id.to_string(),
        progress: state.index.progress.lock().unwrap().get(&row.id).cloned(),
        error: state.index.errors.lock().unwrap().get(&row.id).cloned(),
        note: folder_note(state.index.notes.lock().unwrap().get(&row.id).cloned(), uncertain),
        path: row.path,
        status: row.status,
        file_count: row.file_count,
        chunk_count: row.chunk_count,
        is_library,
    }
}

#[tauri::command]
pub fn list_folders(state: State<AppState>) -> Result<Vec<FolderInfo>, String> {
    let rows = state.store.lock().unwrap().list_folders()?;
    Ok(rows.into_iter().map(|row| folder_info(&state, row)).collect())
}

#[tauri::command]
pub async fn add_folder(app: AppHandle) -> Result<Option<FolderInfo>, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file().set_title("Choose a folder for Loft to index");
    if let Some(window) = app.get_webview_window("notch") {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_folder(move |picked| {
        let _ = tx.send(picked);
    });
    let Some(picked) = rx.await.ok().flatten() else {
        return Ok(None); // cancelled
    };
    let path = picked
        .into_path()
        .map_err(|e| format!("unsupported folder location: {e}"))?;
    let path = path.to_string_lossy().into_owned();

    let (folder_id, info) = {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let id = store.add_folder(&path)?;
        let row = store.folder(id)?.ok_or("folder vanished")?;
        drop(store);
        (id, folder_info(&state, row))
    };
    start_watcher(&app, folder_id, &path);
    // The picker can hand back a folder that is already in Loft.
    if should_index_when_added(&info.status) {
        request_index(&app, folder_id, false);
    }
    emit_changed(&app);
    Ok(Some(info))
}

/// What `add_documents` did with the dropped items. File lists hold names
/// (not full paths), so the UI can say "Added report.pdf" without leaking the
/// source location.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AddDocumentsResult {
    /// Indexable files copied into the library. They are queued for indexing
    /// unless `library_stopped`.
    pub added: Vec<String>,
    /// Files already in the library (same content): nothing to do.
    pub duplicates: Vec<String>,
    /// Files copied but excluded by the indexer's file filters.
    pub stored_only: Vec<String>,
    /// Folders added in place as their own watched folders.
    pub folders_added: Vec<String>,
    /// Items that could not be read or copied, each as "name: why".
    pub failed: Vec<String>,
    /// Files went to a library whose indexing was stopped: they wait for Rebuild.
    pub library_stopped: bool,
    /// Folders already in Loft whose indexing was stopped, and stays stopped.
    /// They are not listed in `folders_added`.
    pub folders_stopped: Vec<String>,
}

/// What became of one dropped folder.
enum DroppedFolder {
    Added(String),
    /// Already in Loft and stopped, so left alone.
    Stopped(String),
}

/// Register `path` (or find it, if it is already registered) and say whether
/// it should be indexed now.
fn register_folder(store: &crate::store::Store, path: &str) -> Result<(i64, bool), String> {
    let id = store.add_folder(path)?;
    let row = store.folder(id)?.ok_or("folder vanished")?;
    Ok((id, should_index_when_added(&row.status)))
}

/// Whether the library should be indexed after a drop, noting in `result`
/// when it was left stopped.
fn index_library_after_drop(result: &mut AddDocumentsResult, status: Option<&str>) -> bool {
    let Some(status) = status else {
        return false; // removed in the meantime
    };
    let index = should_index_when_added(status);
    result.library_stopped = !index;
    index
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A loose file copied into the library, or recognised as already there.
enum Copied {
    /// Newly written at this path.
    New(PathBuf, u64),
    /// The same content is already in the library (a no-op).
    Duplicate,
}

/// Copy `src` into the library, skipping it when the same content is already
/// there (dedup by blake3), and avoiding name clashes with different content
/// by suffixing " (2)", " (3)", …
fn copy_into_library(library: &Path, src: &Path) -> Result<Copied, String> {
    let name = src.file_name().ok_or("that file has no name")?;
    // A loose ignore file must never change which other library documents
    // are searchable. Keep the copy hidden under an inert name.
    let mut name = name.to_os_string();
    if matches!(name.to_ascii_lowercase().to_str(), Some(".ignore" | ".gitignore")) {
        name.push(".txt");
    }
    let name = Path::new(&name);
    // A concurrent drop must not compare against a half-written copy.
    static COPYING: Mutex<()> = Mutex::new(());
    let _guard = COPYING.lock().map_err(|_| "library copy interrupted")?;
    let mut source = std::fs::File::open(src).map_err(|e| format!("read failed: {e}"))?;
    let mut hash = None;

    let stem = name.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = name.extension().map(|e| e.to_string_lossy().into_owned());

    let mut candidate = library.join(name);
    let mut n = 1u32;
    loop {
        match std::fs::File::create_new(&candidate) {
            Ok(mut output) => {
                // Stream even unsupported and oversized drops with bounded memory.
                return match std::io::copy(&mut source, &mut output) {
                    Ok(size) => Ok(Copied::New(candidate, size)),
                    Err(e) => {
                        drop(output);
                        let _ = std::fs::remove_file(&candidate);
                        Err(format!("copy failed: {e}"))
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let digest = |path: &Path| {
                    let mut hasher = blake3::Hasher::new();
                    std::fs::File::open(path)
                        .and_then(|file| hasher.update_reader(file))
                        .map(|h| h.finalize())
                        .map_err(|e| format!("cannot check {}: {e}", path.display()))
                };
                let original = match hash {
                    Some(value) => value,
                    None => *hash.insert(digest(src)?),
                };
                if digest(&candidate)? == original {
                    return Ok(Copied::Duplicate); // already have this exact file
                }
                // Name taken by different content: try the next suffix.
                n += 1;
                let next = match &ext {
                    Some(ext) => format!("{stem} ({n}).{ext}"),
                    None => format!("{stem} ({n})"),
                };
                candidate = library.join(next);
            }
            Err(e) => return Err(format!("cannot check {}: {e}", candidate.display())),
        }
    }
}

/// Register `path` as its own watched folder (used when a folder is dropped:
/// its tree stays where it is rather than being copied into the library).
fn add_watched_folder(app: &AppHandle, path: &Path) -> Result<DroppedFolder, String> {
    let path_str = path.to_string_lossy().into_owned();
    let (folder_id, index) = {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        register_folder(&store, &path_str)?
    };
    start_watcher(app, folder_id, &path_str);
    if !index {
        return Ok(DroppedFolder::Stopped(file_name(path)));
    }
    request_index(app, folder_id, false);
    Ok(DroppedFolder::Added(file_name(path)))
}

/// Make sure the library exists on disk and is registered as a watched
/// folder, returning its id. Called the first time a file is dropped, so a
/// fresh install has no empty library folder until it is actually used.
fn ensure_library(app: &AppHandle) -> Result<i64, String> {
    let library_dir = app.state::<AppState>().library_dir.clone();
    std::fs::create_dir_all(&library_dir)
        .map_err(|e| format!("cannot create the Loft library: {e}"))?;
    let path = library_dir.to_string_lossy().into_owned();

    let (id, already) = {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let existed = store.list_folders()?.iter().any(|f| f.path == path);
        (store.add_folder(&path)?, existed) // INSERT OR IGNORE, returns the id either way
    };
    let watching = app.state::<AppState>().index.watchers.lock().unwrap().contains_key(&id);
    if !already || !watching {
        start_watcher(app, id, &path);
    }
    Ok(id)
}

/// Files (and folders) dropped on the window: copy each loose file into the
/// Loft library and queue it for indexing; add dropped folders in place as
/// their own watched folders. The library is an ordinary watched folder, so
/// the existing pipeline does the indexing. A stopped library or folder stays
/// stopped.
#[tauri::command]
pub async fn add_documents(app: AppHandle, paths: Vec<String>) -> Result<AddDocumentsResult, String> {
    // Copying and hashing large drops must not block the async index workers.
    let worker = app.clone();
    let (mut result, library_id) = tokio::task::spawn_blocking(move || {
        let library_dir = worker.state::<AppState>().library_dir.clone();
        process_drop(
            paths,
            &library_dir,
            || ensure_library(&worker),
            |path| add_watched_folder(&worker, path),
        )
    })
    .await
    .map_err(|e| format!("drop processing failed: {e}"))?;
    // A duplicate may have lost its index after Delete Index or Remove Folder.
    // An incremental scan skips files that are already up to date.
    // A stopped library stays stopped until Rebuild; copying the drop is enough.
    if let Some(id) = library_id {
        let status = {
            let state = app.state::<AppState>();
            let row = state.store.lock().unwrap().folder(id).ok().flatten();
            row.map(|folder| folder.status)
        };
        if index_library_after_drop(&mut result, status.as_deref()) {
            request_index(&app, id, false);
        }
    }
    emit_changed(&app);
    Ok(result)
}

fn process_drop(
    paths: Vec<String>,
    library_dir: &Path,
    ensure: impl Fn() -> Result<i64, String>,
    watch: impl Fn(&Path) -> Result<DroppedFolder, String>,
) -> (AddDocumentsResult, Option<i64>) {
    let mut result = AddDocumentsResult::default();
    let library = std::cell::OnceCell::new();
    let mut index = None;

    for raw in paths {
        let src = PathBuf::from(&raw);
        let name = file_name(&src);
        let meta = match std::fs::metadata(&src) {
            Ok(m) => m,
            Err(e) => {
                result.failed.push(format!("{name}: {e}"));
                continue;
            }
        };
        if meta.is_dir() {
            match watch(&src) {
                Ok(DroppedFolder::Added(folder)) => result.folders_added.push(folder),
                Ok(DroppedFolder::Stopped(folder)) => result.folders_stopped.push(folder),
                Err(e) => result.failed.push(format!("{name}: {e}")),
            }
            continue;
        }
        if !meta.is_file() {
            result.failed.push(format!("{name}: not a regular file"));
            continue;
        }
        let id = match library.get_or_init(&ensure) {
            Ok(id) => *id,
            Err(e) => {
                result.failed.push(format!("{name}: {e}"));
                continue;
            }
        };
        match copy_into_library(library_dir, &src) {
            Ok(Copied::New(dest, size)) => {
                index = Some(id);
                let dest_name = file_name(&dest);
                if indexer::indexable_kind(&dest, size).is_some() {
                    result.added.push(dest_name);
                } else {
                    result.stored_only.push(dest_name);
                }
            }
            Ok(Copied::Duplicate) => {
                index = Some(id);
                result.duplicates.push(name);
            }
            Err(e) => result.failed.push(format!("{name}: {e}")),
        }
    }

    (result, index)
}

#[test]
fn drop_routes_folders_and_rechecks_existing_library_files() {
    let root = std::env::temp_dir().join(format!("loft-drop-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let library = root.join("Library");
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let (folders, job) = process_drop(
        vec![path(&root)], &library, || panic!("folder-only drop"), |p| Ok(DroppedFolder::Added(file_name(p))),
    );
    assert_eq!(folders.folders_added, vec![file_name(&root)]);
    assert!(folders.folders_stopped.is_empty());
    assert_eq!(job, None);
    let (again, job) = process_drop(
        vec![path(&root)], &library, || panic!("folder-only drop"), |p| Ok(DroppedFolder::Stopped(file_name(p))),
    );
    assert_eq!(again.folders_stopped, vec![file_name(&root)]);
    assert!(again.folders_added.is_empty());
    assert_eq!(job, None);

    std::fs::create_dir(&library).unwrap();
    let note = root.join("note.txt");
    let empty = root.join("empty.txt");
    std::fs::write(&note, "first").unwrap();
    std::fs::write(&empty, "").unwrap();
    let run = |paths| process_drop(paths, &library, || Ok(7), |_| panic!("unexpected folder"));
    let (files, job) = run(vec![path(&note), path(&empty)]);
    assert_eq!(files.added, ["note.txt"]);
    assert_eq!(files.stored_only, ["empty.txt"]);
    assert_eq!(job, Some(7));
    let (repeat, job) = run(vec![path(&note)]);
    assert_eq!(repeat.duplicates, ["note.txt"]);
    assert_eq!(job, Some(7));
    std::fs::write(&note, "second").unwrap();
    assert_eq!(run(vec![path(&note)]).0.added, ["note (2).txt"]);
    let rules_dir = root.join("drop-rules");
    std::fs::create_dir(&rules_dir).unwrap();
    for name in [".ignore", ".gitignore"] {
        let rules = rules_dir.join(name);
        std::fs::write(&rules, "*.txt").unwrap();
        assert_eq!(run(vec![path(&rules)]).0.stored_only, [format!("{name}.txt")]);
        assert!(!library.join(name).exists());
    }
    assert_eq!(indexer::walk(&library).files.len(), 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[tauri::command]
pub fn reindex_folder(app: AppHandle, id: String) -> Result<(), String> {
    let folder_id = parse_id(&id)?;
    set_status(&app, folder_id, "pending");
    request_index(&app, folder_id, true);
    emit_changed(&app);
    Ok(())
}

#[tauri::command]
pub async fn delete_index(app: AppHandle, id: String) -> Result<(), String> {
    let folder_id = parse_id(&id)?;
    cancel_folder(&app, folder_id);
    // Wait for any in-flight run to notice the cancel and finish.
    let lock = app.state::<AppState>().index.lock.clone();
    let guard = lock.lock().await;
    let result = {
        let state = app.state::<AppState>();
        let result = state.store.lock().unwrap().delete_folder_index(folder_id);
        result
    };
    drop(guard);
    set_error(&app, folder_id, None);
    set_note(&app, folder_id, None);
    emit_changed(&app);
    result
}

#[tauri::command]
pub async fn remove_folder(app: AppHandle, id: String) -> Result<(), String> {
    let folder_id = parse_id(&id)?;
    cancel_folder(&app, folder_id);
    stop_watcher(&app, folder_id);
    let lock = app.state::<AppState>().index.lock.clone();
    let guard = lock.lock().await;
    let result = {
        let state = app.state::<AppState>();
        let result = state.store.lock().unwrap().remove_folder(folder_id);
        result
    };
    drop(guard);
    set_error(&app, folder_id, None);
    set_note(&app, folder_id, None);
    emit_changed(&app);
    result
}

/// Stop an in-flight index run for this folder (or a pending one).
#[tauri::command]
pub fn cancel_index(app: AppHandle, id: String) -> Result<(), String> {
    let folder_id = parse_id(&id)?;
    cancel_folder(&app, folder_id);
    let status = {
        let state = app.state::<AppState>();
        let row = state.store.lock().unwrap().folder(folder_id).ok().flatten();
        row.map(|folder| folder.status)
    };
    // Persist even when the worker has already retired and left the folder pending.
    if matches!(status.as_deref(), Some("indexing" | "pending")) {
        mark_stopped(&app, folder_id);
    }
    emit_changed(&app);
    Ok(())
}

fn first_existing_dir(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|path| path.is_dir())
}

/// Where the bundled `sample-docs` folder is, if this build can see it.
fn sample_docs_dir(app: &AppHandle) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(resource_dir) = app.path().resource_dir() {
        candidates.push(resource_dir.join("sample-docs"));
    }
    if let Some(path) = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join("sample-docs"))
    {
        candidates.push(path);
    }
    if let Ok(mut exe) = std::env::current_exe() {
        exe.pop();
        candidates.push(exe.join("sample-docs"));
        candidates.push(exe.join("resources").join("sample-docs"));
        // macOS .app: Contents/MacOS → Resources/sample-docs
        if let Some(contents) = exe.parent() {
            candidates.push(contents.join("Resources").join("sample-docs"));
        }
    }
    first_existing_dir(candidates)
}

#[tauri::command]
pub fn sample_docs_available(app: AppHandle) -> bool {
    sample_docs_dir(&app).is_some()
}

/// Add the bundled sample-docs folder and index it.
#[tauri::command]
pub fn add_sample_docs(app: AppHandle) -> Result<FolderInfo, String> {
    let path = sample_docs_dir(&app).ok_or_else(|| "sample-docs is not available in this build.".to_string())?;
    let path = path.to_string_lossy().into_owned();
    let (folder_id, info) = {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let id = store.add_folder(&path)?;
        let row = store.folder(id)?.ok_or("folder vanished")?;
        drop(store);
        (id, folder_info(&state, row))
    };
    start_watcher(&app, folder_id, &path);
    request_index(&app, folder_id, false);
    emit_changed(&app);
    Ok(info)
}
