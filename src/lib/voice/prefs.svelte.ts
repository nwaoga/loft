// Voice preferences, remembered in the webview's local storage like the theme.
// Preferences only: nothing said or heard is kept here.

export type ResponseStyle = "standard" | "brief";

export interface VoicePrefs {
  /** Off until the user turns it on. */
  enabled: boolean;
  spokenReplies: boolean;
  /** How answers are read aloud. The written answer is the same either way. */
  style: ResponseStyle;
}

const KEY = "loft.voice";

function stored(): VoicePrefs {
  let saved: Partial<VoicePrefs> = {};
  try {
    saved = JSON.parse(localStorage.getItem(KEY) ?? "{}") ?? {};
  } catch {
    /* unreadable or unavailable: use the defaults */
  }
  return {
    enabled: saved.enabled === true,
    spokenReplies: saved.spokenReplies !== false,
    style: saved.style === "brief" ? "brief" : "standard",
  };
}

export const voicePrefs = $state<VoicePrefs>(stored());

export function setVoicePrefs(patch: Partial<VoicePrefs>) {
  Object.assign(voicePrefs, patch);
  try {
    localStorage.setItem(KEY, JSON.stringify(voicePrefs));
  } catch {
    /* not remembered, but still applied for this run */
  }
}
