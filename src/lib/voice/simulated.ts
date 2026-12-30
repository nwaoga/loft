// A pretend speech provider for tests and the development demo. It touches no
// device and makes no sound. Do not import it from a release code path: load it
// only behind `import.meta.env.DEV`.

import type { LevelEvent, ProviderStatus, Readiness, VoiceAdapter } from "./types";

export type SimulatedStep = "start" | "finish" | "speak";

export interface SimulatedOptions {
  readiness?: Readiness;
  reason?: string;
  transcript?: string;
  /** How long each step takes: a timer for the demo, a gate for a test. */
  wait?: (step: SimulatedStep) => Promise<void>;
}

export interface SimulatedAdapter extends VoiceAdapter {
  /** What was asked of it, in order, as "operation turnId". */
  readonly calls: string[];
  /** Turns whose pretend microphone or speaker is open. */
  readonly capturing: ReadonlySet<string>;
  readonly playing: ReadonlySet<string>;
  /** Change what `status`, the transcript and failures report from now on. */
  setStatus(status: ProviderStatus): void;
  setTranscript(text: string): void;
  /** Make the next run of a step reject with this message. */
  failNext(step: SimulatedStep, message: string): void;
  emitLevel(turnId: string, amplitude: number): void;
}

export function createSimulatedAdapter(options: SimulatedOptions = {}): SimulatedAdapter {
  let status: ProviderStatus = { readiness: options.readiness ?? "ready", reason: options.reason };
  let transcript = options.transcript ?? "What if the till is offline?";
  const wait = options.wait ?? (() => Promise.resolve());
  const calls: string[] = [];
  const capturing = new Set<string>();
  const playing = new Set<string>();
  const listeners = new Set<(event: LevelEvent) => void>();
  const failures = new Map<SimulatedStep, string>();
  const stopPlayback = new Map<string, () => void>();

  async function run(step: SimulatedStep) {
    await wait(step);
    const message = failures.get(step);
    failures.delete(step);
    if (message !== undefined) throw message;
  }

  return {
    calls,
    capturing,
    playing,
    setStatus: (next) => (status = next),
    setTranscript: (text) => (transcript = text),
    failNext: (step, message) => void failures.set(step, message),
    emitLevel: (turnId, amplitude) => listeners.forEach((listen) => listen({ turnId, amplitude })),
    onLevel(listener) {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    async status() {
      return { ...status };
    },
    async startCapture(turnId) {
      calls.push(`startCapture ${turnId}`);
      // Permission may be granted after a cancel: the microphone then opens
      // anyway, and whoever asked has to close it.
      await run("start");
      capturing.add(turnId);
    },
    async finishCapture(turnId) {
      calls.push(`finishCapture ${turnId}`);
      capturing.delete(turnId);
      await run("finish");
      return transcript;
    },
    async speak(turnId, plainText) {
      calls.push(`speak ${turnId} ${plainText}`);
      playing.add(turnId);
      const cancelled = new Promise<void>((done) => stopPlayback.set(turnId, done));
      try {
        await Promise.race([run("speak"), cancelled]);
      } finally {
        playing.delete(turnId);
        stopPlayback.delete(turnId);
      }
    },
    async cancel(turnId) {
      calls.push(`cancel ${turnId}`);
      capturing.delete(turnId);
      playing.delete(turnId);
      stopPlayback.get(turnId)?.();
    },
  };
}
