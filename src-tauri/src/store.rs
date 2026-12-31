//! M3 — vector store (SQLite + sqlite-vec).
//!
//! One `loft.db` file holds folders, files, text chunks, and their embedding
//! vectors (a `vec0` virtual table using cosine distance). The vector table is
//! created lazily for the active embedding model's dimension; switching to a
//! model with a different id/dimension resets the index (vectors from different
//! models are not comparable).

use std::path::Path;
use std::sync::Once;

use rusqlite::{params, Connection, OptionalExtension};

static REGISTER_VEC: Once = Once::new();

/// Register sqlite-vec as an auto-extension so every connection gets `vec0`.
fn register_vec() {
    REGISTER_VEC.call_once(|| unsafe {
        rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute(
            sqlite_vec::sqlite3_vec_init as *const (),
        )));
    });
}

fn e<T: std::fmt::Display>(err: T) -> String {
    err.to_string()
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn f32_bytes(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

/// A query term is selective, and searched for by keyword, when at most one
/// chunk in this many holds it...
const KEYWORD_RARITY: i64 = 100;
/// ...or this many chunks, in a small index.
const KEYWORD_MIN_CHUNKS: i64 = 3;

/// A term as an FTS5 string: matched as written, never read as query syntax.
/// One with punctuation inside ("INV-2024-0113") matches its parts in a row.
fn fts_quote(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

#[derive(Debug, Clone)]
pub struct FolderRow {
    pub id: i64,
    pub path: String,
    pub status: String,
    pub file_count: u32,
    pub chunk_count: u32,
}

/// What we remember about an indexed file, for incremental re-indexing.
#[derive(Debug, Clone, PartialEq)]
pub struct FileRecord {
    pub hash: String,
    pub mtime: i64,
    pub size: i64,
}

#[derive(Debug, Clone)]
pub struct ChunkInput {
    pub text: String,
    /// Page / sheet / slide number where known.
    pub page: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct Hit {
    #[allow(dead_code)] // kept for de-duplication / future "open at chunk"
    pub chunk_id: i64,
    pub text: String,
    pub page: Option<u32>,
    pub path: String,
    /// Cosine similarity in [-1, 1]; higher is closer.
    pub score: f32,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, String> {
        register_vec();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path).map_err(e)?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(e)?;
        conn.pragma_update(None, "foreign_keys", "ON").map_err(e)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta(
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS folders(
                 id       INTEGER PRIMARY KEY,
                 path     TEXT NOT NULL UNIQUE,
                 added_at INTEGER NOT NULL,
                 status   TEXT NOT NULL DEFAULT 'idle'
             );
             CREATE TABLE IF NOT EXISTS files(
                 id         INTEGER PRIMARY KEY,
                 folder_id  INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
                 path       TEXT NOT NULL,
                 hash       TEXT NOT NULL,
                 mtime      INTEGER NOT NULL,
                 size       INTEGER NOT NULL,
                 kind       TEXT NOT NULL,
                 indexed_at INTEGER NOT NULL,
                 UNIQUE(folder_id, path)
             );
             CREATE INDEX IF NOT EXISTS idx_files_folder ON files(folder_id);
             CREATE TABLE IF NOT EXISTS chunks(
                 id      INTEGER PRIMARY KEY,
                 file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                 ordinal INTEGER NOT NULL,
                 text    TEXT NOT NULL,
                 page    INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_chunks_file ON chunks(file_id);
             CREATE TABLE IF NOT EXISTS stale_embeddings(
                 file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS refresh_uncertain(
                 folder_id INTEGER PRIMARY KEY REFERENCES folders(id) ON DELETE CASCADE
             );",
        )
        .map_err(e)?;

        // Full-text index over the chunk text, for keyword search. It holds
        // no text of its own (`content='chunks'`); triggers keep it in step,
        // also when chunks go with their file (ON DELETE CASCADE).
        let had_fts = conn
            .query_row("SELECT 1 FROM sqlite_master WHERE name = 'fts_chunks'", [], |_| Ok(()))
            .optional()
            .map_err(e)?
            .is_some();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS fts_chunks USING fts5(
                 text,
                 content='chunks',
                 content_rowid='id',
                 tokenize='unicode61 remove_diacritics 2'
             );
             CREATE TRIGGER IF NOT EXISTS chunks_fts_insert AFTER INSERT ON chunks BEGIN
                 INSERT INTO fts_chunks(rowid, text) VALUES (new.id, new.text);
             END;
             CREATE TRIGGER IF NOT EXISTS chunks_fts_delete AFTER DELETE ON chunks BEGIN
                 INSERT INTO fts_chunks(fts_chunks, rowid, text) VALUES ('delete', old.id, old.text);
             END;",
        )
        .map_err(e)?;
        if !had_fts {
            // An index from before keyword search: take in the chunks it has.
            conn.execute("INSERT INTO fts_chunks(fts_chunks) VALUES ('rebuild')", [])
                .map_err(e)?;
        }
        Ok(Store { conn })
    }

    // ------------------------------ meta ---------------------------------

    fn meta_get(&self, key: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .map_err(e)
    }

    fn meta_set(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map(|_| ())
            .map_err(e)
    }

    /// Parsing improves between versions (scanned PDFs became readable, for
    /// one). When this index was built by parsers older than `version`,
    /// forget every file that yielded no text, so the next scan reads it
    /// again instead of skipping it as unchanged. Returns how many.
    pub fn upgrade_parsers(&self, version: u32) -> Result<usize, String> {
        let built_with: u32 = self
            .meta_get("parser_version")?
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        if built_with >= version {
            return Ok(0);
        }
        let forgotten = self
            .conn
            .execute("DELETE FROM files WHERE id NOT IN (SELECT DISTINCT file_id FROM chunks)", [])
            .map_err(e)?;
        self.meta_set("parser_version", &version.to_string())?;
        Ok(forgotten)
    }

    /// When this index's vectors were made under an older `version`, mark the
    /// files likely affected so the next scan embeds them again (see
    /// `refresh`). Their chunks stay searchable until then, and folder
    /// statuses are untouched, so stopped and idle folders wait for Rebuild.
    /// The selection can miss files, and PDFs and pictures are refreshed from
    /// stored text, so every folder that still has chunks is also marked
    /// uncertain until Rebuild or Delete Index. Replacing or deleting a file
    /// clears its stale mark. Returns how many files were marked stale.
    pub fn upgrade_embeddings(&mut self, version: u32) -> Result<usize, String> {
        let built_with: u32 = self
            .meta_get("embed_index_version")?
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        if built_with >= version {
            return Ok(0);
        }
        let model = self.embedding_space()?.map(|(m, _)| m).unwrap_or_default();
        /// The file being looked at.
        #[derive(Default)]
        struct Seen {
            id: i64,
            kind: String,
            size: i64,
            chunks: usize,
            bytes: usize,
            suspect: bool,
            prev: String,
            prev_page: Option<i64>,
        }
        let mut stale: Vec<i64> = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT f.id, f.kind, f.size, c.text, c.page FROM files f JOIN chunks c ON c.file_id = f.id
                      ORDER BY f.id, c.ordinal",
                )
                .map_err(e)?;
            let mut rows = stmt.query([]).map_err(e)?;
            let mut finish = |f: &Seen| {
                if f.suspect || crate::refresh::may_have_lost_chunks(&f.kind, f.size, f.chunks, f.bytes) {
                    stale.push(f.id);
                }
            };
            let mut file = Seen::default();
            while let Some(row) = rows.next().map_err(e)? {
                let id: i64 = row.get(0).map_err(e)?;
                if file.chunks == 0 || file.id != id {
                    finish(&file);
                    file = Seen { id, kind: row.get(1).map_err(e)?, size: row.get(2).map_err(e)?, ..Seen::default() };
                }
                let text = row.get_ref(3).map_err(e)?.as_str().map_err(e)?;
                let page: Option<i64> = row.get(4).map_err(e)?;
                if !file.suspect {
                    // PDFs and pictures are refreshed from their stored text,
                    // so a gap in them could not be filled.
                    let reread = !matches!(file.kind.as_str(), "pdf" | "image");
                    file.suspect = crate::refresh::suspect_chunk(text, &model)
                        || (reread && file.chunks > 0 && page == file.prev_page && crate::refresh::gap_between(&file.prev, text));
                    file.prev.clear();
                    file.prev.push_str(text);
                    file.prev_page = page;
                }
                file.chunks += 1;
                file.bytes += text.len();
            }
            finish(&file);
        }
        let tx = self.conn.transaction().map_err(e)?;
        for id in &stale {
            tx.execute("INSERT OR IGNORE INTO stale_embeddings(file_id) VALUES (?1)", [id]).map_err(e)?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('embed_index_version', ?1)",
            [version.to_string()],
        )
        .map_err(e)?;
        // Heuristic selection cannot prove the older index is complete.
        tx.execute(
            "INSERT OR IGNORE INTO refresh_uncertain(folder_id)
             SELECT DISTINCT f.folder_id FROM files f JOIN chunks c ON c.file_id = f.id",
            [],
        )
        .map_err(e)?;
        tx.commit().map_err(e)?;
        Ok(stale.len())
    }

    /// True when an older index was refreshed and this folder may still be
    /// missing dense text until Rebuild.
    pub fn needs_refresh_rebuild(&self, folder_id: i64) -> Result<bool, String> {
        self.conn
            .query_row("SELECT 1 FROM refresh_uncertain WHERE folder_id = ?1", [folder_id], |_| Ok(()))
            .optional()
            .map(|o| o.is_some())
            .map_err(e)
    }

    /// The folder note that offers Rebuild after an uncertain older-index refresh.
    pub fn refresh_rebuild_note() -> &'static str {
        "This folder was indexed by an older version. The refresh can miss files, and text dropped from PDFs and pictures is not recovered. Rebuild to be sure."
    }

    /// True when `upgrade_embeddings` marked this file and it has not been
    /// embedded again since.
    pub fn has_stale_embeddings(&self, folder_id: i64, path: &str) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT 1 FROM files f JOIN stale_embeddings s ON s.file_id = f.id
                  WHERE f.folder_id = ?1 AND f.path = ?2",
                params![folder_id, path],
                |_| Ok(()),
            )
            .optional()
            .map(|o| o.is_some())
            .map_err(e)
    }

    /// Make this index look as if an older version built it.
    #[cfg(test)]
    pub fn forget_embed_index_version(&self) {
        self.conn.execute("DELETE FROM meta WHERE key = 'embed_index_version'", []).unwrap();
    }

    /// Keep this file's vectors as they are.
    pub fn clear_stale_embeddings(&self, folder_id: i64, path: &str) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM stale_embeddings WHERE file_id IN
                   (SELECT id FROM files WHERE folder_id = ?1 AND path = ?2)",
                params![folder_id, path],
            )
            .map(|_| ())
            .map_err(e)
    }

    /// A file's stored chunks, in order, with their vectors.
    pub fn stored_chunks(&self, folder_id: i64, path: &str) -> Result<Vec<(ChunkInput, Vec<f32>)>, String> {
        if !self.has_vec_table()? {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT c.id, c.text, c.page FROM chunks c JOIN files f ON f.id = c.file_id
                  WHERE f.folder_id = ?1 AND f.path = ?2 ORDER BY c.ordinal",
            )
            .map_err(e)?;
        let rows: Vec<(i64, ChunkInput)> = stmt
            .query_map(params![folder_id, path], |r| {
                Ok((r.get(0)?, ChunkInput { text: r.get(1)?, page: r.get::<_, Option<i64>>(2)?.map(|p| p as u32) }))
            })
            .map_err(e)?
            .collect::<Result<_, _>>()
            .map_err(e)?;
        let mut vector = self.conn.prepare("SELECT embedding FROM vec_chunks WHERE chunk_id = ?1").map_err(e)?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, chunk) in rows {
            let bytes: Option<Vec<u8>> = vector.query_row([id], |r| r.get(0)).optional().map_err(e)?;
            if let Some(bytes) = bytes {
                out.push((chunk, bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()));
            }
        }
        Ok(out)
    }

    /// Forget every indexed file of one kind ("image", "pdf"…), so the next
    /// scan reads them again. Returns how many.
    pub fn forget_kind(&mut self, kind: &str) -> Result<usize, String> {
        self.forget_kind_where(kind, None)
    }

    /// Forget indexed files of one kind in a single folder. Returns how many.
    pub fn forget_kind_in_folder(&mut self, folder_id: i64, kind: &str) -> Result<usize, String> {
        self.forget_kind_where(kind, Some(folder_id))
    }

    fn forget_kind_where(&mut self, kind: &str, folder_id: Option<i64>) -> Result<usize, String> {
        let files: Vec<(i64, String)> = {
            let mut stmt = match folder_id {
                Some(_) => self
                    .conn
                    .prepare("SELECT folder_id, path FROM files WHERE kind = ?1 AND folder_id = ?2")
                    .map_err(e)?,
                None => self
                    .conn
                    .prepare("SELECT folder_id, path FROM files WHERE kind = ?1")
                    .map_err(e)?,
            };
            let rows = match folder_id {
                Some(id) => stmt
                    .query_map(params![kind, id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(e)?
                    .collect::<Result<_, _>>()
                    .map_err(e)?,
                None => stmt
                    .query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(e)?
                    .collect::<Result<_, _>>()
                    .map_err(e)?,
            };
            rows
        };
        for (folder_id, path) in &files {
            self.delete_file(*folder_id, path)?;
        }
        Ok(files.len())
    }

    fn has_vec_table(&self) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE name = 'vec_chunks'",
                [],
                |_| Ok(()),
            )
            .optional()
            .map(|o| o.is_some())
            .map_err(e)
    }

    /// The embedding model id + dimension the current index was built with.
    pub fn embedding_space(&self) -> Result<Option<(String, usize)>, String> {
        let model = self.meta_get("embed_model")?;
        let dim = self.meta_get("embed_dim")?.and_then(|d| d.parse().ok());
        Ok(match (model, dim) {
            (Some(m), Some(d)) => Some((m, d)),
            _ => None,
        })
    }

    /// Make sure the vector table matches `model_id` / `dim`. If the index was
    /// built with a different model, all indexed data is dropped and `true` is
    /// returned so callers can re-index. Folders are kept and marked `pending`,
    /// except `idle` and `stopped` ones, which keep their status.
    pub fn ensure_embedding_space(&mut self, model_id: &str, dim: usize) -> Result<bool, String> {
        if dim == 0 {
            return Err("embedding dimension must be > 0".into());
        }
        let current = self.embedding_space()?;
        let matches = current
            .as_ref()
            .map(|(m, d)| m == model_id && *d == dim)
            .unwrap_or(false);
        if matches && self.has_vec_table()? {
            return Ok(false);
        }

        let had_data = current.is_some();
        let tx = self.conn.transaction().map_err(e)?;
        tx.execute_batch(
            // 'idle' folders had their index deleted on purpose; 'stopped'
            // folders were cancelled on purpose. Leave both statuses alone.
            "DROP TABLE IF EXISTS vec_chunks;
             DELETE FROM files;
             UPDATE folders SET status = 'pending' WHERE status NOT IN ('idle', 'stopped');",
        )
        .map_err(e)?;
        tx.execute_batch(&format!(
            "CREATE VIRTUAL TABLE vec_chunks USING vec0(
                 chunk_id  INTEGER PRIMARY KEY,
                 embedding FLOAT[{dim}] distance_metric=cosine
             );"
        ))
        .map_err(e)?;
        tx.commit().map_err(e)?;
        self.meta_set("embed_model", model_id)?;
        self.meta_set("embed_dim", &dim.to_string())?;
        // Everything from here on is embedded the current way.
        self.meta_set("embed_index_version", &crate::refresh::EMBED_INDEX_VERSION.to_string())?;
        Ok(had_data)
    }

    // ----------------------------- folders -------------------------------

    /// Add a folder (idempotent on path). Returns its id.
    pub fn add_folder(&self, path: &str) -> Result<i64, String> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO folders(path, added_at, status) VALUES (?1, ?2, 'pending')",
                params![path, now_secs()],
            )
            .map_err(e)?;
        self.conn
            .query_row("SELECT id FROM folders WHERE path = ?1", [path], |r| r.get(0))
            .map_err(e)
    }

    pub fn folder(&self, id: i64) -> Result<Option<FolderRow>, String> {
        Ok(self.list_folders()?.into_iter().find(|f| f.id == id))
    }

    pub fn list_folders(&self) -> Result<Vec<FolderRow>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT f.id, f.path, f.status,
                        (SELECT COUNT(*) FROM files fi WHERE fi.folder_id = f.id AND fi.kind != 'unreadable'),
                        (SELECT COUNT(*) FROM chunks c
                           JOIN files fi ON fi.id = c.file_id
                          WHERE fi.folder_id = f.id)
                   FROM folders f
                  ORDER BY f.added_at, f.id",
            )
            .map_err(e)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(FolderRow {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    status: r.get(2)?,
                    file_count: r.get::<_, i64>(3)? as u32,
                    chunk_count: r.get::<_, i64>(4)? as u32,
                })
            })
            .map_err(e)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(e)
    }

    pub fn set_folder_status(&self, id: i64, status: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE folders SET status = ?2 WHERE id = ?1",
                params![id, status],
            )
            .map(|_| ())
            .map_err(e)
    }

    /// Drop a folder's indexed data but keep the folder registered.
    pub fn delete_folder_index(&mut self, id: i64) -> Result<(), String> {
        let has_vec = self.has_vec_table()?;
        let tx = self.conn.transaction().map_err(e)?;
        if has_vec {
            delete_vectors(
                &tx,
                "SELECT c.id FROM chunks c JOIN files fi ON fi.id = c.file_id WHERE fi.folder_id = ?1",
                id,
            )?;
        }
        tx.execute("DELETE FROM files WHERE folder_id = ?1", [id])
            .map_err(e)?;
        tx.execute("DELETE FROM refresh_uncertain WHERE folder_id = ?1", [id])
            .map_err(e)?;
        tx.execute("UPDATE folders SET status = 'idle' WHERE id = ?1", [id])
            .map_err(e)?;
        tx.commit().map_err(e)
    }

    /// Remove a folder and everything indexed from it.
    pub fn remove_folder(&mut self, id: i64) -> Result<(), String> {
        self.delete_folder_index(id)?;
        self.conn
            .execute("DELETE FROM folders WHERE id = ?1", [id])
            .map(|_| ())
            .map_err(e)
    }

    // ------------------------------ files --------------------------------

    pub fn file_record(&self, folder_id: i64, path: &str) -> Result<Option<FileRecord>, String> {
        self.conn
            .query_row(
                "SELECT hash, mtime, size FROM files WHERE folder_id = ?1 AND path = ?2",
                params![folder_id, path],
                |r| {
                    Ok(FileRecord {
                        hash: r.get(0)?,
                        mtime: r.get(1)?,
                        size: r.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(e)
    }

    /// Record a new mtime/size for a file whose content hash did not change.
    pub fn touch_file(&self, folder_id: i64, path: &str, mtime: i64, size: i64) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE files SET mtime = ?3, size = ?4 WHERE folder_id = ?1 AND path = ?2",
                params![folder_id, path, mtime, size],
            )
            .map(|_| ())
            .map_err(e)
    }

    /// Paths of every indexed file in a folder (to detect deletions).
    pub fn file_paths(&self, folder_id: i64) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM files WHERE folder_id = ?1")
            .map_err(e)?;
        let rows = stmt.query_map([folder_id], |r| r.get(0)).map_err(e)?;
        rows.collect::<Result<Vec<String>, _>>().map_err(e)
    }

    /// How many of a folder's files are recorded as unreadable: their bytes
    /// could not be parsed, and are not tried again until they change.
    pub fn unreadable_files(&self, folder_id: i64) -> Result<u32, String> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM files WHERE folder_id = ?1 AND kind = 'unreadable'",
                [folder_id],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n as u32)
            .map_err(e)
    }

    /// The content hash of the indexed file at `path`, if it is indexed.
    /// (Chat history records it with a citation, to tell later whether the
    /// file is still the one that was cited.)
    pub fn file_hash(&self, path: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row("SELECT hash FROM files WHERE path = ?1 LIMIT 1", [path], |r| r.get(0))
            .optional()
            .map_err(e)
    }

    pub fn is_indexed(&self, path: &str) -> Result<bool, String> {
        self.conn
            .query_row("SELECT 1 FROM files WHERE path = ?1 LIMIT 1", [path], |_| Ok(()))
            .optional()
            .map(|o| o.is_some())
            .map_err(e)
    }

    /// Remove one file's chunks + vectors.
    pub fn delete_file(&mut self, folder_id: i64, path: &str) -> Result<(), String> {
        let has_vec = self.has_vec_table()?;
        let tx = self.conn.transaction().map_err(e)?;
        delete_file_tx(&tx, has_vec, folder_id, path)?;
        tx.commit().map_err(e)
    }

    /// Insert (or replace) a file with its chunks and matching embeddings.
    pub fn replace_file(
        &mut self,
        folder_id: i64,
        path: &str,
        record: &FileRecord,
        kind: &str,
        chunks: &[ChunkInput],
        embeddings: &[Vec<f32>],
    ) -> Result<(), String> {
        if chunks.len() != embeddings.len() {
            return Err(format!(
                "chunk/embedding count mismatch: {} vs {}",
                chunks.len(),
                embeddings.len()
            ));
        }
        let dim = match self.embedding_space()? {
            Some((_, d)) => d,
            None => return Err("vector index not initialised (no embedding model set)".into()),
        };
        if let Some(bad) = embeddings.iter().find(|v| v.len() != dim) {
            return Err(format!(
                "embedding has {} dims, index expects {dim}",
                bad.len()
            ));
        }

        let tx = self.conn.transaction().map_err(e)?;
        delete_file_tx(&tx, true, folder_id, path)?;
        tx.execute(
            "INSERT INTO files(folder_id, path, hash, mtime, size, kind, indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                folder_id,
                path,
                record.hash,
                record.mtime,
                record.size,
                kind,
                now_secs()
            ],
        )
        .map_err(e)?;
        let file_id = tx.last_insert_rowid();
        {
            let mut ins_chunk = tx
                .prepare("INSERT INTO chunks(file_id, ordinal, text, page) VALUES (?1, ?2, ?3, ?4)")
                .map_err(e)?;
            let mut ins_vec = tx
                .prepare("INSERT INTO vec_chunks(chunk_id, embedding) VALUES (?1, ?2)")
                .map_err(e)?;
            for (i, (chunk, emb)) in chunks.iter().zip(embeddings).enumerate() {
                ins_chunk
                    .execute(params![file_id, i as i64, chunk.text, chunk.page])
                    .map_err(e)?;
                let chunk_id = tx.last_insert_rowid();
                ins_vec
                    .execute(params![chunk_id, f32_bytes(emb)])
                    .map_err(e)?;
            }
        }
        tx.commit().map_err(e)
    }

    // ------------------------------ search -------------------------------

    /// K-nearest chunks to `query` by cosine similarity, best first.
    pub fn search(&self, query: &[f32], k: usize) -> Result<Vec<Hit>, String> {
        if k == 0 || !self.has_vec_table()? {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "WITH knn AS (
                     SELECT chunk_id, distance
                       FROM vec_chunks
                      WHERE embedding MATCH ?1 AND k = ?2
                 )
                 SELECT c.id, c.text, c.page, fi.path, knn.distance
                   FROM knn
                   JOIN chunks c ON c.id = knn.chunk_id
                   JOIN files fi ON fi.id = c.file_id
                  ORDER BY knn.distance",
            )
            .map_err(e)?;
        let rows = stmt
            .query_map(params![f32_bytes(query), k as i64], |r| {
                let distance: f64 = r.get(4)?;
                Ok(Hit {
                    chunk_id: r.get(0)?,
                    text: r.get(1)?,
                    page: r.get::<_, Option<i64>>(2)?.map(|p| p as u32),
                    path: r.get(3)?,
                    score: 1.0 - distance as f32,
                })
            })
            .map_err(e)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(e)
    }

    /// Chunks that contain one of the query's selective terms, best first
    /// (BM25), at most `k`. `terms` are plain words or codes from the
    /// question. Only a term found in few chunks counts: a word that is all
    /// over the index says little about where the answer is, and search by
    /// meaning covers those. Each hit's score is its real cosine similarity
    /// to `query`, as for `search`.
    pub fn keyword_search(&self, terms: &[String], query: &[f32], k: usize) -> Result<Vec<Hit>, String> {
        if k == 0 || terms.is_empty() || !self.has_vec_table()? {
            return Ok(Vec::new());
        }
        let most = (self.chunk_count()? as i64 / KEYWORD_RARITY).max(KEYWORD_MIN_CHUNKS);
        let mut count = self
            .conn
            .prepare("SELECT COUNT(*) FROM fts_chunks WHERE fts_chunks MATCH ?1")
            .map_err(e)?;
        let mut selective = Vec::new();
        for term in terms {
            if !term.chars().any(char::is_alphanumeric) {
                continue; // nothing to match: an empty phrase is an FTS5 error
            }
            let quoted = fts_quote(term);
            let found: i64 = count.query_row([&quoted], |r| r.get(0)).map_err(e)?;
            if found > 0 && found <= most {
                selective.push(quoted);
            }
        }
        if selective.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "WITH kw AS (
                     SELECT rowid AS chunk_id, rank
                       FROM fts_chunks
                      WHERE fts_chunks MATCH ?1
                      ORDER BY rank
                      LIMIT ?3
                 )
                 SELECT c.id, c.text, c.page, fi.path, vec_distance_cosine(v.embedding, ?2)
                   FROM kw
                   JOIN chunks c ON c.id = kw.chunk_id
                   JOIN files fi ON fi.id = c.file_id
                   JOIN vec_chunks v ON v.chunk_id = kw.chunk_id
                  ORDER BY kw.rank",
            )
            .map_err(e)?;
        let rows = stmt
            .query_map(params![selective.join(" OR "), f32_bytes(query), k as i64], |r| {
                let distance: f64 = r.get(4)?;
                Ok(Hit {
                    chunk_id: r.get(0)?,
                    text: r.get(1)?,
                    page: r.get::<_, Option<i64>>(2)?.map(|p| p as u32),
                    path: r.get(3)?,
                    score: 1.0 - distance as f32,
                })
            })
            .map_err(e)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(e)
    }

    pub fn chunk_count(&self) -> Result<u32, String> {
        self.conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get::<_, i64>(0))
            .map(|n| n as u32)
            .map_err(e)
    }
}

/// Delete the vec0 rows for every chunk id returned by `select_ids_sql` (one
/// integer parameter). vec0 rows are removed one by one by primary key.
fn delete_vectors(tx: &rusqlite::Transaction, select_ids_sql: &str, param: i64) -> Result<(), String> {
    let ids: Vec<i64> = {
        let mut stmt = tx.prepare(select_ids_sql).map_err(e)?;
        let rows = stmt.query_map([param], |r| r.get(0)).map_err(e)?;
        rows.collect::<Result<Vec<i64>, _>>().map_err(e)?
    };
    let mut del = tx
        .prepare("DELETE FROM vec_chunks WHERE chunk_id = ?1")
        .map_err(e)?;
    for id in ids {
        del.execute([id]).map_err(e)?;
    }
    Ok(())
}

fn delete_file_tx(
    tx: &rusqlite::Transaction,
    has_vec: bool,
    folder_id: i64,
    path: &str,
) -> Result<(), String> {
    let file_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM files WHERE folder_id = ?1 AND path = ?2",
            params![folder_id, path],
            |r| r.get(0),
        )
        .optional()
        .map_err(e)?;
    if let Some(file_id) = file_id {
        if has_vec {
            delete_vectors(tx, "SELECT id FROM chunks WHERE file_id = ?1", file_id)?;
        }
        tx.execute("DELETE FROM files WHERE id = ?1", [file_id])
            .map_err(e)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn only_dense_files_of_an_older_index_are_marked_for_refresh() {
        use crate::refresh::{tests::{prose, table}, EMBED_INDEX_VERSION};
        let path = temp_db("refresh");
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.upgrade_embeddings(EMBED_INDEX_VERSION).unwrap(), 0, "a fresh index");
        let current = Some(EMBED_INDEX_VERSION.to_string());
        assert_eq!(store.meta_get("embed_index_version").unwrap(), current);
        assert!(!store.needs_refresh_rebuild(1).unwrap_or(false), "a fresh index is sure");
        store.ensure_embedding_space("nomic-embed-text-v1.5", 2).unwrap();
        let ready = store.add_folder("/docs").unwrap();
        let stopped = store.add_folder("/stopped").unwrap();
        let idle = store.add_folder("/idle").unwrap();
        store.set_folder_status(ready, "ready").unwrap();
        store.set_folder_status(stopped, "stopped").unwrap();
        store.set_folder_status(idle, "idle").unwrap();
        let put = |store: &mut Store, folder, file: &str, kind: &str, text: String, size: i64| {
            let record = FileRecord { hash: "h".into(), mtime: 1, size };
            store.replace_file(folder, file, &record, kind, &[ChunkInput { text, page: Some(3) }], &[vec![0.25, -0.5]]).unwrap();
        };
        put(&mut store, ready, "/docs/notes.txt", "text", prose(), prose().len() as i64);
        put(&mut store, ready, "/docs/sales.csv", "text", table(), table().len() as i64);
        put(&mut store, ready, "/docs/chart.png", "image", prose(), 5000);
        put(&mut store, ready, "/docs/gappy.log", "text", prose(), 20_000);
        put(&mut store, stopped, "/stopped/book.xlsx", "sheet", table(), 9000);
        assert_eq!(store.upgrade_embeddings(EMBED_INDEX_VERSION).unwrap(), 0, "built by this version");
        assert!(!store.needs_refresh_rebuild(ready).unwrap());

        // Two prose chunks that do not overlap: one between them is missing.
        let halves = [ChunkInput { text: prose(), page: None }, ChunkInput { text: format!("Afterwards {}", prose()), page: None }];
        let record = FileRecord { hash: "h".into(), mtime: 1, size: 4000 };
        store.replace_file(ready, "/docs/minutes.docx", &record, "docx", &halves, &[vec![1.0, 0.0], vec![1.0, 0.0]]).unwrap();

        store.forget_embed_index_version();
        assert_eq!(store.upgrade_embeddings(EMBED_INDEX_VERSION).unwrap(), 4);
        assert_eq!(store.meta_get("embed_index_version").unwrap(), current);
        assert_eq!(store.upgrade_embeddings(EMBED_INDEX_VERSION).unwrap(), 0, "only once");
        assert!(store.needs_refresh_rebuild(ready).unwrap());
        assert!(store.needs_refresh_rebuild(stopped).unwrap());
        assert!(!store.needs_refresh_rebuild(idle).unwrap(), "an empty idle folder has nothing to rebuild");
        let stale = |store: &Store, folder, file: &str| store.has_stale_embeddings(folder, file).unwrap();
        assert!(!stale(&store, ready, "/docs/notes.txt"));
        assert!(!stale(&store, ready, "/docs/chart.png"));
        assert!(stale(&store, ready, "/docs/sales.csv"));
        assert!(stale(&store, ready, "/docs/gappy.log"));
        assert!(stale(&store, stopped, "/stopped/book.xlsx"));

        // Nothing was removed or restarted, and citations still match.
        assert!(stale(&store, ready, "/docs/minutes.docx"));
        store.delete_file(ready, "/docs/minutes.docx").unwrap();
        assert_eq!(store.chunk_count().unwrap(), 5);
        assert_eq!(store.file_hash("/docs/sales.csv").unwrap().as_deref(), Some("h"));
        assert_eq!(store.folder(stopped).unwrap().unwrap().status, "stopped");
        assert_eq!(store.folder(idle).unwrap().unwrap().status, "idle");
        assert!(store.needs_refresh_rebuild(ready).unwrap(), "refreshing marked files does not clear the offer");
        assert!(store.needs_refresh_rebuild(stopped).unwrap());
        let stored = store.stored_chunks(ready, "/docs/sales.csv").unwrap();
        assert_eq!((stored.len(), stored[0].0.page, stored[0].1.clone()), (1, Some(3), vec![0.25, -0.5]));

        // Replacing a file, or rebuilding its folder, clears the mark.
        put(&mut store, ready, "/docs/sales.csv", "text", table(), 1000);
        assert!(!stale(&store, ready, "/docs/sales.csv"));
        store.clear_stale_embeddings(ready, "/docs/gappy.log").unwrap();
        assert!(!stale(&store, ready, "/docs/gappy.log"));
        store.delete_folder_index(stopped).unwrap();
        let left: i64 = store.conn.query_row("SELECT COUNT(*) FROM stale_embeddings", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        assert!(!store.needs_refresh_rebuild(stopped).unwrap());
        store.delete_folder_index(ready).unwrap();
        assert!(!store.needs_refresh_rebuild(ready).unwrap());

        // A full rebuild for another model counts as current.
        store.meta_set("embed_index_version", "1").unwrap();
        assert!(store.ensure_embedding_space("other-model", 2).unwrap());
        put(&mut store, ready, "/docs/sales.csv", "text", table(), 1000);
        assert_eq!(store.upgrade_embeddings(EMBED_INDEX_VERSION).unwrap(), 0);

        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn better_parsers_get_another_go_at_empty_files() {
        let path = temp_db("parsers");
        let mut store = Store::open(&path).unwrap();
        // A fresh index is simply stamped with the current version.
        assert_eq!(store.upgrade_parsers(2).unwrap(), 0);
        store.meta_set("parser_version", "1").unwrap(); // as if built before OCR

        store.ensure_embedding_space("test-model", 2).unwrap();
        let folder = store.add_folder("/docs").unwrap();
        let record = FileRecord { hash: "h".into(), mtime: 1, size: 1 };
        let chunk = ChunkInput { text: "typed text".into(), page: Some(1) };
        store.replace_file(folder, "/docs/typed.pdf", &record, "pdf", &[chunk], &[vec![0.1, 0.2]]).unwrap();
        store.replace_file(folder, "/docs/scan.pdf", &record, "pdf", &[], &[]).unwrap();
        assert_eq!(store.file_paths(folder).unwrap().len(), 2);

        // Only the file that yielded nothing is forgotten, and only once.
        assert_eq!(store.upgrade_parsers(2).unwrap(), 1);
        assert_eq!(store.file_paths(folder).unwrap(), vec!["/docs/typed.pdf".to_string()]);
        assert!(store.file_record(folder, "/docs/scan.pdf").unwrap().is_none());
        assert_eq!(store.upgrade_parsers(2).unwrap(), 0);

        // Forgetting a kind drops those files (and their chunks) only.
        let picture = ChunkInput { text: "a chart".into(), page: None };
        store.replace_file(folder, "/docs/chart.png", &record, "image", &[picture], &[vec![0.3, 0.4]]).unwrap();
        assert_eq!(store.chunk_count().unwrap(), 2);
        assert_eq!(store.forget_kind("image").unwrap(), 1);
        assert_eq!(store.file_paths(folder).unwrap(), vec!["/docs/typed.pdf".to_string()]);
        assert_eq!(store.chunk_count().unwrap(), 1);
        assert_eq!(store.forget_kind("image").unwrap(), 0);

        let other = store.add_folder("/pics").unwrap();
        store.replace_file(folder, "/docs/chart.png", &record, "image", &[ChunkInput { text: "kept elsewhere".into(), page: None }], &[vec![0.3, 0.4]]).unwrap();
        store.replace_file(other, "/pics/chart.png", &record, "image", &[ChunkInput { text: "drop me".into(), page: None }], &[vec![0.5, 0.6]]).unwrap();
        assert_eq!(store.forget_kind_in_folder(other, "image").unwrap(), 1);
        let mut kept = store.file_paths(folder).unwrap();
        kept.sort();
        assert_eq!(kept, vec!["/docs/chart.png".to_string(), "/docs/typed.pdf".to_string()]);
        assert!(store.file_paths(other).unwrap().is_empty());

        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    fn temp_db(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "loft-test-{name}-{}-{}.db",
            std::process::id(),
            now_secs()
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn rec(hash: &str) -> FileRecord {
        FileRecord {
            hash: hash.into(),
            mtime: 1,
            size: 1,
        }
    }

    fn chunk(text: &str) -> ChunkInput {
        ChunkInput {
            text: text.into(),
            page: None,
        }
    }

    #[test]
    fn store_roundtrip_with_synthetic_vectors() {
        let path = temp_db("roundtrip");
        let mut store = Store::open(&path).unwrap();

        // Fresh index: nothing to reset.
        assert!(!store.ensure_embedding_space("model-a", 4).unwrap());
        assert!(!store.ensure_embedding_space("model-a", 4).unwrap());

        let folder = store.add_folder("/docs").unwrap();
        assert_eq!(store.add_folder("/docs").unwrap(), folder, "idempotent");

        store
            .replace_file(
                folder,
                "/docs/a.md",
                &rec("h1"),
                "text",
                &[chunk("alpha"), chunk("beta"), chunk("gamma")],
                &[
                    vec![1.0, 0.0, 0.0, 0.0],
                    vec![0.0, 1.0, 0.0, 0.0],
                    vec![0.0, 0.0, 1.0, 0.0],
                ],
            )
            .unwrap();

        // Nearest neighbour is the chunk pointing the same way.
        let hits = store.search(&[0.9, 0.1, 0.0, 0.0], 2).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].text, "alpha");
        assert_eq!(hits[0].path, "/docs/a.md");
        assert!(hits[0].score > hits[1].score);
        assert!(hits[0].score > 0.9);

        // Incremental bookkeeping.
        assert_eq!(store.file_record(folder, "/docs/a.md").unwrap(), Some(rec("h1")));
        assert_eq!(store.file_record(folder, "/docs/missing.md").unwrap(), None);

        // Replacing a file swaps its chunks + vectors.
        store
            .replace_file(
                folder,
                "/docs/a.md",
                &rec("h2"),
                "text",
                &[chunk("delta")],
                &[vec![0.0, 0.0, 0.0, 1.0]],
            )
            .unwrap();
        assert_eq!(store.chunk_count().unwrap(), 1);
        let hits = store.search(&[1.0, 0.0, 0.0, 0.0], 5).unwrap();
        assert_eq!(hits.len(), 1, "old vectors are gone");
        assert_eq!(hits[0].text, "delta");

        let f = store.folder(folder).unwrap().unwrap();
        assert_eq!((f.file_count, f.chunk_count), (1, 1));

        // Wrong dimension is rejected.
        assert!(store
            .replace_file(folder, "/docs/b.md", &rec("h"), "text", &[chunk("x")], &[vec![1.0, 2.0]])
            .is_err());

        // Deleting the folder's index empties search but keeps the folder.
        store.delete_folder_index(folder).unwrap();
        assert_eq!(store.chunk_count().unwrap(), 0);
        assert!(store.search(&[1.0, 0.0, 0.0, 0.0], 5).unwrap().is_empty());
        assert_eq!(store.list_folders().unwrap().len(), 1);

        // Switching embedding model resets the index and reports it.
        store
            .replace_file(folder, "/docs/a.md", &rec("h3"), "text", &[chunk("e")], &[vec![1.0, 0.0, 0.0, 0.0]])
            .unwrap();
        assert!(store.ensure_embedding_space("model-b", 8).unwrap());
        assert_eq!(store.chunk_count().unwrap(), 0);
        assert_eq!(store.embedding_space().unwrap(), Some(("model-b".into(), 8)));

        store.remove_folder(folder).unwrap();
        assert!(store.list_folders().unwrap().is_empty());

        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn keyword_search_finds_exact_terms_and_follows_the_index() {
        let path = temp_db("keyword");
        let mut store = Store::open(&path).unwrap();
        store.ensure_embedding_space("model-a", 2).unwrap();
        let folder = store.add_folder("/docs").unwrap();
        let terms = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();

        // "order" is in every chunk; each code is in one.
        let texts: Vec<String> = (0..8)
            .map(|i| format!("order INV-2024-01{i:02} was shipped to customer {i}"))
            .collect();
        let chunks: Vec<ChunkInput> = texts.iter().map(|t| chunk(t)).collect();
        let vectors: Vec<Vec<f32>> = (0..8).map(|i| if i == 5 { vec![0.0, 1.0] } else { vec![1.0, 0.0] }).collect();
        store.replace_file(folder, "/docs/orders.csv", &rec("h1"), "text", &chunks, &vectors).unwrap();
        store
            .replace_file(folder, "/docs/people.md", &rec("h2"), "text", &[chunk("Zoë O'Brien signs off refunds")], &[vec![1.0, 0.0]])
            .unwrap();

        // An exact code is found whatever its vector says, with its real
        // similarity to the question as the score.
        let hits = store.keyword_search(&terms(&["order", "inv-2024-0105"]), &[1.0, 0.0], 3).unwrap();
        assert_eq!(hits.len(), 1, "the common word alone brings nothing");
        assert!(hits[0].text.contains("INV-2024-0105"));
        assert_eq!(hits[0].path, "/docs/orders.csv");
        assert!(hits[0].score.abs() < 0.01, "orthogonal to the question: {}", hits[0].score);
        // A part of a code is not the code.
        assert!(store.keyword_search(&terms(&["inv-2024-0199"]), &[1.0, 0.0], 3).unwrap().is_empty());
        // Words everywhere, words nowhere and query syntax find nothing.
        assert!(store.keyword_search(&terms(&["order", "shipped"]), &[1.0, 0.0], 3).unwrap().is_empty());
        assert!(store.keyword_search(&terms(&["unicorn", "a\" OR order", "NEAR(", "*"]), &[1.0, 0.0], 3).unwrap().is_empty());
        assert!(store.keyword_search(&[], &[1.0, 0.0], 3).unwrap().is_empty());
        // Names match without their accents or capitals, and across punctuation.
        for name in ["zoe", "o'brien"] {
            let hits = store.keyword_search(&terms(&[name]), &[1.0, 0.0], 3).unwrap();
            assert_eq!(hits.len(), 1, "{name}");
            assert!(hits[0].score > 0.99);
        }

        // Replaced and deleted files leave the keyword index too.
        store
            .replace_file(folder, "/docs/people.md", &rec("h3"), "text", &[chunk("Amara signs off refunds")], &[vec![1.0, 0.0]])
            .unwrap();
        assert!(store.keyword_search(&terms(&["zoe"]), &[1.0, 0.0], 3).unwrap().is_empty());
        assert_eq!(store.keyword_search(&terms(&["amara"]), &[1.0, 0.0], 3).unwrap().len(), 1);
        store.delete_file(folder, "/docs/orders.csv").unwrap();
        assert!(store.keyword_search(&terms(&["inv-2024-0105"]), &[1.0, 0.0], 3).unwrap().is_empty());
        store.delete_folder_index(folder).unwrap();
        assert!(store.keyword_search(&terms(&["amara"]), &[1.0, 0.0], 3).unwrap().is_empty());
        let left: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_chunks WHERE fts_chunks MATCH 'refunds OR order'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);

        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_index_from_before_keyword_search_is_taken_in() {
        let path = temp_db("fts-upgrade");
        let mut store = Store::open(&path).unwrap();
        store.ensure_embedding_space("model-a", 2).unwrap();
        let folder = store.add_folder("/docs").unwrap();
        store
            .replace_file(folder, "/docs/a.md", &rec("h"), "text", &[chunk("purchase order PO-77451")], &[vec![1.0, 0.0]])
            .unwrap();
        // As an older Loft left it: chunks, but no full-text index.
        store
            .conn
            .execute_batch("DROP TRIGGER chunks_fts_insert; DROP TRIGGER chunks_fts_delete; DROP TABLE fts_chunks;")
            .unwrap();
        drop(store);

        let store = Store::open(&path).unwrap();
        let hits = store.keyword_search(&["po-77451".to_string()], &[1.0, 0.0], 3).unwrap();
        assert_eq!(hits.len(), 1);

        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    /// Time the one-time refresh selection and keyword-search build on a
    /// generated index. Uses a temporary database, never the real loft.db.
    ///   cargo test --lib store::tests::refresh_selection_and_keyword_build_timings -- --ignored --nocapture
    #[test]
    #[ignore = "timing run: builds a large temporary index"]
    fn refresh_selection_and_keyword_build_timings() {
        use crate::refresh::EMBED_INDEX_VERSION;
        let path = temp_db("refresh-timing");
        let mut store = Store::open(&path).unwrap();
        store.ensure_embedding_space("nomic-embed-text-v1.5", 2).unwrap();
        let folder = store.add_folder("/generated").unwrap();
        store.set_folder_status(folder, "ready").unwrap();

        const FILES: i64 = 400;
        const CHUNKS: usize = 25;
        let prose = "The harbour office keeps the tide tables beside the window and files each delivery note by date. ";
        let dense = "sku,qty,price,total\nA-1001,12,4.50,54.00\nA-1002,8,19.00,152.00\nA-1003,3,7.25,21.75\n";
        let overlapping = |text: &str| {
            let mut pieces = Vec::new();
            let mut start = 0;
            while start < text.len() && pieces.len() < CHUNKS {
                let mut end = (start + 800).min(text.len());
                while end < text.len() && !text.is_char_boundary(end) {
                    end += 1;
                }
                pieces.push(text[start..end].to_string());
                if end == text.len() {
                    break;
                }
                start = end.saturating_sub(200);
                while start < text.len() && !text.is_char_boundary(start) {
                    start += 1;
                }
            }
            pieces
        };
        {
            let tx = store.conn.transaction().unwrap();
            {
                let mut file = tx
                    .prepare(
                        "INSERT INTO files(folder_id, path, hash, mtime, size, kind, indexed_at)
                         VALUES (?1, ?2, 'h', 1, ?3, 'text', 1)",
                    )
                    .unwrap();
                let mut chunk = tx
                    .prepare("INSERT INTO chunks(file_id, ordinal, text, page) VALUES (?1, ?2, ?3, NULL)")
                    .unwrap();
                for i in 0..FILES {
                    let text = if i % 10 == 0 { dense.repeat(280) } else { prose.repeat(180) };
                    let pieces = overlapping(&format!("{text}{i}"));
                    assert_eq!(pieces.len(), CHUNKS, "file {i}");
                    file.execute(rusqlite::params![folder, format!("/generated/f{i}.txt"), text.len() as i64 + 8])
                        .unwrap();
                    let file_id = tx.last_insert_rowid();
                    for (ordinal, piece) in pieces.iter().enumerate() {
                        chunk.execute(rusqlite::params![file_id, ordinal as i64, piece]).unwrap();
                    }
                }
            }
            tx.commit().unwrap();
        }
        let chunks = store.chunk_count().unwrap();
        assert_eq!(chunks, (FILES as usize * CHUNKS) as u32);
        let bytes: i64 = store.conn.query_row("SELECT coalesce(sum(length(text)), 0) FROM chunks", [], |r| r.get(0)).unwrap();

        store.forget_embed_index_version();
        let started = std::time::Instant::now();
        let marked = store.upgrade_embeddings(EMBED_INDEX_VERSION).unwrap();
        let refresh_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert!(store.needs_refresh_rebuild(folder).unwrap());
        assert!(marked > 0 && marked < FILES as usize, "marked {marked}");

        store
            .conn
            .execute_batch("DROP TRIGGER chunks_fts_insert; DROP TRIGGER chunks_fts_delete; DROP TABLE fts_chunks;")
            .unwrap();
        drop(store);
        let started = std::time::Instant::now();
        let store = Store::open(&path).unwrap();
        let fts_ms = started.elapsed().as_secs_f64() * 1000.0;
        let hits: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_chunks WHERE fts_chunks MATCH 'harbour'", [], |r| r.get(0))
            .unwrap();
        assert!(hits > 0);

        println!(
            "refresh selection: {refresh_ms:.1} ms for {FILES} files, {chunks} chunks, {bytes} bytes, {marked} marked; keyword-search build: {fts_ms:.1} ms"
        );

        drop(store);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    fn app_db() -> PathBuf {
        PathBuf::from(std::env::var("APPDATA").unwrap_or_default())
            .join("com.loft.desktop")
            .join("loft.db")
    }

    /// Dev helper: print the folders in the real app database.
    ///   <test exe> --ignored --exact store::tests::dev_list_folders --nocapture
    #[test]
    #[ignore = "dev helper: reads the real app database"]
    fn dev_list_folders() {
        let store = Store::open(&app_db()).unwrap();
        for f in store.list_folders().unwrap() {
            println!(
                "folder {} | {} | status={} files={} chunks={}",
                f.id, f.path, f.status, f.file_count, f.chunk_count
            );
        }
        println!("embedding space: {:?}", store.embedding_space().unwrap());
    }

    /// Dev helper: register the folder in LOFT_SEED_FOLDER with the real app
    /// database (same as "Add folder" in the UI, minus the dialog).
    #[test]
    #[ignore = "dev helper: writes to the real app database"]
    fn dev_seed_folder() {
        let folder = std::env::var("LOFT_SEED_FOLDER").expect("set LOFT_SEED_FOLDER");
        let store = Store::open(&app_db()).unwrap();
        let id = store.add_folder(&folder).unwrap();
        println!("seeded folder {id}: {folder}");
    }

    /// Real semantic retrieval: embed documents with the Nomic server, store
    /// them, and check a natural-language query finds the right one. Run with:
    ///   cargo test --lib store::tests::semantic_retrieval -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "requires the Nomic model + bundled llama-server"]
    async fn semantic_retrieval() {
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
            .spawn(ServerKind::Embed, &model, "nomic-embed-text-v1.5", 2048)
            .expect("spawn embed server");
        assert!(wait_healthy(port, std::time::Duration::from_secs(60)).await);

        let docs = [
            "The quarterly budget review is scheduled for the first Monday of March in the finance office.",
            "To reset the router, hold the recessed button for ten seconds until the light blinks amber.",
            "Our sourdough starter needs feeding twice a day with equal parts flour and water.",
            "The indexer hashes every file with blake3 so unchanged files are skipped on re-index.",
        ];
        let doc_inputs: Vec<String> = docs.iter().map(|d| format!("search_document: {d}")).collect();
        let doc_vecs = crate::embed::embed(port, &doc_inputs).await.expect("embed docs");
        let dim = doc_vecs[0].len();
        eprintln!("embedded {} docs, dim = {dim}", doc_vecs.len());

        let path = temp_db("semantic");
        let mut store = Store::open(&path).unwrap();
        store.ensure_embedding_space("nomic-embed-text-v1.5", dim).unwrap();
        let folder = store.add_folder("/kb").unwrap();
        let chunks: Vec<ChunkInput> = docs.iter().map(|d| chunk(d)).collect();
        store
            .replace_file(folder, "/kb/notes.md", &rec("h"), "text", &chunks, &doc_vecs)
            .unwrap();

        for (question, expect) in [
            ("How do I restart my wifi box?", "router"),
            ("when is the finance meeting", "budget"),
            ("how does loft avoid re-embedding files that did not change", "blake3"),
        ] {
            let q = crate::embed::embed_one(port, &format!("search_query: {question}"))
                .await
                .expect("embed query");
            let hits = store.search(&q, 2).unwrap();
            eprintln!("Q: {question}\n   top: {:.3}  {}", hits[0].score, hits[0].text);
            assert!(
                hits[0].text.contains(expect),
                "expected top hit to mention {expect:?}, got {:?}",
                hits[0].text
            );
        }

        drop(store);
        let _ = std::fs::remove_file(&path);
    }
}
