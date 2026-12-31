import { isTauri } from "./api";
import { parseBrainPrefs, type BrainChoice, type BrainProvider, type BrainStatus } from "./brains";

function load() {
  try { return parseBrainPrefs(localStorage.getItem("loft.brains")); }
  catch { return parseBrainPrefs(null); }
}
export const brainPrefs = $state(load());
export const brainConnections = $state({ statuses: {} as Partial<Record<BrainProvider, BrainStatus>>, checking: false, error: "" });
export function brainChoice(): BrainChoice {
  return { provider: brainPrefs.provider, model: brainPrefs.models[brainPrefs.provider] };
}
export function saveBrain() {
  try { localStorage.setItem("loft.brains", JSON.stringify(brainPrefs)); } catch { /* applies for this session */ }
}
const pending = new Set<BrainProvider>();
export async function refreshBrains(provider: BrainProvider = brainPrefs.provider) {
  if (pending.has(provider)) return;
  pending.add(provider);
  brainConnections.checking = true;
  brainConnections.error = "";
  try {
    if (!isTauri()) {
      brainConnections.statuses[provider] = { provider, installed: provider === "local", authenticated: provider === "local", message: provider === "local" ? "Local preview" : "Open the desktop app to check this connection." };
      return;
    }
    const { invoke } = await import("@tauri-apps/api/core");
    try { brainConnections.statuses[provider] = await invoke<BrainStatus>("brain_status", { provider }); }
    catch { brainConnections.statuses[provider] = { provider, installed: false, authenticated: null, message: "Connection check failed. Refresh to try again." }; }
  } catch (e) { brainConnections.error = String(e); }
  finally { pending.delete(provider); brainConnections.checking = pending.size > 0; }
}
