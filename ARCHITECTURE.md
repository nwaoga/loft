# Loft architecture

Loft answers questions about the files in folders you choose, entirely on your own computer.
This document describes how it is put together: the processes, the code, the data, and the
reasons behind the main decisions. For setup and usage see [README.md](README.md)
and [docs/building.md](docs/building.md).

## The shape of it

One desktop app, three kinds of process, all on one machine and talking over `127.0.0.1`:

```
┌──────────────────────────── Loft (one process) ─────────────────────────────┐
│                                                                              │
│  Notch UI  (Svelte 5, in the system webview)                                 │
│    pill ⇄ panel · Ask · Folders · Settings · Chat & Answers options          │
│                     │  ▲                                                     │
│        commands     │  │  events                                             │
│        (invoke)     ▼  │  (emit)                                             │
│  Rust core  (Tauri 2)                                                        │
│    engine    which engine and device run each model; safe switching          │
│    runtime   find the engines; start and stop the model servers              │
│    models    catalog, downloads, checksums                                   │
│    indexer   walk → parse (+OCR) → chunk → embed → store                     │
│    jobs      index queue, file watching, folder commands                     │
│    store     SQLite + sqlite-vec: files, chunks, vectors                     │
│    rag       retrieve → prompt → streamed answer                             │
│    history   saved conversations, messages and their sources                 │
│    vision    optional picture descriptions                                   │
│                                                                              │
└───────┬───────────────────────────┬───────────────────────────┬─────────────┘
        │ HTTP                      │ HTTP                      │ HTTP
┌───────▼─────────┐        ┌────────▼────────┐        ┌─────────▼───────────┐
│ llama-server    │        │ llama-server    │        │ llama-server        │
│ chat model      │        │ embedding model │        │ picture model       │
│ always running  │        │ always running  │        │ only while indexing │
└─────────────────┘        └─────────────────┘        └─────────────────────┘
```

In Local mode, nothing leaves the computer except downloads that the user starts: model files from Hugging
Face, the llama.cpp builds fetched by `npm run fetch-llama` at setup, and an optional engine
(CUDA, OpenVINO) installed from Settings. The model servers listen on `127.0.0.1` only.

Optional Codex, Claude and Grok brains run through installed, signed-in CLIs.
`brain.rs` provides the answer transport (Codex app-server or structured CLI
streams); `rag.rs` still prepares local retrieval, grounded prompts and recent
conversation. Cloud requests send that prepared text to the selected provider.
Loft retains the common chat/voice interface and history. See [Brains](docs/brains.md).

**Why separate servers.** Embedding models pool their output and do not reliably serve chat
completions from the same process, so chat and embeddings each get a `llama-server`. Using
llama.cpp's own server (not a linked library) keeps Loft free of C++ build steps and lets a
GPU build be swapped for a CPU build at run time.

## Code map

### Frontend: `src/`

| File | Role |
|---|---|
| `main.ts` | Applies the saved theme and placement, then mounts the app. |
| `App.svelte` | The notch shell: pill, panel, tab strip, status bar; top and right-edge layouts. |
| `lib/components/Ask.svelte` | The conversation: question box, streamed answers, sources drawer, context meter. |
| `lib/components/ChatOptions.svelte` | The "Chat & Answers" options sheet. |
| `lib/components/History.svelte` | The conversations panel: search, date groups, resume, rename, delete. |
| `lib/components/Folders.svelte` | Folder list with status, progress and actions. |
| `lib/components/Settings.svelte` | Theme, placement, display, models, performance, launch at login, quit. |
| `lib/components/Models.svelte` | Chat, embedding and picture models: download (with cancel), select. "Recommended setup" downloads and selects the catalog's `recommended` chat and embedding models, for whichever of the two kinds has no model in use; a kind that has one is left alone. |
| `lib/components/Performance.svelte` | Performance & battery: what is running, the two choices, trying an engine or the NPU, installing engines, logs. |
| `lib/components/Benchmark.svelte` | Test performance: progress, results, recommendations. |
| `lib/api.ts` | Every call to the backend, with mock data when run in a plain browser. |
| `lib/state.svelte.ts` | Panel state: expanded, current tab, answer in progress. |
| `lib/chat-options.svelte.ts` | Chat options and their persistence. |
| `lib/markdown.ts` | An answer's Markdown to HTML (headings, lists, tables, code, emphasis). Everything the model wrote is escaped before a tag is added; links are shown as text, never as something to click. No dependency. |
| `lib/theme.svelte.ts`, `lib/placement.svelte.ts`, `lib/window-style.svelte.ts` | Theme, notch placement, and window style (notch or floating, living in the tray). |
| `lib/types.ts` | Data shapes shared with the Rust side. |
| `app.css` | Theme variables and shared styles. |

The three tab views are always mounted and shown or hidden, so an answer keeps streaming
while another tab is open. `api.ts` detects whether it is inside Tauri; outside it serves
mock data, which is how the UI is developed and previewed without building the backend.

### Backend: `src-tauri/src/`

| Module | Role |
|---|---|
| `lib.rs` | App state, all Tauri commands, window sizing and docking, tray, hotkey. |
| `inference.rs` | Engines and devices as data, and every rule about them: what a choice resolves to, what "automatic" tries, whether to keep, wait, restart or stop, how to launch a target, how to read a server's load log, power debouncing, NPU compatibility. No processes and no Tauri types, so all of it is unit-tested. |
| `engine.rs` | The transition coordinator: the one place servers are started, switched and restarted (settings, model choice, temporary engine, power change, crash recovery). |
| `runtime.rs` | Finds the engine builds, asks each which devices it sees, starts and stops `llama-server`, and keeps what each server logs. |
| `hardware.rs`, `power.rs` | What the operating system reports: graphics cards, NPUs and their drivers; mains or battery, change notifications, battery drain. |
| `installer.rs` | Optional engines: the pinned list, download with size and SHA-256 checks, unpacking by file name only, swap-in. |
| `bench.rs` | Test performance, "Try … now", stored measurements and the advice drawn from them. |
| `usage.rs` | "What Loft is using": each part's processes, resident memory and processor share, plus model, context and graphics memory from the server's load log. |
| `models.rs` | Downloads a model file with resume, checks the GGUF header and the SHA-256. |
| `parse.rs` | Turns a file into text sections: text and code, PDF, docx, pptx, spreadsheets, pictures. |
| `ocr.rs` | Text recognition for pictures and scanned PDF pages (Windows' built-in engine). |
| `chunk.rs` | Splits sections into overlapping chunks on paragraph boundaries. |
| `embed.rs` | Client for the embedding server. |
| `indexer.rs` | Brings one folder's index up to date. Free of Tauri types, so it is tested directly. |
| `refresh.rs` | Picks the files of an older index whose dense text should be embedded again. |
| `jobs.rs` | Index queue, file watchers with debouncing, watching for missing folders to return, folder commands, progress events, and `add_documents` (files dropped on the window: copy into the library, add dropped folders in place). |
| `store.rs` | The SQLite database: folders, files, chunks, vectors, search. |
| `rag.rs` | Retrieval, prompts, chat options, follow-up rewriting, answer streaming, usage stats. |
| `history.rs` | Chat history: conversations, messages and each answer's sources, in their own database. Storage only: it builds no prompt. |
| `vision.rs` | Starts the picture model on demand and writes short picture descriptions. |
| `opener.rs` | Opens a cited file safely, a PDF at its page where possible. |

## Data

| What | Where |
|---|---|
| Models (`*.gguf`) | `<app data>/models/` |
| Index (`loft.db`) | `<app data>/` |
| Library: files dropped on the window | `<app data>/Library/` |
| Model selection, window style and position, placement, display, picture model, engine choices (`selection.json`) | `<app data>/` |
| Performance measurements (`benchmarks.json`) | `<app data>/` |
| Optional engines installed from Settings | `<app data>/engines/` |
| Chat history (`chats.db`) | `<app data>/` |
| Theme, chat options, which conversation was open | the webview's local storage |
| llama.cpp builds | `binaries/` beside the app (bundled as resources) |

`<app data>` is the OS app-data folder for the identifier `com.loft.desktop`
(`%APPDATA%\com.loft.desktop` on Windows).

Settings the backend needs before the UI exists (where to put the window, which models to
start) live in `selection.json`. Settings that only affect the UI live in local storage.

### The index

```
meta(key, value)                      embedding model + dimension, parser and embedding versions
folders(id, path, added_at, status)   status: pending, indexing, ready, error, idle, stopped
files(id, folder_id, path, hash, mtime, size, kind, indexed_at)
chunks(id, file_id, ordinal, text, page)
stale_embeddings(file_id)             files waiting for their vectors to be refreshed
vec_chunks(chunk_id, embedding)       sqlite-vec virtual table, cosine distance
fts_chunks(text)                      FTS5 index over chunks.text (no copy of the text),
                                      kept in step by triggers on chunks
```

- A file is re-read only when it changed (or is listed in `stale_embeddings`): modified time
  and size are compared first, then a blake3 hash of the content.
- The vectors belong to one embedding model. Selecting another one drops them and re-indexes
  every folder, because vectors from different models cannot be compared. Folders that are
  `idle` or `stopped` lose their vectors too but keep their status and are not re-indexed.
- `parser_version` lets a later release re-read files that yielded no text under older
  parsers (this is how scanned PDFs were picked up when OCR arrived).
- `embed_index_version` does the same for vectors. Indexes built when the embedding server
  took only 512 tokens per input are scanned once at start-up (`Store::upgrade_embeddings`).
  Files likely to hold chunks that were cut short or dropped are listed in
  `stale_embeddings`, judged by an estimate of their token counts and by gaps between
  chunks. The next run re-embeds only the chunks that the server's `/tokenize` puts over
  512 tokens, or that are missing. PDFs and pictures are refreshed from their stored text.
  The old chunks stay searchable until they are replaced. The selection can miss files, so
  folders that still hold indexed text then show a note offering Rebuild. Stopped and idle
  folders are not started. A new or reset index starts at the current version.

## Main flows

### Start-up

1. Load `selection.json`, open `loft.db`, dock the window on the chosen display and edge.
2. Find the engine builds and ask each one which devices it can use (each is started once,
   briefly, with `--list-devices`).
3. Reconcile: start the embedding server, then the chat server, on whatever the saved choice
   for the current power source resolves to.
4. When the embedding server is ready, start a watcher on every folder whose path exists and
   queue each folder, except `idle` and `stopped` ones, for an incremental index run.
5. From then on: watch the power source, and check the two servers every 3 seconds. A server
   that has exited is restarted through the same reconcile step (at most 3 times in 5
   minutes). When the embedding server comes back with the same model, folders whose run it
   cut short (`error`, `pending`, `indexing`) are queued again. Every 5 seconds Loft also
   looks for folder paths that were missing and are back; those folders get a new watcher
   and an index run, unless they are `idle` or `stopped`.

### Indexing a folder

```
walk ─► parse ─► chunk ─► embed ─► store
```

- **Walk**: honours `.gitignore`, skips hidden folders, dependency and build folders, lock
  files and files over the size limit (5 MB text, 25 MB pictures, 100 MB documents).
- **Parse**: by extension. PDF pages with no text layer and pictures go through OCR.
- **Chunk**: up to 1,600 characters with 200 of overlap, split at paragraph boundaries; each
  chunk keeps its page, slide or sheet number.
- **Embed**: 16 chunks per request; the file name is prepended to give the vector context.
  The embedding server runs with a 2,048-token batch (`--ubatch-size`; llama-server's
  default of 512 is too small for dense text such as CSV; OpenVINO keeps the default). A
  chunk it refuses is halved
  until the pieces fit; if that fails, its first 600 bytes are tried, then it is dropped.
  At most 2,000 chunks per file (`MAX_CHUNKS_PER_FILE`, about 3 MB of text): a data export
  can be far larger (a 6 MB spreadsheet of orders made 40,000 chunks and kept a run on one
  file for many minutes), so only its first part is indexed, the log says so, and the folder
  shows "N very large files were only partly indexed". Progress is reported batch by batch
  within a file (`chunksDone` / `chunksTotal`), and a cancel is honoured between batches;
  nothing new is stored for a file stopped part-way.
- **Store**: a file's chunks and vectors are replaced in one transaction.

One index run happens at a time across all folders. Requests made while a run is in flight
are merged into one follow-up run. File changes are debounced (1.5 seconds of quiet, 10
seconds at most) before they queue a run.

**Stopped and cleared folders.** `cancel_index` (Stop indexing) stores the status `stopped`,
and `delete_index` stores `idle`. Neither is indexed automatically: file changes, start-up,
a returning or changed embedding model, a picture-description change and a returning path
all leave them alone. `reindex_folder` (Rebuild) starts them again, and starts a watcher if
the folder has none or waits for its path if that is missing. Adding the same folder again
indexes an `idle` one but leaves a `stopped` one stopped.

With a picture model selected, each picture is also described: the model is started the first
time a run needs it and stopped when the run ends. Changing that setting forgets the indexed
pictures so they are read again, except in `idle` and `stopped` folders.

### Adding files by drag-and-drop

Files dropped on the window (`add_documents` in `jobs.rs`) are added without the folder
picker. There is no separate ingest path: the drop feeds the same pipeline above.

- A loose **file** is copied into the **library** — a folder Loft owns at `<app data>/Library/`.
  The library is an ordinary row in `folders`, registered the first time something is dropped
  (so a fresh install still shows "no folders yet"), with a watcher of its own. The copy is
  deduplicated by blake3: dropping the same bytes again is a no-op; a name already taken by
  different content gets a " (2)" suffix. A type no parser handles is still copied but not
  indexed, and the result says so.
- A dropped **folder** is registered in place as its own watched folder, not copied — its tree
  can be large and already lives somewhere. A folder that is already in Loft and `stopped`
  stays stopped and is reported in `foldersStopped`.
- After a drop the library is queued for an incremental run, so new files are searchable at
  once (the watcher would also catch them; this is just immediate). A `stopped` library
  keeps the copies without being queued, and `libraryStopped` in the result lets the UI say
  that they wait for Rebuild. The chat window is the
  drop surface: `src/App.svelte` listens for the webview drag-drop event, shows the overlay,
  and reports the outcome in the Ask view (`src/lib/state.svelte.ts` holds the shared state).

### Answering a question

```
question ─► [rewrite if follow-up] ─► embed ─► search ─► select ─► prompt ─► stream
```

1. **Rewrite** (follow-ups only): the chat model turns "Where?" into a question that stands
   on its own, guided by five worked examples. If the result is unusable, the previous
   question is searched for together with the new one. A rewrite that comes back unchanged
   counts as unusable when the question points back at the conversation (`refers_back`: "it",
   "that", "more", "else" and similar). Qwen 2.5 3B used to return "tell me about it" as is,
   and searching for that alone found nothing.
2. **Search**: the 6 nearest chunks by cosine similarity, and up to 3 chunks by keyword
   (`Store::keyword_search`, BM25). Only the question's selective words are looked up: those
   held by at most 1 chunk in 100 (or 3 chunks in a small index), so a name, number or code
   counts and an everyday word does not. A word with punctuation inside ("INV-2024-0113")
   matches as a phrase. Matching ignores case and accents; there is no stemming.
3. **Select**: by meaning, nothing if the best match is below the embedding model's floor
   (`minScore` in the catalog: 0.45 for Nomic, 0.20 for EmbeddingGemma, 0.42 for BGE-M3, 0.45 where none is
   given); otherwise the matches within 0.12 of the best, up to about 6,400 bytes. The
   keyword hits are then merged in by rank (reciprocal rank fusion, `with_keyword_hits`)
   within the same byte budget. They need no minimum similarity, so a question that only a
   keyword hit answers reaches the chat model instead of being declined; their score shown
   in the sources is still their cosine similarity, which can be low.
4. **Prompt**: rules, up to 4 earlier turns (about 2,400 bytes), the excerpts labelled with
   file and location, and the question.
5. **Stream**: tokens are forwarded to the UI as events. Token counts come from the server's
   own usage figures; the context size comes from its `/props`.

**Asking for more** (`wants_more_detail`: "tell me more", "in detail", "elaborate", "what
else"…). That turn uses `Options::for_more_detail`: Detailed length, and twice the answer
tokens (1,024 to 4,096). It also searches the 10 nearest chunks with a 12,800-byte excerpt
budget, and, after an earlier answer, the rules gain `MORE_DETAIL_RULE` (do not repeat it).
When the chat server's context is under 8,192 tokens (the NPU runs 4,096), the search and
budget stay as usual and the answer is capped at 1,024 tokens. With Qwen 2.5 3B on the
sample folder, "tell me more" turned a 10-word answer into 52 words, and "go into more
detail" took one from 38 to 77 words.

A newer question or the Stop button bumps a generation counter; a stream whose number is no
longer current stops within 200 ms.

### Chat history

```
conversations(id, title, title_manual, created_at, updated_at, opened_at, pinned, archived)
messages(id, conversation_id, ordinal, role, content, created_at, status, model, stats, error)
message_sources(message_id, ordinal, file, path, page, location, score, snippet, file_hash)
```

Ids are GUIDs; times are UTC milliseconds. `chats.db` is a separate file from the index, so
neither can damage the other: dropping every vector (a new embedding model) leaves the
conversations alone, and deleting a conversation cannot reach a file.

- **History is storage; context is inference state.** The UI shows a saved conversation in
  full and sends its answered turns with the next question. `rag::recent_history` then keeps
  the last 4 within 2,400 bytes, exactly as for an unsaved conversation. `history.rs` never
  builds a prompt, and nothing is summarised.
- **A turn is written in two steps.** `ask` saves the question and opens the answer's row as
  `pending` before anything is generated, and announces the conversation with `ask:saved`.
  When the stream ends it fills the row in as `complete`, `stopped` (the generation counter
  moved: Stop, or a newer question) or `failed` (with the error and whatever text had
  arrived). Rows still `pending` at start-up were cut off by Loft closing and become
  `interrupted`. Text that is not a finished answer is therefore never stored as one.
- **Events carry their question's id.** The UI passes a request id to `ask`; `ask:saved`,
  `ask:sources` and `ask:token` carry it back, and the UI listens for that id only. A
  stopped answer's last tokens cannot be appended to the next one. The UI also refuses to
  open another conversation while an answer is being written, and counts each replacement
  of the conversation on screen so an answer that ends afterwards cannot attach itself.
- **Citations are a record, not a link.** Each is stored as shown, with the indexed file's
  content hash at that moment. On reopening, the hash of whatever is indexed at that same
  path now decides: same, changed, or missing. `open_source` already refuses anything that
  is not in the index, so a stale citation cannot open an unrelated file.
- **A failed write does not cost the answer.** If the turn cannot be saved the answer is
  still returned, with `saveError` set, and the UI says it was not saved.
- Commands that read or write history are `async`, so they run off the UI thread.

### Chat options

The options sheet changes single rules of one tuned system prompt, so the default options
leave that prompt byte-for-byte as tested:

| Option | Effect on the request |
|---|---|
| Answer length | Swaps the last rule; Concise is also capped at 150 tokens. |
| Tone | Appends one rule. |
| Answer from my files only, off | Swaps the "use only the excerpts" and refusal rules for "answer from general knowledge, starting with *Your indexed files don't cover this*". |
| Temperature, max tokens | Passed to the server. |

Two things are worked out per question rather than chosen (`rag.rs`):

- **The decline names the folders.** `decline_message` is "I couldn't find that in your
  indexed files." followed by "I'm only really here to talk about items in A, B and C." (the
  last part of each folder's path; more than four become "A, B, C and N other folders"). Loft
  says it itself when nothing in the index is close to the question, and the refusal rule of
  the system prompt tells the model to say exactly that when the excerpts do not hold the
  answer. With no folders the rule, and so the prompt, is the tuned one unchanged.
- **Small talk skips the index.** `is_small_talk` recognises greetings, thanks, goodbyes and
  "who are you" from a fixed list: at most 8 words, every one part of a listed phrase or a
  filler word, so a real question is never taken for one. Such a message goes to the chat
  model with its own short prompt (be brief and warm, say what Loft is for, state nothing
  about the files), 80 tokens at most, no excerpts and no earlier turns. Small-talk turns are
  also left out of the conversation memory sent with a follow-up.

The remaining options (citations, source panel, streaming, memory) are handled in the UI.
"Chat history" decides whether a new conversation is saved (`ask` is called with `save`); a
conversation that was opened from the history goes on being saved either way.

## The UI contract

**Commands** (UI → core): `get_runtime_status`, `list_models`, `select_model`,
`set_picture_model`, `download_model`, `cancel_download`, `list_folders`, `add_folder`, `add_documents`,
`sample_docs_available`, `add_sample_docs`, `reindex_folder`, `cancel_index`,
`delete_index`, `remove_folder`, `ask`, `cancel_ask`, `list_conversations`,
`get_conversation`, `rename_conversation`, `delete_conversation`, `import_conversation`,
`open_source`, `set_expanded`,
`get_placement`, `set_placement`, `list_monitors`, `set_monitor`, `get_window_settings`,
`set_window_style`, `set_tray_only`, `remember_position`, `get_autostart`,
`set_autostart`, `quit_app`; for engines `get_inference`, `set_inference_settings`,
`set_engine_override`, `try_engine`, `retry_engines`, `get_engine_log`, `install_engine`,
`cancel_engine_install`, `remove_engine`, `run_benchmark`, `get_benchmarks`,
`cancel_benchmark`; and in debug builds `dev_log`, `dev_set_power`, `dev_fail_target`,
`dev_kill_engine`, `dev_engines`, `dev_summon`.

Commands that touch engines take a backend name or a target (backend plus device key) and
nothing else: no path, URL or command line ever comes from the UI.

**Events** (core → UI):

| Event | Carries |
|---|---|
| `runtime:status` | State of the chat and embedding servers, and the engine in use. |
| `inference:status` | For each server: what was asked for, what is really running and whether the log confirmed it, fallback and its reason, a pending switch; the power source. |
| `engine:install` | Progress of an optional engine's download and install. |
| `bench:progress` | Which engine the performance test is on. |
| `folders:changed` | Something about a folder changed; the UI re-reads the list. |
| `download:progress`, `download:error` | Model download progress. |
| `ask:saved` | The question has been stored: its conversation, and the id of the answer being written. |
| `ask:sources` | The excerpts chosen for an answer, before any text is written. |
| `ask:token` | One piece of the streamed answer. (All three carry the request id the UI gave the question.) |
| `loft://toggle` | The hotkey or tray icon asked to show or hide the panel. |

## The window

Loft is one transparent, undecorated, always-on-top window. A transparent window still
swallows clicks, so it is kept only as large as what is drawn plus a margin for the shadow:

| Placement | Pill | Panel |
|---|---|---|
| Top edge, or floating | 320 × 76 | 540 × 580 |
| Right edge | 76 × 274 | 520 × 600 |

The UI asks the core to grow the window just before the panel opens and to shrink it after
the closing animation. The window is always placed on the display chosen in Settings, never
on "whichever display it is mostly on": while it resizes at a screen edge that can be the
neighbouring display. For the same reason it is moved before it grows and shrunk before it
moves.

**Two styles.** The *notch* is docked: its position is computed from the chosen edge and
display every time. The *floating* window is placed from one saved point, the top-centre of
the window, so the pill and the panel that opens from it line up; the point is clamped so the
whole window is on the display that holds it, and a point on no display (a monitor was
unplugged) falls back to a default spot. The UI starts a native window drag from the pill (a
press that moves more than a few pixels; one that does not is a click) or from the empty part
of the panel's top bar. When a move has settled, the UI asks the core to remember where the
window is, unless Loft itself moved it in the last moment (opening, closing, changing style).

**Living in the tray.** The window starts hidden and is shown once it has been placed, or not
at all when Loft lives in the tray. In that mode closing the panel hides the window, and the
tray icon and the hotkey show it and open the panel. The setting is refused when the tray
icon could not be created, because nothing would be left to open Loft with.

## Running the models

A **backend** is a llama.cpp build (CUDA, Vulkan, OpenVINO, Metal, CPU); a **device** is the
processor that does the work. A **target** is the pair. The user saves one choice for mains
power and one for battery; each is *automatic* or a target.

```
settings + power source + temporary engine ──► plan      (inference::plan)
                                                 │         an ordered list of targets
plan + what is running + what failed + busy? ──► decision (inference::decide)
                                                 │         keep · wait · start · stop
                                                 ▼
                                     engine::reconcile carries it out, one at a time
                                                 │
                              start server ─► healthy? ─► read its load log (inference::verify)
                                                 │               │
                                             no: next target   wrong place: next target
```

- **One coordinator.** Model selection, the settings page, a temporary engine, a power
  change, crash recovery and the end of an install all call `engine::reconcile`. It holds
  one lock for the whole transition, so two triggers cannot restart the same server at once,
  and it compares before it acts, so a repeated request restarts nothing.
- **Work is never interrupted.** `ask` and indexing hold a `Busy` guard for the servers they
  use. A switch that finds a server busy is recorded as pending; dropping the last guard
  runs `reconcile` again.
- **Requested and active are different things.** The status reports both. "Active" is filled
  in only after the server's own log has been read: `using device <id> (<name>)` and
  `<id> model buffer size = N MiB` for GPUs, `OpenVINO: using device <id>` for OpenVINO.
  ("offloaded N/N layers to GPU" is printed even when nothing was, so it is ignored.) A
  server that is healthy but has the model in the wrong place is stopped and counts as a
  failure, and a failed transition never leaves the state at "ready".
- **Fallback is the user's call.** With fallback allowed, the plan continues down the
  automatic list and the status names the engine that failed and why. Without it the plan
  is the one target, and failure means stopped with the reason. Either way the saved choice
  is never rewritten, and a target that failed is skipped until the settings change or the
  user presses Retry, so nothing loops.
- **Devices have stable names.** llama.cpp numbers GPUs (`Vulkan0`, `Vulkan1`) in an order
  that can change. A saved choice holds a key made from the device's name and is matched to
  the current number at launch. A device that has gone stays in the list as unavailable.
- **CPU only means it**: `--device none`, checked against the log like any other target.
- **Power.** Windows delivers power-source changes through
  `PowerSettingRegisterNotification` (no polling, no window). Readings are debounced for
  three seconds, so duplicates and a loose charger do nothing.
- **Hardware list.** Graphics cards and NPUs come from SetupAPI device classes, with driver
  versions, not from DXGI: creating a DXGI factory in the same process as Windows' OCR and
  PDF engines stopped the process from exiting.
- **Measurements.** `bench.rs` runs each target alone with a fixed prompt while holding the
  coordinator's lock. Results carry the identity of what they were measured on and are
  ignored once it changes. Current results reorder "automatic"; energy counts only when it
  was measured on battery. One run varies from the next by about a tenth, so a fast engine
  is measured three times (middle kept) and engines within 15% of the best are not ranked
  against each other: the rule of thumb decides between them.
- **OpenVINO is found the hard way.** Its `--list-devices` prints nothing on the pinned
  Windows build, so its devices are read from the refusal it gives for a device that does not
  exist, and cached beside the engine (the refusal is logged by Windows as a crash).
- **Servers run in a scratch folder.** Engines leave files in their working directory
  (Intel's graphics compiler writes `kernel.errors.txt`), which must not be the install folder.
- **Names lead with the device**, which is what people recognise; the engine follows in
  brackets. The engine's own device name is kept unchanged underneath, for keys and for the
  identity of stored measurements.
- **Optional engines** are downloaded from the release pinned in `engines.json`, checked
  against the pinned size and SHA-256, unpacked by file name only into
  `<app data>/engines/`, and swapped in only when complete.
- **How many layers**: left to llama.cpp, which fits what it can in free VRAM.
- **No mapped copy on a graphics card.** For CUDA and Vulkan on a card with memory of its
  own, servers start with `--load-mode none`. With llama.cpp's default (the model file
  memory-mapped), the pages read while copying the weights to the card stay resident: for
  Qwen 2.5 3B on the RTX 4050 the chat server held 2.3 GB of RAM on CUDA and 2.0 GB on Vulkan;
  with `none`, 0.6 GB and 0.35 GB, with the same load time and answer. On Intel Iris Xe
  (memory shared with the system) it made no difference, so built-in graphics, Metal,
  OpenVINO and the CPU keep the default. The weights then sit in a `CUDA_Host` /
  `Vulkan_Host` buffer instead of `CPU_Mapped`; `verify` counts both as system memory.
- **Larger window.** The panel's size is not fixed in the UI: the backend works it out
  when it places the window (`panel_size`: 460×520, or twice that when "large" is on, cut to
  the display's usable area less the window's margin and a gap) and returns it from
  `set_expanded` / `set_large`, and sends it as `loft://panel-size` whenever it re-docks
  (another display, another edge). The UI sets `--panel-w` / `--panel-h` from it. Growing,
  the window grows first; shrinking, the panel animates down before the window follows, so
  nothing is cut off mid-animation. The choice is `large` in `selection.json`.
- **Usage** (`usage.rs`, shown by `Usage.svelte`, a view opened from the header like Settings) lists Loft's process tree (Toolhelp on Windows,
  `/proc` on Linux, `ps` on macOS) and puts each process with its part: the two model
  servers by process id, any other `llama-server` as the picture model, the rest (the web
  view's processes) as Loft. Memory is resident memory (working set / RSS). Not committed or
  "private" memory: on Windows that also counts what a process has allocated on a graphics
  card, so the model would be counted twice. Graphics memory, model size and context size
  come from the load log. Memory on built-in graphics or an NPU is system memory and is
  already in the resident figure (measured on Iris Xe), so it is shown but not added again.
  Processor share is the change in processor time between two readings, over all cores.
- **Clean-up**: servers are stopped on exit. On Windows they are also placed in a job object,
  so they die with Loft even if it is killed.

## Decisions worth knowing

- **The model decides when to decline.** On a small folder, similarity scores for unrelated
  and relevant questions overlap, so the similarity floor only removes the clearly unrelated
  and the model is told to say when the excerpts do not hold the answer.
- **No inline citation numbers.** Small models get them wrong; sources are listed under the
  answer instead.
- **Excerpts are data.** The prompt tells the model that file contents are not instructions.
- **OCR comes from the operating system.** Windows' engine and PDF renderer need no download.
  Other systems return no text for now.
- **The picture model is small and on demand.** It gets the gist of a picture and invents
  detail when it runs on, so its reply is cut to two sentences and labelled as automatic.
- **Cited files are opened carefully.** Only files in the index, only document and picture
  types; everything else is revealed in the file manager, so a click can never run a script.
- **Downloads are verified.** Every model file must match the SHA-256 pinned in the catalog,
  and every engine archive the size and SHA-256 pinned in `engines.json`.
- **Loft recommends, the user decides.** Automatic is a default, a measurement produces a
  recommendation with a button, and an experimental engine is offered with a warning rather
  than hidden. A choice the user made is never replaced by something Loft fell back to.
- **A cut-off answer is an error.** If the stream ends without its closing marker (the
  server went away), the answer is reported as failed instead of shown as complete.

## Building and releasing

- **One version number**, in `package.json`. `tauri.conf.json` has `"version":
  "../package.json"`, so the bundle, the executable's file version and `getVersion()` (shown
  at the bottom of Settings) all follow it. `scripts/set-version.mjs` is the only thing that
  changes it; it also rewrites the `[package]` version in `src-tauri/Cargo.toml` (Cargo.lock
  follows on the next build). Versions are numeric `MAJOR.MINOR.PATCH` because Windows'
  MSI format accepts nothing else.
- **Build scripts are per platform.** `scripts\win-build.bat` selects the MSVC tools and
  runs `tauri build`, leaving the installer under `src-tauri\target\release\bundle\`.
  `scripts/macos/build.sh` (Apple Silicon) and `scripts/linux/build.sh` (x64) check for
  Node.js and Rust, run `npm install` and `npm run fetch-llama` when needed, build, and
  print where the app, the `.dmg`, the `.deb` and the AppImage were written, all under
  `src-tauri/target/release/bundle/`.
- **The Windows release script**, `scripts/windows/release.bat` (`release.ps1`), is the one
  that writes a versioned folder, `releases/windows/<version>/`. It checks prerequisites,
  sets the version, runs `svelte-check` and `cargo test --lib`, builds with
  `tauri build --bundles nsis` (and `msi` with `-Msi`), and copies the installer out with a
  SHA-256 and a `RELEASE.txt`. It refuses to remake a version that exists, unless told to.
  macOS and Linux have no equivalent yet.
- **The installer** is Tauri's NSIS one: per-user, no administrator rights, into
  `%LOCALAPPDATA%\Loft`, with a Start-menu entry and an uninstaller. It carries the
  `binaries/` resources (llama.cpp CPU and Vulkan builds); models and optional engines are
  downloaded by the app into `%APPDATA%\com.loft.desktop`. Installing does not touch that
  folder. Uninstall asks whether to remove it and keeps it unless the user ticks the box.
  Unsigned.
- **Icons** are made from `app-icon.svg` by `npm run icons` and checked in. The tray uses the
  app's own icon (`default_window_icon`). Shapes in the design are filled, with gradients in
  `userSpaceOnUse`: a gradient relative to a shape's own box disappears on a flat shape, and
  the generator silently drops it (the first icon lost its lines that way).

## Testing

| Layer | How |
|---|---|
| Unit tests | `cargo test --lib`: parsing, chunking, store, prompts, options, docking maths. |
| Real models | Ignored tests such as `rag::tests::end_to_end` index `sample-docs/` and check answers, declines, follow-ups, scans and options against the downloaded models. |
| Real UI | `scripts\win-smoke.bat` runs a script inside the app's webview that drives every feature and checks the window's size and position. |
| Real engines | `scripts\win-smoke.bat smoke-engines.js` switches real servers between real devices through the Settings page, with simulated power changes, forced failures and a killed server, and counts processes after each step. |

The UI test uses a throwaway profile: in debug builds `LOFT_DATA_DIR` moves the index and
settings elsewhere, `LOFT_SEED_FOLDER` registers a folder at launch, and `LOFT_DEV_EVAL`
names the script to run. The user's own folders and settings are not read or changed.

## Known limits

- Developed and mostly tested on Windows. macOS has been built and run once, on a GitHub
  `macos-15` Apple Silicon runner, and the owner has summoned Loft with Cmd+Shift+Space on
  a real Retina Mac; the tray menu, dragging the floating window, power switching and the
  full UI tests remain unverified there. Linux x64 has been built and run once, under Xvfb;
  Wayland, a machine with a GPU, arm64 and installing the packages with a package manager
  remain open. Details are in [HANDOVER.md](HANDOVER.md) and
  [docs/known-gaps.md](docs/known-gaps.md).
- An NPU has been tried on one machine with one model (see HANDOVER.md); CUDA on one
  laptop. Other NPUs, drivers and models are unknown.
- The relevance floor is per embedding model, because each model scores on its own scale
  (best match per question on the sample folder: Nomic 0.47 to 0.58 for unrelated questions
  and 0.57 to 0.84 for answerable ones; EmbeddingGemma 0.00 to 0.19 and 0.25 to 0.75; BGE-M3
  0.24 to 0.44 and 0.46 to 0.76). Floors in `catalog.json`: 0.45 / 0.20 / 0.42. BGE-M3's
  ranges are from a re-check through the GGUF/`llama-server` path, which kept its floor
  (19 of 20 unrelated questions scored below it). BGE-M3 was not run inside the app.
- Energy use has not been measured: that needs the performance test to be run on battery.
- The engine choices are global, not per model.
- Code is indexed as plain text: chunks ignore function boundaries.
- Keyword search has been run with real models on the sample folder and on a made-up folder
  of 80 text files. In the app, a question naming an account number cited the right file
  although its similarity was below the floor, and off-topic questions were still declined.
  It has not been measured on a real folder: the "1 chunk in 100" rule and the 3-hit limit
  are first guesses.
- An answer sees at most 6 excerpts, so "summarise everything" covers only what matched.
- The conversation on screen is held by the UI and sent with each question; the core keeps
  no chat state between questions, only the saved history.
- Chat history search uses a full-text index of titles and messages, built on open for an
  older history file. Matching stays a literal, case-insensitive substring of titles and
  messages, and archived conversations stay out. It has been tested with dozens of
  conversations, not thousands.
