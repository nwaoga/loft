# Choosing Loft's brain

The **Brain** selector above the conversation chooses **Local**, **Codex**,
**Claude**, or **Grok**. It applies to typed questions and voice questions. Local
is the default. Switching is disabled while an answer is running; Stop it first.
Switching while a spoken reply is playing stops that playback.

Open **Settings → Brain** to check connections, see sign-in instructions, or set
an optional model ID for each provider. A blank model uses that CLI's account
default. Your choice and each provider's model ID are remembered on this computer.

| Brain | Requires | Sign in in your terminal |
|---|---|---|
| Local | A chat model downloaded and selected in Loft | No account |
| Codex | Codex CLI on PATH | `codex login` |
| Claude | Claude Code CLI on PATH | `claude auth login` |
| Grok | Grok Build CLI on PATH | `grok login` |

After installation or signing in, click **Refresh connections**. Restart Loft if
an installer changed PATH. Loft uses each CLI's normal authentication; it does
not import credentials from another app or store provider API keys in settings.
Subscriptions, model access and usage limits depend on that CLI and your account.

## Files and general questions

**My files** keeps Loft's grounded file-answer behavior and requires the local
embedding model. **Files + general knowledge** also allows questions the files
do not answer, and can work without local models when a cloud brain is selected.
When the embedding model is running, Loft still searches the index for context.
Retrieval errors are reported rather than silently ignored.

File parsing, indexing and embedding stay local. With a cloud brain, your question,
the recent conversation, and the relevant retrieved excerpts are sent to that
provider. Follow-up rewriting also uses the selected brain. The whole folder and
raw microphone audio are not uploaded by Loft. Provider CLIs and services can
retain their own records under their own settings and data policies. The Ask
panel displays a cloud notice whenever a cloud brain is selected.

## Switching during a conversation

Loft owns the visible conversation and saved history. The next brain receives the
recent completed turns, within Loft's existing context budget, rather than another
provider's private session. Answers show their provider/model label, which is
also saved with each turn. Failed and stopped answers are not sent as completed
context. Selecting a brain does not change earlier answers or citations.

Each external answer uses a fresh provider session. There is no automatic fallback
to another cloud provider. Stop cancels the active request and terminates its CLI
process tree; a late answer cannot start speaking or enter another conversation.
Voice recognition and reading replies aloud continue to run locally on Windows.

This integration supplies answers and file excerpts. It does not enable agents to
edit your files or control apps. Claude and Grok are launched without built-in
tools; Codex uses a read-only sandbox with approvals disabled and instructions
to answer only from supplied context. Loft rejects provider approval requests.

## Implementation and verification

`src-tauri/src/brain.rs` owns CLI discovery, account checks, Codex's app-server
protocol, Claude/Grok JSON streams, cancellation and process cleanup. The RAG
pipeline routes both follow-up rewriting and final answers through the selected
provider, while its retrieval stays unchanged. The frontend keeps provider
preferences separately from local inference-engine settings.

Run `npm test`, `npm run check`, and `cargo test --lib` (using
`scripts/msvc-env.bat` first on Windows). Optional account-backed checks use only
public synthetic prompts and consume quota:

```powershell
$env:LOFT_TEST_BRAIN = 'codex' # or grok / claude
cargo test --lib brain::tests::live_provider -- --ignored
cargo test --lib brain::tests::live_switch_and_cancel -- --ignored
```

The latter checks synthetic conversation continuity through Codex and Grok,
general answers without a local model or index, and cancellation during startup.
Claude's live test requires signing in first. CLI versions can change their
protocols; a missing completion event is treated as a failed answer.

The native UI smoke test is `scripts/smoke-brains.js`. Set `LOFT_DATA_DIR` and
`WEBVIEW2_USER_DATA_FOLDER` to fresh test directories, set `LOFT_DEV_EVAL` to
that script's absolute path, then run `scripts\win-dev.bat`. It checks the
selector, Codex-to-Grok continuity, saved provider labels and Stop, using only
fictional data. The test quits its own Loft window when finished. Never point
this test at your normal profile.
