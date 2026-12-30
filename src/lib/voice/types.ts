// Contracts for Loft Presence voice. Types only: nothing here runs.

import type { MessageStatus } from "../types";

/** Whether voice can be used at all. Separate from what a turn is doing. */
export type Readiness = "off" | "missing-assets" | "ready" | "unavailable";

export interface ProviderStatus {
  readiness: Readiness;
  /** Why it is not ready, in words a user can act on. */
  reason?: string;
}

export type TurnState = "idle" | "listening" | "transcribing" | "thinking" | "speaking" | "error";

/** Microphone or playback loudness. No audio leaves the native side. */
export interface LevelEvent {
  turnId: string;
  /** 0..1 */
  amplitude: number;
}

/**
 * A speech provider. Raw audio stays inside it (in Rust for the real one).
 * Failures reject with a short message, like the other Tauri commands.
 */
export interface VoiceAdapter {
  status(): Promise<ProviderStatus>;
  /** Ask for permission if needed; resolves once the microphone is capturing. */
  startCapture(turnId: string): Promise<void>;
  /** Close the microphone, then recognise. Resolves with "" for silence. */
  finishCapture(turnId: string): Promise<string>;
  /** Resolves when playback completes or is cancelled. */
  speak(turnId: string, plainText: string): Promise<void>;
  /** Release whatever the turn holds and flush queued audio. Idempotent, and
   *  safe for a turn that has already ended. */
  cancel(turnId: string): Promise<void>;
  /** Level events, at about 20 Hz at most. Returns how to unsubscribe. */
  onLevel?(listener: (event: LevelEvent) => void): () => void;
}

/** How the Ask request made for one voice turn ended. */
export interface AskOutcome {
  status: MessageStatus;
  /** The answer as the model wrote it (Markdown). */
  answer: string;
}

/** The existing Ask flow, as much of it as a voice turn needs. */
export interface AskPort {
  /** A request (typed or spoken) is being answered. */
  busy(): boolean;
  /** Changes whenever the conversation on screen is replaced. */
  session(): number;
  /**
   * Route a transcript through `submit`. Resolves when that request has
   * ended, or with null if it was not sent (for instance, held for review
   * because a typed draft is in the box).
   */
  submit(text: string): Promise<AskOutcome | null>;
  /** `cancelAsk`. Only called while this port's `submit` is pending. */
  cancel(): Promise<void>;
}

export interface VoiceError {
  /** What went wrong, briefly. */
  reason: string;
  /** What the user can do about it. */
  recovery: string;
}

export interface VoiceSnapshot {
  readiness: Readiness;
  readinessReason: string;
  turn: TurnState;
  /** The turn in progress, or the one that failed. */
  turnId: string | null;
  /** The button is down but the microphone is not capturing yet. */
  starting: boolean;
  /** 0..1, while listening or speaking. */
  level: number;
  error: VoiceError | null;
}
