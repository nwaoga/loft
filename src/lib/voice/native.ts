// The real speech provider: the Rust voice commands (src-tauri/src/voice).
// Raw audio stays there. With Voice off, nothing here reaches the native side,
// so no speech process starts and no microphone is opened.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { isTauri } from "../api";
import type { LevelEvent, ProviderStatus, VoiceAdapter } from "./types";

/** The speech files the app can download. */
export interface SpeechAssets {
  installed: boolean;
  installing: boolean;
  downloadBytes: number;
}

/** Capture stopped by itself: the 30 second limit, or the device went away. */
export interface CaptureEnded {
  turnId: string;
  why: "limit" | "lost";
}

export interface NativeAdapter extends VoiceAdapter {
  onCaptureEnded(listener: (event: CaptureEnded) => void): () => void;
}

/** `listen` answers later; this unsubscribes whenever it does. */
function subscribe<T>(event: string, listener: (payload: T) => void): () => void {
  if (!isTauri()) return () => {};
  const unlisten = listen<T>(event, (e) => listener(e.payload));
  return () => void unlisten.then((stop) => stop());
}

export function createNativeAdapter(enabled: () => boolean): NativeAdapter {
  return {
    async status(): Promise<ProviderStatus> {
      if (!enabled()) return { readiness: "off" };
      if (!isTauri()) return { readiness: "unavailable", reason: "Voice needs the Loft app, not a browser." };
      return invoke<ProviderStatus>("voice_status");
    },
    startCapture: (turnId) => invoke("voice_start_capture", { turnId }),
    finishCapture: (turnId) => invoke<string>("voice_finish_capture", { turnId }),
    speak: (turnId, plainText) => invoke("voice_speak", { turnId, text: plainText }),
    cancel: (turnId) => (isTauri() ? invoke("voice_cancel", { turnId }) : Promise.resolve()),
    onLevel: (listener) => subscribe<LevelEvent>("voice:level", listener),
    onCaptureEnded: (listener) => subscribe<CaptureEnded>("voice:ended", listener),
  };
}

export const onSpeechSuspend = (listener: () => void) => subscribe<null>("voice:suspended", listener);
export const speechAssets = () => invoke<SpeechAssets>("voice_assets");
export const installSpeechAssets = () => invoke<void>("voice_install");
export const cancelSpeechInstall = () => invoke<void>("voice_cancel_install");
export const onSpeechInstall = (listener: (received: number, total: number) => void) =>
  subscribe<[number, number]>("voice:install", ([received, total]) => listener(received, total));
