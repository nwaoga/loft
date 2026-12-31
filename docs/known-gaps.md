# Known gaps

**Optional cloud brains:** Codex and Grok have been exercised with installed CLIs
on Windows, including synthetic conversation switching, cancellation, and the real
webview selector/history flow without local models. Claude's parser and error paths
are unit-tested, but a live Claude reply has not been verified because the installed
CLI is signed out. macOS/Linux CLI discovery and process-group cleanup have not been
run. Voice questions use the same Ask path; physical microphone/speaker behavior
was not repeated as part of the brain-switching checks. See [Brains](brains.md).

[HANDOVER.md](../HANDOVER.md) sets out what was verified on which system, what was not, and how
to check the rest on other hardware and operating systems.

- **macOS has been built and run once, on a GitHub `macos-15` Apple Silicon runner**
  (macOS 15.8.2, 14 November 2026). `macos-14` no longer exists as a runner image. That
  machine is not Retina (1024×768 at 1×) and its GPU is the paravirtual device llama.cpp
  calls `MTL0`. What that run showed, and what it did not, is in
  [HANDOVER.md](../HANDOVER.md). In short: `fetch-llama` and the Metal server work, a debug
  build answered from `sample-docs` on Metal with a citation, the non-resizable window
  resized (collapsed, expanded, larger, and the right edge), the tray icon was created and
  is visible in the menu bar, the hotkey registered with no error, and `tauri build`
  produced an ad-hoc-signed `.app` and `.dmg` that launched. **The owner has pressed
  Cmd+Shift+Space on a real Retina Mac and it summoned Loft.** The runner itself is not
  Retina and did not press the key or open the tray menu. **Still not done on macOS:**
  opening the tray menu, dragging the floating window, battery or power switching (now
  read via `pmset`, but not yet re-verified on a Retina Mac), OCR, and the full `smoke-ui.js` /
  `smoke-restart.js` scripts.
- **Linux x64 has been built and run once, under Xvfb at 1920×1080.** The record (CPU
  answer, window sizes, the panel icon, Ctrl+Shift+Space via `xdotool`, the `.deb` and
  AppImage) is in [HANDOVER.md](../HANDOVER.md). How to build is in [Building](building.md).
  Still open: Wayland, a machine with a GPU, arm64, and installing those packages with a
  package manager.
- **Not exercised by any test:** the native Add-folder dialog,
  clicking a source to open it, clicking the tray icon (it needs a real click), turning on
  Launch at login (only allowed in an installed build), and installing from the installers
  (they are built; the installed copy has not been run through a package manager). The
  remove-folder button and its confirmation are now used by `scripts/smoke-ui.js`.
- **The NPU has been run on one machine, with one model.** See
  [OpenVINO and the NPU](engines.md#openvino-and-the-npu-what-experimental-means-here).
- **CUDA was run on one laptop, OpenVINO on two.** `fetch-llama cuda` /
  `fetch-llama openvino` share the rules of the in-app installer but have not themselves been
  run for those two engines.
- **The relevance floor is measured for three embedding models.** Each embedding model
  scores on its own scale, so each has its own floor in `catalog.json` (`minScore`): 0.45 for
  Nomic Embed Text, 0.20 for EmbeddingGemma, and 0.42 for BGE-M3, all measured on the sample
  folder. `select_context` keeps a hit when its score is greater than or equal to that floor.
  (With one floor for both, EmbeddingGemma found nothing: it scores a relevant excerpt
  around 0.25 to 0.35.) Other folders may sit differently from the sample one.
  BGE-M3's floor came from the dense Hugging Face weights on `sample-docs`. A re-check through
  the GGUF/`llama-server` path kept 0.42: unrelated questions scored 0.24 to 0.44 (19 of 20
  below the floor) and answerable ones 0.46 to 0.76. Short lookups of a name or code often
  score lower and rely on keyword search. BGE-M3 was not run inside the app.
- **Keyword search has been run with real models only on the sample folder and a made-up
  one** (the 80-file check further down). In the app,
  a question naming an account number that one file holds cited that file although its
  similarity was below the floor, and off-topic questions were still declined. It has not
  been measured on a real folder. The one-time full-text build is timed with the refresh
  selection further down.
- **macOS power detection via `pmset` has not been verified on this Windows review machine**,
  or on a real Retina Mac. Loft polls `pmset -g batt` every 30 seconds and treats an unread
  result as unknown, which it already treats as mains power.
- **Dragging the floating window and clicking the tray icon need a real hand.**
  The tests resize and move the window themselves. On the macOS runner the tray icon shows
  in the menu bar and nobody opened that menu; the owner has pressed Cmd+Shift+Space on a
  real Retina Mac. On Linux the indicator was drawn in the panel and `xdotool` sent
  Ctrl+Shift+Space, which opened the panel. Nobody has clicked the icon.
- **Power changes were simulated.** Windows' power notification is registered and the
  switching logic is tested end to end with simulated readings, but the charger was not
  actually pulled, and no energy figure has been measured (that needs a run on battery).
- **Indexing's recovery from a crash was tried by hand once; a lost share never was.** A
  file is not stored when the embedding model stops answering, files under a place that
  could not be scanned are kept, and a folder whose run was cut short is queued again when
  the model is back. Killing the real embedding server twice during one long run (Windows,
  Vulkan, 200 generated files) put the folder in error, kept the finished files, and
  indexing carried on to the end once the server was back. That run used a one-off script:
  the automated tests cover a stand-in server and which folder states are re-queued. Nobody
  has unplugged a share during a scan (none could be disconnected safely when this was
  tried), so keeping those files is tested on the rule alone. A folder on a drive
  that is missing at launch is picked up when the path returns, unless that folder is stopped
  or its index was deleted; that resume is unit-tested against a temporary folder, not by
  unplugging a real drive. So is the choice to start watching again on Rebuild.
- **The one-time refresh of dense text in older indexes can miss some files.** Tables of
  figures, logs and code often took more than the 512 tokens the embedding server accepted,
  so their vectors described only the start of each chunk, or the chunk was left out. The
  limit is now 2,048 tokens, and Loft refreshes the files of an older index that look
  affected. Older indexes kept no record of which chunks those were, so files are chosen by
  estimating token counts from the stored text. On about 670 sample chunks the estimate
  caught 237 of 241 over-long chunks for Nomic and 134 of 142 for EmbeddingGemma, and none
  of the missed ones was over 600 tokens. German prose with Nomic was one miss. BGE-M3 uses
  the higher of the two estimates and was not measured. A chunk that was left out is found
  only if another chunk marks its file, if the chunks on either side no longer overlap, or
  if a plain-text file lost more than half its text. Chunks left out of PDFs and pictures
  are not recovered, because those are refreshed from stored text. Some unaffected files are
  read again and have their tokens counted. An index with many dense files can take a
  while to refresh, especially on the CPU, and choosing the files reads every stored chunk
  once at launch. After that refresh, Loft cannot be sure an older index is complete, so
  each folder that still has indexed text shows a note offering Rebuild. Stopped and idle
  folders are not rebuilt automatically. The note stays until that folder is rebuilt or its
  index is deleted. An index that had already been stamped current before this note existed
  does not get the note. The refresh is covered by unit tests and by the real-model test
  `dense_text_is_embedded_whole`. Rebuild covers anything missed. The larger limit was tried with Nomic and
  EmbeddingGemma on Vulkan and the CPU, not with BGE-M3, CUDA or Metal. OpenVINO keeps 512,
  and there long chunks are split into smaller ones. Very dense text is slow to embed on the CPU. Stop drops the
  embedding request in progress when the client can cancel it; the unfinished file is not stored as complete.
  A question close to the 2,000-character limit that is nearly all digits or symbols is shortened or split for
  search rather than failing the question.
- **Chat history has only been tested with dozens of conversations**, not thousands. Search
  uses a full-text index over titles and messages, built when an older history file is
  opened. Matching stays literal and case-insensitive, and archived conversations stay out
  of the list and the search. A search of one or two characters still uses a short scan,
  because the index looks up pieces of three characters.
- **Refresh selection and the keyword-search build were timed on a generated index**, not
  on a real folder. A temporary database held 400 text files and 10,000 overlapping chunks
  (8,000,000 bytes of stored text). In a release test build, choosing the files to refresh
  took 42.1 ms and marked 40 of those files; a debug build took 167.5 ms. Opening that
  index without its keyword-search table, which rebuilds the full-text index, took 45.9 ms
  in release and 89.2 ms in debug. The real `loft.db` was not used. A larger or denser
  index will take longer, and launch still waits for both of those steps.
- **Per-model engine choices are not implemented**: the plugged-in and battery choices apply
  to whichever chat model is selected.
- **Unsigned installers**, no auto-updater.
- Models, the index (`loft.db`) and the model selection live in the app-data folder named
  after the bundle identifier `com.loft.desktop` (on Windows: `%APPDATA%\com.loft.desktop`).
  The Windows NSIS uninstaller asks whether to remove that folder. The box is unchecked, so
  the data stays unless you tick it; a silent uninstall keeps it. That ask has not been
  clicked through on a real profile. The optional MSI uninstaller was not checked.
- Picture descriptions were judged on about a dozen pictures (stock wallpapers, drawn charts,
  a document), not on personal photos, and only with SmolVLM 500M. A larger vision model
  would describe more accurately; none is in the catalog yet.
- OCR (scanned PDFs, pictures) works on Windows only, and has been tried only on clean,
  computer-drawn sample scans, not on photographed or skewed pages. Opening a PDF at its page
  is built for the common Windows PDF apps but has not been clicked through by hand.
- Answer and follow-up tuning was done on a four-file sample folder with Qwen 2.5 3B + Nomic
  embeddings. A check on 29 December 2026 used a made-up folder of 80 text files (139 chunks)
  and left the settings unchanged; a real user's folder has still not been measured.
  - The right file was among the excerpts for all 34 answerable questions with both Nomic and
    EmbeddingGemma. Keyword search supplied 2 of those with Nomic and 4 with EmbeddingGemma.
    With Nomic, all 10 unrelated questions scored above the 0.45 floor (0.46 to 0.59), so the
    chat model had to decline them. With EmbeddingGemma all 10 scored below 0.20.
  - With Nomic, Qwen 2.5 3B answered 33 of 34 correctly and declined 20 of 20 unanswerable
    questions, Llama 3.2 3B 34 and 20, and Gemma 3 4B 32 and 19. Gemma's two misses gave the
    right fact followed by the "couldn't find" sentence, so they counted as declines.
  - Of 22 follow-ups that depend on earlier turns, the rewrite named the subject 20 times
    with Qwen, 21 with Llama and 18 with Gemma. All three left some follow-ups without a
    pronoun ("When is the interim report due?") unexpanded. Of 6 questions that changed the
    subject, Qwen and Llama each tied one to the old topic and Gemma none. When such a
    question contains "there", "it" or "this" and is rightly left unchanged, Loft still
    searches with the previous question added.
- Twice, a single question has taken 13–19 s to start (once on the first answer after launch,
  once before the sources appeared) on the Vulkan build, and was fast when repeated. The cause
  of those two was not recorded. On 29 December 2026, on an RTX 5070 Ti Laptop GPU, the same
  pattern appeared when the NVIDIA driver's shader cache was pointed at an empty folder
  (`__GL_SHADER_DISK_CACHE_PATH`). Across 8 such starts the first answer took 7.5 to 10.5 s
  with Qwen 2.5 3B, 9.3 s with Llama 3.2 3B and 15.6 to 30.2 s with Gemma 3 4B. When the first
  question was a follow-up, 8.2 to 12.3 s passed before the sources appeared, because the
  rewrite runs first. The engine log put the time in prompt evaluation, and the same question
  or a later launch with that cache filled was fast again. Under normal conditions, 18 starts
  and about 360 questions, including after up to 3 minutes idle and during indexing, never
  took more than 3.6 s to start. Nothing has been changed for this, and it was not tried on
  the RTX 4050 where Loft was developed.
