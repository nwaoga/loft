<script lang="ts">
  import { onMount, tick } from "svelte";
  import { addSampleDocs, ask, cancelAsk, getConversation, importConversation, openSource, sampleDocsAvailable } from "../api";
  import { ui, drop, type Tab } from "../state.svelte";
  import type { AskStats, Conversation, FolderInfo, MessageStatus, SavedMessage, Source } from "../types";
  import { basename, fileTag } from "../format";
  import { renderMarkdown } from "../markdown";
  import { chatOptions, answerOptions, chatOptionsChanged } from "../chat-options.svelte";
  import Icon from "./Icon.svelte";
  import ChatOptions from "./ChatOptions.svelte";
  import History from "./History.svelte";
  import VoiceControls from "./VoiceControls.svelte";
  import VoiceIndicator from "./VoiceIndicator.svelte";
  import { connectAsk, pressTalk, releaseTalk, stopVoice, voice } from "../voice/app-voice.svelte";
  import { visualState } from "../voice/controller";
  import { voicePrefs } from "../voice/prefs.svelte";
  import type { AskOutcome } from "../voice/types";
  import { BRAINS } from "../brains";
  import { brainPrefs, brainChoice, saveBrain } from "../brains.svelte";
  import { saveChatOptions } from "../chat-options.svelte";

  let {
    ready = true,
    hint = null,
    folders = null,
    voiceUi = true,
  }: {
    ready?: boolean;
    /** What still has to happen before answers work, and the tab that fixes it. */
    hint?: { text: string; tab?: Tab } | null;
    folders?: FolderInfo[] | null;
    /** False in the simulated demo, which brings its own voice controls. */
    voiceUi?: boolean;
  } = $props();

  const voiceOn = $derived(voiceUi && voicePrefs.enabled);
  /** A transcript held for review, because a typed draft was in the box. */
  let heard = $state("");

  onMount(() => {
    if (!voiceUi) return;
    connectAsk({
      session: () => chatSession,
      async submit(text) {
        heard = "";
        // Never over a typed draft, and not before answers can be written.
        if (question.trim() || !ready) {
          heard = text;
          return null;
        }
        return submit(text);
      },
    });
  });

  function isSampleDocs(path: string): boolean {
    return path.replace(/\\/g, "/").endsWith("/sample-docs") || basename(path) === "sample-docs";
  }

  const sampleAlreadyAdded = $derived((folders ?? []).some((f) => isSampleDocs(f.path)));

  /** One question and its answer, as shown in the conversation. */
  interface TurnView {
    brain?: string;
    id: number;
    question: string;
    answer: string;
    sources: Source[];
    /** The sources drawer as the user left it; `null` = follow the "Source panel" option. */
    sourcesOpen: boolean | null;
    /** Context usage of this answer, once it has finished. */
    stats: AskStats | null;
    error: string;
    /** How the answer ended; null while it is being written. Only "complete" is a finished answer. */
    status: MessageStatus | null;
    /** Set when the turn could not be saved in the chat history. */
    saveNote: string;
  }

  // The conversation on screen. Each new question is sent with the turns
  // before it, so a follow-up ("and when does it start?") is understood; the
  // answer engine then uses only the last few of them, within a budget. What
  // is shown (and saved) is the whole conversation; what the model is sent
  // is not.
  let nextId = 0;
  let turns = $state<TurnView[]>([]);
  /** The saved conversation these turns belong to; null = not saved (yet). */
  let conversation = $state<Conversation | null>(null);
  /** Counts each time the conversation on screen is replaced, so that an
   *  answer which ends afterwards cannot attach itself to the new one. */
  let chatSession = 0;
  let historyOpen = $state(false);
  let question = $state("");
  let openError = $state("");
  let inputEl: HTMLTextAreaElement | undefined = $state();
  let threadEl: HTMLDivElement | undefined = $state();
  // Follow the answer as it grows, unless the user has scrolled up to read.
  let stick = true;

  // "Chat & Answers" options: a sheet over the conversation, opened from the
  // button beside Send. Esc closes it (and must not also close the panel).
  let optionsOpen = $state(false);
  let sampleAvailable = $state(false);
  let sampleBusy = $state(false);

  async function trySampleDocs() {
    sampleBusy = true;
    try {
      await addSampleDocs();
      ui.tab = "folders";
    } catch (e) {
      openError = String(e);
    } finally {
      sampleBusy = false;
    }
  }
  $effect(() => {
    if (!optionsOpen) return;
    // Caught on the way down, wherever the focus is, so that the panel's own
    // Esc handling never sees it.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      optionsOpen = false;
      e.stopPropagation();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  });

  // Chat history option. "Save locally" keeps every conversation in the chat
  // history (a database on this computer), where it can be found, resumed,
  // renamed and deleted. Otherwise a new conversation lasts until Loft quits,
  // or with "Don't save" only until the panel is closed. A conversation that
  // was opened from the history goes on being saved either way.
  const saving = $derived(chatOptions.history === "local");
  const ACTIVE_KEY = "loft.activeConversation";
  /** Where an older Loft kept its one saved conversation. */
  const OLD_CHAT_KEY = "loft.chat";

  /** Note which conversation is open, to reopen it at the next launch. */
  function remember(id: string | null) {
    try {
      if (id) localStorage.setItem(ACTIVE_KEY, id);
      else localStorage.removeItem(ACTIVE_KEY);
    } catch {
      /* not remembered: Loft just starts with a fresh chat */
    }
  }

  /** Saved messages as the turns shown: each question with the answer after it. */
  function turnsOf(messages: SavedMessage[]): TurnView[] {
    const shown: TurnView[] = [];
    for (const m of messages) {
      if (m.role === "user") {
        shown.push({ id: nextId++, question: m.content, answer: "", sources: [], sourcesOpen: null, stats: null, error: "", status: null, saveNote: "" });
      } else if (shown.length) {
        const t = shown[shown.length - 1];
        t.answer = m.content;
        t.brain = m.model ?? undefined;
        t.sources = m.sources;
        t.stats = m.stats ?? null;
        t.status = m.status;
        t.error = m.status === "failed" ? m.error || "This answer could not be written." : "";
      }
    }
    return shown;
  }

  /** Put a fresh, unsaved conversation on screen. Nothing saved is deleted. */
  function freshChat() {
    stopVoice();
    heard = "";
    chatSession++;
    turns = [];
    conversation = null;
    remember(null);
    openError = "";
  }

  /**
   * Open a saved conversation, exactly as it was saved (nothing is asked of
   * the model), ready for a follow-up. Not while an answer is being written:
   * that answer belongs to the conversation on screen.
   */
  async function openConversation(id: string, quiet = false) {
    if (busy) return;
    stopVoice();
    heard = "";
    try {
      const view = await getConversation(id);
      chatSession++;
      turns = turnsOf(view.messages);
      conversation = view.conversation;
      remember(id);
      openError = "";
      historyOpen = false;
      stick = true;
      await tick();
      if (threadEl) threadEl.scrollTop = threadEl.scrollHeight;
      inputEl?.focus();
    } catch (e) {
      remember(null);
      if (!quiet) {
        openError = String(e);
        historyOpen = false;
      }
    }
  }

  onMount(async () => {
    sampleDocsAvailable().then((ok) => (sampleAvailable = ok));
    // Once: bring the conversation an older Loft kept in the webview's
    // storage into the chat history. (Left in place if that fails.)
    try {
      const old = JSON.parse(localStorage.getItem(OLD_CHAT_KEY) ?? "null");
      const kept = (Array.isArray(old) ? old : [])
        .filter((t) => t && typeof t.question === "string" && typeof t.answer === "string")
        .map((t) => ({
          question: t.question as string,
          answer: t.answer as string,
          sources: Array.isArray(t.sources) ? (t.sources as Source[]) : [],
          stats: (t.stats ?? null) as AskStats | null,
          error: typeof t.error === "string" ? t.error : "",
        }));
      if (kept.length) remember((await importConversation(kept)).id);
      localStorage.removeItem(OLD_CHAT_KEY);
    } catch {
      /* try again next time */
    }
    // Carry on where the last session left off.
    let last: string | null = null;
    try {
      last = saving ? localStorage.getItem(ACTIVE_KEY) : null;
    } catch {
      /* storage unavailable */
    }
    if (last && !turns.length) await openConversation(last, true);
  });

  $effect(() => {
    if (chatOptions.history === "none" && !ui.expanded && !ui.asking && turns.length) freshChat();
  });

  /** Whether a turn's sources drawer is open, given the "Source panel" option. */
  function sourcesOpen(t: TurnView, last: boolean): boolean {
    if (t.sourcesOpen != null) return t.sourcesOpen;
    return chatOptions.sourcePanel === "expanded" || (chatOptions.sourcePanel === "auto" && last);
  }

  // With "Stream responses" off, the answer is held back until it is complete.
  let writing = $state(false);

  const busy = $derived(ui.asking);
  const lastTurn = $derived(turns[turns.length - 1]);

  /**
   * Ask what is in the question box, or `text` instead (the box is then left
   * as it is). With `again`, `text` is the last question asked once more:
   * `retry` has taken its turn off the screen, and the saved copy of that
   * turn is replaced too.
   */
  async function submit(text?: string, again = false): Promise<AskOutcome | null> {
    const q = (text ?? question).trim();
    if (!q || busy) return null;
    drop.note = null; // asking a question clears the last drop note
    // Turns that never got an answer (stopped at once, failed) are not context;
    // and with "Remember conversation context" off, nothing is.
    const history = chatOptions.remember
      ? turns.filter((t) => t.answer.trim() && !t.error && t.status === "complete").map((t) => ({ question: t.question, answer: t.answer }))
      : [];
    const chosenBrain = brainChoice();
    const brainName = BRAINS.find((b) => b.id === chosenBrain.provider)?.name ?? "Local";
    turns.push({ id: nextId++, brain: chosenBrain.model ? `${brainName}/${chosenBrain.model}` : brainName, question: q, answer: "", sources: [], sourcesOpen: null, stats: null, error: "", status: null, saveNote: "" });
    const turn = turns[turns.length - 1];
    // The answer belongs to the conversation that is on screen now. If that
    // is replaced before it ends (New chat), it must not follow.
    const mine = chatSession;
    if (text === undefined) question = "";
    openError = "";
    stick = true;
    ui.asking = true;
    const stream = chatOptions.stream;
    let held = ""; // the answer so far, when it is not being shown as it arrives
    try {
      const res = await ask(
        q,
        history,
        answerOptions(),
        (chunk) => {
          if (stream) {
            turn.answer += chunk;
          } else {
            held += chunk;
            writing = true;
          }
        },
        (found) => (turn.sources = found),
        {
          conversation: conversation?.id ?? null,
          save: saving,
          retry: again,
          brain: chosenBrain,
          // The question is stored before the answer starts: from here on
          // this is a saved conversation with a name.
          onSaved: (saved) => {
            if (mine !== chatSession) return;
            conversation = saved;
            remember(saved.id);
          },
        },
      );
      // The final response is authoritative if native events and the command
      // response were delivered in different webview tasks.
      turn.answer = res.answer;
      turn.sources = res.sources;
      turn.stats = res.stats ?? null;
      turn.status = res.status ?? "complete";
      turn.saveNote = res.saveError ?? "";
      if (res.conversation && mine === chatSession) conversation = res.conversation;
    } catch (e) {
      if (!stream) turn.answer = held;
      turn.error = String(e);
      turn.status = "failed";
    } finally {
      writing = false;
      ui.asking = false;
    }
    return { status: turn.status ?? "failed", answer: turn.answer };
  }

  /** A question asked by hand (typed, an example, a held transcript): any
   *  voice turn ends first. While busy it does nothing, as before, and leaves
   *  a spoken question's answer alone. */
  function askByHand(text?: string) {
    if (busy || !(text ?? question).trim()) return;
    stopVoice();
    heard = "";
    submit(text);
  }

  /**
   * Ask the last question again, for another answer in place of the one
   * shown. That answer is not sent along as context, so the new one is not
   * written from it.
   */
  async function retry() {
    if (busy || !lastTurn) return;
    stopVoice();
    const q = lastTurn.question;
    turns.pop();
    await submit(q, true);
  }

  /** The turn whose answer was just copied, for a moment. */
  let copied = $state<number | null>(null);

  /** Copy an answer as the model wrote it (Markdown and all). */
  async function copyAnswer(t: TurnView) {
    try {
      await navigator.clipboard.writeText(t.answer);
    } catch {
      // No clipboard access for the page: the old way, through a selection.
      const box = document.createElement("textarea");
      box.value = t.answer;
      box.style.position = "fixed";
      box.style.opacity = "0";
      document.body.appendChild(box);
      box.select();
      const done = document.execCommand("copy");
      box.remove();
      if (!done) {
        openError = "The answer could not be copied.";
        return;
      }
    }
    copied = t.id;
    setTimeout(() => {
      if (copied === t.id) copied = null;
    }, 1600);
  }

  /** Start over. The conversation left behind stays in the chat history. */
  async function newChat() {
    stopVoice(); // first: a spoken question is cancelled with its turn
    if (busy) await cancelAsk();
    freshChat();
    historyOpen = false;
    inputEl?.focus();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      askByHand();
    }
  }

  async function open(s: Source) {
    openError = "";
    try {
      await openSource(s.path, s.page);
    } catch (e) {
      openError = String(e);
    }
  }

  async function toggleSources(t: TurnView, e: MouseEvent) {
    const drawer = (e.currentTarget as HTMLElement).closest(".sources");
    t.sourcesOpen = !sourcesOpen(t, t === lastTurn);
    if (!t.sourcesOpen) return;
    // Bring the opened list into view when it lands below the fold.
    await tick();
    drawer?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  }

  /** "plan.md, faq.txt": the files behind an answer, each named once. */
  function fileList(sources: Source[]): string {
    return [...new Set(sources.map((s) => s.file))].join(", ");
  }

  const num = (n: number) => Math.round(n).toLocaleString();

  /** "58 tokens · 41/s" under an answer. */
  function turnStats(s: AskStats): string {
    const speed = s.tokensPerSecond ? ` · ${Math.round(s.tokensPerSecond)}/s` : "";
    return `${num(s.answerTokens)} tokens${speed}`;
  }

  /** What went into an answer, spelled out for the tooltip. */
  function statsDetail(s: AskStats): string {
    const parts = [
      `${s.excerpts} ${s.excerpts === 1 ? "excerpt" : "excerpts"} from your files`,
      s.turnsSent ? `${s.turnsSent} earlier ${s.turnsSent === 1 ? "turn" : "turns"}` : "",
      "the question and Loft's instructions",
    ].filter(Boolean);
    const lines = [
      `Sent to the model: ${num(s.promptTokens)} tokens (${parts.join(", ")}).`,
      `Answer: ${num(s.answerTokens)} tokens${s.tokensPerSecond ? ` at ${Math.round(s.tokensPerSecond)} tokens per second` : ""}.`,
    ];
    if (s.contextSize) {
      lines.push(`Context window: ${num(s.promptTokens + s.answerTokens)} of ${num(s.contextSize)} tokens used.`);
    }
    if (s.turnsDropped) {
      lines.push(`${s.turnsDropped} older ${s.turnsDropped === 1 ? "turn was" : "turns were"} left out: only the latest few are remembered.`);
    }
    return lines.join("\n");
  }

  // Context meter: how full the model's window was for the latest answer that
  // has stats (a stopped or refused question has none).
  const meter = $derived.by(() => {
    const s = [...turns].reverse().find((t) => t.stats)?.stats;
    if (!s) return null;
    const used = s.promptTokens + s.answerTokens;
    const fraction = s.contextSize ? Math.min(used / s.contextSize, 1) : null;
    return { stats: s, used, fraction };
  });

  function onThreadScroll() {
    if (!threadEl) return;
    stick = threadEl.scrollHeight - threadEl.scrollTop - threadEl.clientHeight < 48;
  }

  // Keep the newest text in view while it streams, and when the tab or panel
  // is shown again (a hidden element loses its scroll position).
  $effect(() => {
    void turns.length;
    void lastTurn?.answer.length;
    void lastTurn?.sources.length;
    void lastTurn?.error;
    void ui.tab;
    void ui.expanded;
    if (stick && threadEl) threadEl.scrollTop = threadEl.scrollHeight;
  });

  // The question box grows with what is typed, up to a few lines.
  $effect(() => {
    void question;
    if (!inputEl) return;
    inputEl.style.height = "auto";
    inputEl.style.height = `${Math.min(inputEl.scrollHeight, 92)}px`;
  });

  // What to show while nothing has been generated yet.
  const waiting = $derived(
    !busy || !lastTurn || lastTurn.answer
      ? ""
      : writing
        ? "Writing the answer…"
        : lastTurn.sources.length
        ? `Reading ${lastTurn.sources.length} ${lastTurn.sources.length === 1 ? "excerpt" : "excerpts"}…`
        : "Searching your files…",
  );

  const examples = [
    "What are these files about?",
    "What dates or deadlines are mentioned?",
    "Who is responsible for what?",
  ];
</script>

<div class="ask">
  <!-- Which conversation this is, and the way to the others. -->
  <div class="chat-bar">
    <button
      class="bar-btn"
      class:on={historyOpen}
      onclick={() => (historyOpen = !historyOpen)}
      aria-label="Conversations"
      aria-expanded={historyOpen}
      title="Conversations: browse, search and resume"
    >
      <Icon name="history" size={14} />
    </button>
    {#if conversation}
      <button class="chat-title" onclick={() => (historyOpen = true)} title="{conversation.title} — open conversations">{conversation.title}</button>
    {:else}
      <span class="chat-title unsaved">{turns.length && !saving ? "Not being saved" : "New conversation"}</span>
    {/if}
    {#if turns.length}
      <button class="new-chat" onclick={newChat} title="Start a fresh conversation. This one stays in the history.">
        <Icon name="plus" size={12} stroke={2.4} />
        New chat
      </button>
    {/if}
  </div>

  <div class="brain-bar">
    <label>Brain
      <select aria-label="Brain" bind:value={brainPrefs.provider} disabled={busy} onchange={() => { stopVoice(); saveBrain(); }}>
        {#each BRAINS as brain}<option value={brain.id}>{brain.name}</option>{/each}
      </select>
    </label>
    <label>Answers
      <select aria-label="Answer scope" value={chatOptions.filesOnly ? "files" : "general"} disabled={busy} onchange={(e) => { stopVoice(); chatOptions.filesOnly = e.currentTarget.value === "files"; saveChatOptions(); }}>
        <option value="files">My files</option><option value="general">Files + general knowledge</option>
      </select>
    </label>
    <button onclick={() => (ui.tab = "settings")} title="Brain connection and model settings">Setup</button>
  </div>
  {#if brainPrefs.provider !== "local"}
    <p class="brain-notice">Cloud · {BRAINS.find((b) => b.id === brainPrefs.provider)?.name} receives your question, recent conversation and relevant file excerpts.</p>
  {/if}

  {#if drop.note}
    <div class="drop-note" class:warn={drop.note.tone === "warn"} role="status">
      <span class="drop-note-text">{drop.note.text}</span>
      <button class="drop-note-x" onclick={() => (drop.note = null)} aria-label="Dismiss">
        <Icon name="x" size={12} stroke={2.4} />
      </button>
    </div>
  {/if}

  <div class="thread scroll" bind:this={threadEl} onscroll={onThreadScroll}>
    {#if turns.length === 0 && !hint}
      <div class="examples">
        <div class="section-label">Try asking</div>
        {#each examples as ex}
          <button class="card" disabled={!ready} onclick={() => submit(ex)}>
            <span class="ex-icon"><Icon name="search" size={13} /></span>
            <span class="ex-text">{ex}</span>
            <span class="ex-go"><Icon name="arrow-right" size={14} /></span>
          </button>
        {/each}
      </div>
    {/if}

    {#each turns as t, i (t.id)}
      {@const last = i === turns.length - 1}
      <section class="turn" class:last>
        <p class="question">{t.question}</p>
        {#if t.brain}<p class="brain-attribution">Answered by {t.brain}</p>{/if}

        {#if t.error}
          <div class="error">{t.error}</div>
        {:else}
          <div class="answer">
            {#if last && waiting}<p class="waiting">{waiting}</p>{/if}
            {#if t.answer}
              <!-- The answer's Markdown, shown as text: renderMarkdown escapes
                   everything the model wrote before it adds a tag. -->
              <div class="md">{@html renderMarkdown(t.answer, last && busy)}</div>
            {:else if !(last && busy)}
              <p class="stopped">{t.status === "interrupted" ? "Loft was closed before an answer was written." : "Stopped before an answer."}</p>
            {/if}
            <!-- Text that is not a finished answer says so. -->
            {#if t.answer && t.status === "stopped"}
              <p class="turn-note">Stopped before it was finished.</p>
            {:else if t.answer && t.status === "interrupted"}
              <p class="turn-note">Loft was closed before this answer was finished.</p>
            {/if}
          </div>
        {/if}
        {#if t.saveNote}<p class="turn-note warn">{t.saveNote}</p>{/if}

        {#if !(last && busy) && ((t.answer && !t.error) || last)}
          <div class="turn-actions">
            {#if t.answer && !t.error}
              <button class="turn-act" onclick={() => copyAnswer(t)} title="Copy this answer" aria-label="Copy this answer">
                <Icon name={copied === t.id ? "check" : "copy"} size={13} />
                <span>{copied === t.id ? "Copied" : "Copy"}</span>
              </button>
            {/if}
            {#if last}
              <button
                class="turn-act"
                onclick={retry}
                disabled={!ready}
                title="Ask this question again. The new answer replaces this one."
                aria-label="Ask this question again"
              >
                <Icon name="refresh" size={13} />
                <span>Retry</span>
              </button>
            {/if}
          </div>
        {/if}

        {#if t.sources.length && chatOptions.showCitations}
          {@const isOpen = sourcesOpen(t, last)}
          <!-- The files behind the answer, in a drawer. Whether it starts open
               is the "Source panel" option; "Show citations" off hides it. -->
          <div class="sources" class:open={isOpen}>
            <div class="meta-row">
            <button
              class="sources-toggle"
              aria-expanded={isOpen}
              title={isOpen ? "Hide sources" : "Show the excerpts this answer was written from"}
              onclick={(e) => toggleSources(t, e)}
            >
              <span class="chev"><Icon name="chevron-up" size={13} stroke={2.3} /></span>
              <span class="count">{t.sources.length} {t.sources.length === 1 ? "source" : "sources"}</span>
              <span class="files">{fileList(t.sources)}</span>
            </button>
            {#if t.stats}<span class="turn-stats" title={statsDetail(t.stats)}>{turnStats(t.stats)}</span>{/if}
            </div>
            {#if isOpen}
              <div class="source-list">
                {#each t.sources as s}
                  {@const tag = fileTag(s.file)}
                  <!-- A citation in a saved conversation is shown as it was. If its
                       file has gone since, it says so and opens nothing. -->
                  <button
                    class="source card"
                    class:gone={s.state === "missing"}
                    disabled={s.state === "missing"}
                    title={s.state === "missing" ? `${s.path}\nThis file is no longer in your indexed folders, so it cannot be opened from here.` : s.path}
                    onclick={() => open(s)}
                  >
                    <span class="tag tone-{tag.tone}">{tag.label}</span>
                    <span class="source-main">
                      <span class="source-head">
                        <span class="source-file">{s.file}{#if s.location}<span class="page">· {s.location}</span>{/if}{#if s.state === "missing"}<span class="file-state">· no longer available</span>{:else if s.state === "changed"}<span class="file-state">· changed since</span>{/if}</span>
                        <span class="score" title="How closely this excerpt matches your question">{Math.round(s.score * 100)}%</span>
                      </span>
                      <span class="snippet">{s.snippet}</span>
                    </span>
                  </button>
                {/each}
              </div>
            {/if}
          </div>
        {:else if t.stats}
          <!-- Answered (or declined) by the model without sources to show. -->
          <div class="meta-row"><span class="turn-stats" title={statsDetail(t.stats)}>{turnStats(t.stats)}</span></div>
        {/if}
      </section>
    {/each}
  </div>

  <div class="composer">
    {#if hint}
      <div class="hint-card card">
        <span>{hint.text}</span>
        {#if hint.tab}
          {@const tab = hint.tab}
          <div class="hint-actions">
            <button onclick={() => (ui.tab = tab)}>Open {tab === "settings" ? "Settings" : "Folders"}</button>
            {#if tab === "folders" && sampleAvailable && !sampleAlreadyAdded}
              <button class="secondary" disabled={sampleBusy} onclick={trySampleDocs}>
                {sampleBusy ? "Adding…" : "Try sample-docs"}
              </button>
            {/if}
          </div>
        {/if}
      </div>
    {/if}
    {#if openError}<div class="error small">{openError}</div>{/if}

    {#if voiceOn}
      <VoiceIndicator
        state={visualState(voice.snapshot.turn, ui.asking)}
        level={voice.snapshot.level}
        starting={voice.snapshot.starting}
        error={voice.snapshot.error}
        visible={ui.expanded && ui.tab === "ask"}
        onstop={stopVoice}
      />
      {#if voice.note}<div class="voice-note" role="status">{voice.note}</div>{/if}
      {#if heard}
        <div class="card heard" role="status">
          <span>Heard: “{heard}”</span>
          <button onclick={() => askByHand(heard)} disabled={busy || !ready}>Ask this</button>
          <button onclick={() => (heard = "")}>Discard</button>
        </div>
      {/if}
    {/if}

    <div class="field" class:busy>
      <textarea
        bind:this={inputEl}
        bind:value={question}
        onkeydown={onKey}
        rows="1"
        placeholder={!ready ? "Getting ready…" : turns.length && chatOptions.remember ? "Ask a follow-up…" : "Ask anything about your files…"}
        disabled={!ready}
      ></textarea>
      <button
        class="options-btn"
        class:open={optionsOpen}
        class:changed={chatOptionsChanged()}
        onclick={() => (optionsOpen = !optionsOpen)}
        aria-label="Chat options"
        aria-expanded={optionsOpen}
        title="Chat &amp; answers options{chatOptionsChanged() ? ' (changed from the defaults)' : ''}"
      >
        <Icon name="sliders" size={15} />
      </button>
      {#if busy}
        <button class="send stop" onclick={cancelAsk} aria-label="Stop" title="Stop">
          <Icon name="stop" size={13} />
        </button>
      {:else}
        <button class="send" onclick={() => askByHand()} disabled={!ready || !question.trim()} aria-label="Ask" title="Ask (Enter)">
          <Icon name="arrow-up" size={16} stroke={2.4} />
        </button>
      {/if}
    </div>

    {#if voiceOn}
      <VoiceControls voice={voice.snapshot} asking={ui.asking} onpress={pressTalk} onrelease={releaseTalk} onstop={stopVoice} />
    {/if}

    {#if turns.length}
      <div class="foot">
        {#if meter}
          <span class="meter" title={statsDetail(meter.stats)}>
            {#if meter.fraction != null}
              <span class="meter-bar" class:high={meter.fraction > 0.8}><i style="width:{Math.max(meter.fraction * 100, 3)}%"></i></span>
              <span class="meter-text">Context {Math.round(meter.fraction * 100)}% · {num(meter.used)} of {num(meter.stats.contextSize ?? 0)} tokens</span>
            {:else}
              <span class="meter-text">Context {num(meter.used)} tokens</span>
            {/if}
            {#if meter.stats.turnsSent}<span class="meter-turns">· {meter.stats.turnsSent} {meter.stats.turnsSent === 1 ? "turn" : "turns"} remembered</span>{/if}
          </span>
        {:else}
          <span>{chatOptions.remember ? "Follow-ups continue this conversation" : "Each question is answered on its own"}</span>
        {/if}
      </div>
    {/if}
  </div>
  {#if optionsOpen}
    <ChatOptions onclose={() => (optionsOpen = false)} />
  {/if}
  {#if historyOpen}
    <History
      activeId={conversation?.id ?? null}
      {busy}
      {saving}
      onopen={(id) => (id === conversation?.id ? (historyOpen = false) : openConversation(id))}
      onnew={newChat}
      onclose={() => (historyOpen = false)}
      onrenamed={(renamed) => {
        if (conversation?.id === renamed.id) conversation = renamed;
      }}
      ondeleted={(id) => {
        if (conversation?.id === id) freshChat();
      }}
    />
  {/if}
</div>

<style>
  .brain-bar { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; font-size: 11.5px; }
  .brain-bar label { display: flex; align-items: center; gap: 6px; }
  .brain-bar select { color: var(--text); background: var(--field-bg); border: 1px solid var(--notch-border); border-radius: 6px; padding: 5px; max-width: 200px; }
  .brain-bar button { margin-left: auto; color: var(--text-dim); }
  .brain-notice { color: var(--text-faint); font-size: 11px; line-height: 1.4; }
  .brain-attribution { color: var(--text-faint); font-size: 10.5px; margin: -4px 0 8px; }
  /* The conversation scrolls; the question box stays at the bottom. */
  .ask {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: 10px;
    height: 100%;
    min-height: 0;
  }
  /* Which conversation this is: history, its name, New chat. */
  .chat-bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 4px;
    min-height: 24px;
    margin: -4px 0 -4px -3px;
  }

  /* Feedback after files are dropped on the window, shown in the chat view. */
  .drop-note {
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 6px 0 2px;
    padding: 8px 10px;
    border-radius: 9px;
    font-size: 12.5px;
    line-height: 1.35;
    color: var(--text);
    background: color-mix(in srgb, var(--accent) 16%, var(--field-bg));
    border: 1px solid color-mix(in srgb, var(--accent) 35%, transparent);
  }
  .voice-note {
    font-size: 11.5px;
    color: var(--text-faint);
  }
  .heard {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 12px;
    font-size: 12.5px;
  }
  .heard span {
    flex: 1;
  }
  .drop-note.warn {
    background: color-mix(in srgb, var(--danger, #e5484d) 14%, var(--field-bg));
    border-color: color-mix(in srgb, var(--danger, #e5484d) 40%, transparent);
  }
  .drop-note-text {
    flex: 1 1 auto;
    min-width: 0;
  }
  .drop-note-x {
    flex: none;
    display: grid;
    place-items: center;
    width: 20px;
    height: 20px;
    border-radius: 6px;
    color: var(--text-dim);
  }
  .drop-note-x:hover {
    color: var(--text);
    background: var(--field-bg-hover);
  }
  .bar-btn {
    flex: none;
    display: grid;
    place-items: center;
    width: 24px;
    height: 24px;
    border-radius: 7px;
    color: var(--text-dim);
    transition:
      background 0.13s ease,
      color 0.13s ease;
  }
  .bar-btn:hover,
  .bar-btn.on {
    color: var(--text);
    background: var(--field-bg-hover);
  }
  .chat-title {
    flex: 0 1 auto;
    min-width: 0;
    padding: 3px 6px;
    border-radius: 7px;
    font-size: 12px;
    font-weight: 600;
    color: var(--text-dim);
    text-align: left;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  button.chat-title:hover {
    color: var(--text);
    background: var(--field-bg-hover);
  }
  .chat-title.unsaved {
    font-weight: 500;
    color: var(--text-faint);
  }
  .chat-bar .new-chat {
    margin-left: auto;
  }
  .turn-note {
    font-size: 11.5px;
    font-style: italic;
    color: var(--text-faint);
  }
  .turn-note.warn {
    font-style: normal;
    color: var(--warn);
  }
  .source.gone {
    opacity: 0.6;
    cursor: default;
  }
  .file-state {
    margin-left: 5px;
    font-weight: 500;
    color: var(--warn);
  }
  .thread {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 18px;
    /* The scrollbar sits in the panel's margin, so cards line up with the question box. */
    margin-right: -8px;
    padding: 2px 0;
    scrollbar-gutter: stable;
  }
  .turn {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .question {
    align-self: flex-end;
    max-width: 86%;
    padding: 8px 12px;
    border-radius: 14px 14px 4px 14px;
    background: var(--field-bg-hover);
    font-size: 13.5px;
    line-height: 1.45;
    color: var(--text);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    user-select: text;
  }
  .composer {
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  .foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 0 3px 0 4px;
    font-size: 11px;
    color: var(--text-faint);
  }
  /* Context meter: how full the model's window was for the latest answer */
  .meter {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    cursor: default;
    font-variant-numeric: tabular-nums;
  }
  .meter-bar {
    flex: none;
    width: 44px;
    height: 4px;
    border-radius: 3px;
    background: var(--field-bg-hover);
    overflow: hidden;
  }
  .meter-bar i {
    display: block;
    height: 100%;
    border-radius: 3px;
    background: var(--accent);
    transition: width 0.3s var(--ease);
  }
  .meter-bar.high i {
    background: var(--warn);
  }
  .meter-text,
  .meter-turns {
    white-space: nowrap;
  }
  .meter-turns {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .new-chat {
    flex: none;
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--text-dim);
    padding: 3px 8px;
    border-radius: 7px;
    transition:
      background 0.13s ease,
      color 0.13s ease;
  }
  .new-chat:hover {
    color: var(--text);
    background: var(--field-bg-hover);
  }

  /* Question box */
  .field {
    position: relative;
    border-radius: 16px;
    background: var(--field-bg);
    border: 1px solid var(--notch-border);
    transition:
      border-color 0.18s ease,
      box-shadow 0.18s ease,
      background 0.18s ease;
  }
  .field:focus-within {
    background: var(--field-bg-focus);
    border-color: color-mix(in srgb, var(--accent) 65%, transparent);
    box-shadow: 0 0 0 3px color-mix(in srgb, var(--accent) 18%, transparent);
  }
  textarea {
    display: block;
    width: 100%;
    resize: none;
    border: none;
    background: none;
    padding: 12px 86px 12px 15px;
    font-size: 14px;
    line-height: 1.45;
    user-select: text;
    scrollbar-width: none;
  }
  textarea:focus-visible {
    outline: none; /* the field shows the focus ring */
  }
  /* Opens the "Chat & Answers" options */
  .options-btn {
    position: absolute;
    right: 45px;
    bottom: 6px;
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    border-radius: 50%;
    color: var(--text-faint);
    transition:
      background 0.14s ease,
      color 0.14s ease;
  }
  .options-btn:hover,
  .options-btn.open {
    background: var(--field-bg-hover);
    color: var(--text);
  }
  .options-btn.changed {
    color: var(--accent); /* something other than the defaults is in effect */
  }

  .send {
    position: absolute;
    right: 7px;
    bottom: 6px;
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    border-radius: 50%;
    background: var(--accent-grad);
    color: white;
    box-shadow: 0 2px 10px color-mix(in srgb, var(--accent) 45%, transparent);
    transition:
      opacity 0.15s ease,
      transform 0.12s ease,
      box-shadow 0.15s ease;
  }
  .send:disabled {
    background: var(--field-bg-hover);
    color: var(--text-faint);
    box-shadow: none;
    cursor: default;
  }
  .send:not(:disabled):hover {
    transform: scale(1.06);
  }
  .send:not(:disabled):active {
    transform: scale(0.94);
  }
  .send.stop {
    background: var(--stop-bg);
    color: var(--stop-fg);
    box-shadow: none;
  }

  /* Guidance */
  .hint-card {
    display: flex;
    align-items: center;
    gap: 10px;
    font-size: 13px;
    line-height: 1.45;
    color: var(--text-dim);
    padding: 11px 12px 11px 14px;
  }
  .hint-card span {
    flex: 1;
  }
  .hint-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    flex: none;
  }
  .hint-card button {
    flex: none;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text);
    background: var(--field-bg-hover);
    border-radius: 9px;
    padding: 6px 11px;
    transition: background 0.13s ease;
  }
  .hint-card button:hover {
    background: var(--raised-hover);
  }
  .hint-card button.secondary {
    color: var(--text-dim);
    background: transparent;
  }
  .hint-card button.secondary:hover {
    color: var(--text);
    background: var(--field-bg-hover);
  }
  .hint-card button:disabled {
    opacity: 0.55;
  }

  /* Example questions */
  .examples {
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  .examples .section-label {
    margin: 2px 0 1px 2px;
  }
  .examples button {
    display: flex;
    align-items: center;
    gap: 10px;
    text-align: left;
    font-size: 13px;
    color: var(--text-dim);
    padding: 10px 12px;
    border-radius: 12px;
    transition:
      background 0.14s ease,
      color 0.14s ease,
      border-color 0.14s ease;
  }
  .examples button:hover:not(:disabled) {
    color: var(--text);
    background: var(--field-bg-hover);
    border-color: var(--border-strong);
  }
  .examples button:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .ex-icon {
    color: var(--accent);
    display: grid;
  }
  .ex-text {
    flex: 1;
  }
  .ex-go {
    display: grid;
    color: var(--text-faint);
    opacity: 0;
    transform: translateX(-4px);
    transition:
      opacity 0.14s ease,
      transform 0.14s ease;
  }
  .examples button:hover:not(:disabled) .ex-go {
    opacity: 1;
    transform: none;
  }

  /* Answer */
  .answer p {
    font-size: 14px;
    line-height: 1.6;
    color: var(--text);
    white-space: pre-wrap;
    user-select: text;
    padding: 0 2px;
  }
  /* A rendered answer. Its elements come from renderMarkdown, not from this
     component, hence :global. */
  .md {
    display: flex;
    flex-direction: column;
    gap: 9px;
    min-width: 0;
    padding: 0 2px;
    font-size: 14px;
    line-height: 1.6;
    color: var(--text);
    overflow-wrap: anywhere;
    user-select: text;
  }
  .md :global(*) {
    user-select: text;
  }
  .md :global(p) {
    white-space: normal;
    padding: 0;
  }
  .md :global(h1),
  .md :global(h2),
  .md :global(h3),
  .md :global(h4),
  .md :global(h5),
  .md :global(h6) {
    margin-top: 4px;
    font-size: 14.5px;
    font-weight: 650;
    line-height: 1.4;
  }
  .md :global(h1) {
    font-size: 16.5px;
  }
  .md :global(h2) {
    font-size: 15.5px;
  }
  .md :global(strong) {
    font-weight: 650;
  }
  .md :global(ul),
  .md :global(ol) {
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding-left: 22px;
  }
  .md :global(li > ul),
  .md :global(li > ol) {
    margin-top: 3px;
  }
  .md :global(li::marker) {
    color: var(--text-faint);
  }
  .md :global(code) {
    padding: 1px 5px;
    border-radius: 5px;
    background: var(--field-bg-hover);
    font-family: ui-monospace, "Cascadia Code", "SF Mono", Menlo, Consolas, monospace;
    font-size: 12.5px;
  }
  .md :global(pre) {
    position: relative;
    padding: 10px 12px;
    border-radius: 10px;
    border: 1px solid var(--notch-border);
    background: var(--field-bg);
    overflow-x: auto;
  }
  .md :global(pre code) {
    padding: 0;
    background: none;
    line-height: 1.5;
    white-space: pre;
    overflow-wrap: normal;
  }
  .md :global(.md-lang) {
    display: block;
    margin-bottom: 4px;
    font-size: 10.5px;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    color: var(--text-faint);
    user-select: none;
  }
  .md :global(blockquote) {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-left: 11px;
    border-left: 2px solid var(--border-strong);
    color: var(--text-dim);
  }
  .md :global(hr) {
    border: 0;
    border-top: 1px solid var(--notch-border);
  }
  .md :global(.md-table) {
    overflow-x: auto;
  }
  .md :global(table) {
    border-collapse: collapse;
    font-size: 13px;
    line-height: 1.45;
  }
  .md :global(th),
  .md :global(td) {
    padding: 4px 10px;
    border-bottom: 1px solid var(--notch-border);
    text-align: left;
    vertical-align: top;
  }
  .md :global(th) {
    font-weight: 650;
    border-bottom-color: var(--border-strong);
  }
  .md :global(.md-link) {
    text-decoration: underline;
    text-decoration-color: var(--text-faint);
    text-underline-offset: 2px;
    cursor: help;
  }
  .turn:not(.last) .md {
    color: var(--text-dim);
  }
  .md :global(.caret) {
    display: inline-block;
    width: 7px;
    height: 15px;
    margin-left: 3px;
    background: var(--accent);
    border-radius: 2px;
    transform: translateY(2px);
    animation: blink 1s steps(2) infinite;
  }

  /* Under an answer: copy it, ask again. Quiet until wanted. */
  .turn-actions {
    display: flex;
    gap: 2px;
    margin: -2px 0 0 -4px;
  }
  .turn-act {
    display: flex;
    align-items: center;
    gap: 5px;
    padding: 3px 7px;
    border-radius: 7px;
    font-size: 11.5px;
    color: var(--text-faint);
    transition:
      background 0.14s ease,
      color 0.14s ease;
  }
  .turn-act:hover:not(:disabled) {
    color: var(--text);
    background: var(--field-bg-hover);
  }
  .turn-act:disabled {
    opacity: 0.5;
  }
  .answer .waiting {
    width: fit-content;
    color: transparent;
    background: linear-gradient(90deg, var(--text-faint) 35%, var(--text) 50%, var(--text-faint) 65%) 100% 0 / 250% 100%;
    -webkit-background-clip: text;
    background-clip: text;
    animation: shimmer 1.5s linear infinite;
  }
  .answer .stopped {
    font-size: 13px;
    color: var(--text-faint);
  }
  /* Earlier turns step back a little so the latest answer leads. */
  .turn:not(.last) .answer p {
    color: var(--text-dim);
  }
  @keyframes shimmer {
    to { background-position: -50% 0; }
  }
  @keyframes blink {
    50% { opacity: 0; }
  }
  .error {
    font-size: 13px;
    line-height: 1.5;
    color: var(--bad);
    padding: 0 2px;
  }
  .error.small {
    font-size: 11.5px;
  }

  /* Sources: a drawer under the answer, closed until asked for */
  .sources {
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-width: 0;
  }
  .meta-row {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }
  .turn-stats {
    flex: none;
    margin-left: auto;
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: var(--text-faint);
    cursor: default;
  }
  .sources-toggle {
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 6px;
    max-width: 100%;
    padding: 4px 10px 4px 6px;
    border-radius: 9px;
    border: 1px solid var(--notch-border);
    font-size: 12px;
    color: var(--text-dim);
    transition:
      background 0.14s ease,
      color 0.14s ease,
      border-color 0.14s ease;
  }
  .sources-toggle:hover,
  .sources.open .sources-toggle {
    color: var(--text);
    background: var(--field-bg-hover);
  }
  .sources-toggle .chev {
    display: grid;
    color: var(--text-faint);
    transform: rotate(90deg); /* closed: points right */
    transition: transform 0.18s var(--ease);
  }
  .sources.open .chev {
    transform: rotate(180deg); /* open: points down */
  }
  .sources-toggle .count {
    flex: none;
    font-weight: 600;
  }
  .sources-toggle .files {
    min-width: 0;
    color: var(--text-faint);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .source-list {
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  .source {
    display: flex;
    align-items: flex-start;
    gap: 11px;
    width: 100%;
    text-align: left;
    padding: 10px 12px;
    border-radius: 12px;
    transition:
      background 0.14s ease,
      border-color 0.14s ease;
    animation: rise 0.25s var(--ease) backwards;
  }
  .source:nth-of-type(2) { animation-delay: 0.04s; }
  .source:nth-of-type(3) { animation-delay: 0.08s; }
  .source:nth-of-type(4) { animation-delay: 0.12s; }
  @keyframes rise {
    from { opacity: 0; transform: translateY(5px); }
  }
  .source:hover {
    background: var(--field-bg-hover);
    border-color: var(--border-strong);
  }
  .tag {
    flex: none;
    min-width: 36px;
    margin-top: 1px;
    padding: 4px 0;
    border-radius: 7px;
    font-size: 9.5px;
    font-weight: 700;
    letter-spacing: 0.4px;
    text-align: center;
    color: var(--tone);
    background: color-mix(in srgb, var(--tone) 16%, transparent);
  }
  .tone-red { --tone: var(--tone-red); }
  .tone-blue { --tone: var(--tone-blue); }
  .tone-green { --tone: var(--tone-green); }
  .tone-orange { --tone: var(--tone-orange); }
  .tone-violet { --tone: var(--tone-violet); }
  .tone-grey { --tone: var(--tone-grey); }
  .source-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .source-head {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 8px;
  }
  .source-file {
    font-size: 13px;
    font-weight: 600;
    color: var(--text);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .page {
    margin-left: 6px;
    color: var(--text-faint);
    font-weight: 400;
  }
  .score {
    flex: none;
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: var(--text-faint);
  }
  .snippet {
    font-size: 12.5px;
    line-height: 1.45;
    color: var(--text-dim);
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
</style>
