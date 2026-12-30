// The voice turn: one at a time, driven by presses and by what the provider
// and the Ask flow report back. No timers and no polling. Plain TypeScript, so
// that a component mirrors it into its own state through `onChange`.

import type { AskOutcome, AskPort, TurnState, VoiceAdapter, VoiceError, VoiceSnapshot } from "./types";

export interface VoiceControllerOptions {
  adapter: VoiceAdapter;
  ask: AskPort;
  /** The "spoken replies" setting, read when an answer finishes. */
  spokenReplies: () => boolean;
  /** The prose to read from a Markdown answer; "" if there is none. */
  speechText: (answer: string) => string;
  onChange?: (snapshot: VoiceSnapshot) => void;
  newTurnId?: () => string;
}

export interface VoiceController {
  snapshot(): VoiceSnapshot;
  /** Read the provider's readiness. Call it when something may have changed. */
  refresh(): Promise<void>;
  /** The talk button went down. Ends playback first if an answer is being read. */
  press(): Promise<void>;
  /** The talk button came up (or lost the pointer or focus). */
  release(): Promise<void>;
  /** Stop, Escape, dismissal or a new conversation. Idempotent. */
  stop(): void;
  /** `stop`, and no more notifications. */
  dispose(): void;
}

/** What the indicator shows: the voice turn, else whether Ask is busy. */
export function visualState(turn: TurnState, asking: boolean): TurnState {
  return turn === "idle" && asking ? "thinking" : turn;
}

const RECOVERY = {
  capture: "Check the microphone and its permission, then hold to talk again. Typing still works.",
  recognise: "Hold to talk again, or type your question.",
  answer: "Use Retry in the panel, or type your question.",
  speak: "The written answer is in the panel. Check the speaker or the installed voice.",
};

export function createVoiceController(options: VoiceControllerOptions): VoiceController {
  const { adapter, ask } = options;
  const newTurnId = options.newTurnId ?? (() => crypto.randomUUID());

  let state: VoiceSnapshot = {
    readiness: "off",
    readinessReason: "",
    turn: "idle",
    turnId: null,
    starting: false,
    level: 0,
    error: null,
  };
  /** Bumped to invalidate a turn: whatever it is still waiting for is ignored. */
  let epoch = 0;
  let statusRead = 0;
  /** The conversation the turn was started in. */
  let session = 0;
  /** Every cancellation so far: a new capture waits for them. */
  let released: Promise<unknown> = Promise.resolve();
  let disposed = false;

  function set(patch: Partial<VoiceSnapshot>) {
    state = { ...state, ...patch };
    if (!disposed) options.onChange?.({ ...state });
  }

  const unlisten = adapter.onLevel?.(({ turnId, amplitude }) => {
    if (turnId !== state.turnId || (state.turn !== "listening" && state.turn !== "speaking")) return;
    set({ level: Math.min(1, Math.max(0, amplitude || 0)) });
  });

  function cancelAdapter(turnId: string) {
    // A failed cancel has nothing further to try, and must not block the next turn.
    const done = adapter.cancel(turnId).catch(() => {});
    released = Promise.all([released, done]);
  }

  function toIdle() {
    set({ turn: "idle", turnId: null, starting: false, level: 0, error: null });
  }

  /** Release the devices and say why. The turn ID stays for reference. */
  function fail(turnId: string, reason: unknown, recovery: string) {
    epoch++;
    cancelAdapter(turnId);
    const error: VoiceError = { reason: reason instanceof Error ? reason.message : String(reason), recovery };
    set({ turn: "error", turnId, starting: false, level: 0, error });
  }

  /** End the voice turn. A written answer on its way is left to finish. */
  function abandon() {
    epoch++;
    const { turnId, turn, starting } = state;
    if (turnId && (starting || turn === "listening" || turn === "transcribing" || turn === "speaking")) {
      cancelAdapter(turnId);
    }
    toIdle();
  }

  function stop() {
    const answering = state.turn === "thinking";
    abandon();
    // Only this turn's request: in any other state there is none of ours.
    if (answering) ask.cancel().catch(() => {});
  }

  async function refresh() {
    const mine = ++statusRead;
    let status;
    try {
      status = await adapter.status();
    } catch (e) {
      status = { readiness: "unavailable" as const, reason: String(e) };
    }
    if (mine !== statusRead) return;
    // Voice off or the provider gone: let go of microphone and speaker.
    if (status.readiness !== "ready" && (state.starting || state.turn !== "idle")) abandon();
    set({ readiness: status.readiness, readinessReason: status.reason ?? "" });
  }

  async function press() {
    if (disposed || state.readiness !== "ready") return;
    // No listening while speaking: playback ends first.
    if (state.turn === "speaking") abandon();
    if (ask.busy() || state.starting || (state.turn !== "idle" && state.turn !== "error")) return;

    const mine = ++epoch;
    const turnId = newTurnId();
    session = ask.session();
    set({ turn: "idle", turnId, starting: true, level: 0, error: null });
    await released;
    if (mine !== epoch) return;
    try {
      await adapter.startCapture(turnId);
    } catch (e) {
      if (mine === epoch) fail(turnId, e, RECOVERY.capture);
      return;
    }
    // Permission can arrive after the button came up or the turn was stopped:
    // let go of the microphone it just opened.
    if (mine !== epoch) return cancelAdapter(turnId);
    set({ turn: "listening", starting: false });
  }

  async function release() {
    if (state.starting) return abandon();
    const { turnId } = state;
    if (state.turn !== "listening" || !turnId) return; // a second release does nothing
    const mine = epoch;
    set({ turn: "transcribing", level: 0 });

    let text: string;
    try {
      text = (await adapter.finishCapture(turnId)).trim();
    } catch (e) {
      if (mine === epoch) fail(turnId, e, RECOVERY.recognise);
      return;
    }
    if (mine !== epoch) return;
    if (!text || ask.session() !== session) return toIdle();
    if (ask.busy()) return fail(turnId, "Loft is still answering another question.", RECOVERY.recognise);

    set({ turn: "thinking" });
    if (mine !== epoch) return; // stopped by a listener of that change
    let outcome: AskOutcome | null;
    try {
      outcome = await ask.submit(text);
    } catch (e) {
      if (mine === epoch) fail(turnId, e, RECOVERY.answer);
      return;
    }
    if (mine !== epoch) return;
    if (!outcome || ask.session() !== session) return toIdle();
    if (outcome.status === "failed") return fail(turnId, "The answer could not be written.", RECOVERY.answer);
    // Stopped or partial answers are never read out.
    if (outcome.status !== "complete" || !options.spokenReplies()) return toIdle();

    try {
      const prose = options.speechText(outcome.answer).trim();
      if (!prose) return toIdle();
      set({ turn: "speaking" });
      if (mine !== epoch) return;
      await adapter.speak(turnId, prose);
    } catch (e) {
      if (mine === epoch) fail(turnId, e, RECOVERY.speak);
      return;
    }
    if (mine !== epoch) return;
    cancelAdapter(turnId); // dispose of playback
    toIdle();
  }

  return {
    snapshot: () => ({ ...state }),
    refresh,
    press,
    release,
    stop,
    dispose() {
      stop();
      disposed = true;
      statusRead++;
      unlisten?.();
    },
  };
}
