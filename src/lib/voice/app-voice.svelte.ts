// The app's one voice controller, joined to the real Ask flow. Ask.svelte
// plugs its `submit` in; App and Settings read the state from here.

import { cancelAsk } from "../api";
import { ui } from "../state.svelte";
import { createVoiceController } from "./controller";
import { createNativeAdapter, onSpeechSuspend } from "./native";
import { voicePrefs } from "./prefs.svelte";
import { speechText } from "./speech-text";
import type { AskPort } from "./types";

type AskFlow = Pick<AskPort, "session" | "submit">;
let flow: AskFlow | null = null;

const adapter = createNativeAdapter(() => voicePrefs.enabled);
export const voice = $state({
  /** A short line about the last capture, such as the 30 second cutoff. */
  note: "",
  previewing: false,
  snapshot: null as unknown as ReturnType<typeof controller.snapshot>,
});

const controller = createVoiceController({
  adapter,
  ask: {
    busy: () => ui.asking,
    session: () => flow?.session() ?? 0,
    submit: async (text) => (flow ? flow.submit(text) : null),
    cancel: cancelAsk,
  },
  spokenReplies: () => voicePrefs.spokenReplies,
  speechText: (answer) => speechText(answer, voicePrefs.style),
  onChange: (next) => (voice.snapshot = next),
});
voice.snapshot = controller.snapshot();

adapter.onCaptureEnded(({ turnId, why }) => {
  if (turnId !== voice.snapshot.turnId) return;
  if (why === "limit") voice.note = "Recording stopped at the 30 second limit.";
  // Recognises what was heard; for a lost device it fails with the reason.
  controller.release();
});

export function connectAsk(ask: AskFlow) {
  flow = ask;
}

let preview: string | null = null;
function stopPreview() {
  if (!preview) return;
  adapter.cancel(preview).catch(() => {});
  preview = null;
  voice.previewing = false;
}

/** Speak a sample sentence, from Settings. */
export async function previewVoice() {
  if (!voicePrefs.enabled || voice.snapshot.turn !== "idle") return;
  stopPreview();
  const id = crypto.randomUUID();
  preview = id;
  voice.previewing = true;
  voice.note = "";
  try {
    await adapter.speak(id, "This is how Loft reads answers aloud.");
  } catch (e) {
    if (preview === id) voice.note = String(e);
  }
  if (preview === id) stopPreview();
}

export function pressTalk() {
  voice.note = "";
  stopPreview(); // no listening while speaking
  return controller.press();
}

export const releaseTalk = () => controller.release();

/** Stop, Escape, dismissal, a new or another conversation, a typed question. */
export function stopVoice() {
  stopPreview();
  controller.stop();
}

export function refreshVoice() {
  if (!voicePrefs.enabled) stopPreview();
  return controller.refresh();
}

// The computer is going to sleep: the native side has let go already.
onSpeechSuspend(stopVoice);
