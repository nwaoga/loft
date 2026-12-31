export const BRAINS = [
  { id: "local", name: "Local", login: "", install: "Download and select a chat model in Loft Settings." },
  { id: "codex", name: "Codex", login: "codex login", install: "npm install -g @openai/codex" },
  { id: "claude", name: "Claude", login: "claude auth login", install: "Install Claude Code from code.claude.com/docs/en/setup" },
  { id: "grok", name: "Grok", login: "grok login", install: "Install Grok Build from grok.com/product/build" },
] as const;
export type BrainProvider = typeof BRAINS[number]["id"];
export interface BrainChoice { provider: BrainProvider; model: string }
export interface BrainStatus { provider: BrainProvider; installed: boolean; authenticated: boolean | null; message: string }
export interface BrainPrefs { provider: BrainProvider; models: Record<BrainProvider, string> }
export function parseBrainPrefs(raw: string | null): BrainPrefs {
  let data: Partial<BrainPrefs> = {};
  try { data = JSON.parse(raw ?? "{}") ?? {}; } catch { /* defaults */ }
  const provider = BRAINS.some((p) => p.id === data.provider) ? data.provider! : "local";
  const models = Object.fromEntries(BRAINS.map(({ id }) => {
    const value = data.models?.[id];
    return [id, typeof value === "string" && /^[a-zA-Z0-9._:/-]{0,160}$/.test(value) ? value : ""];
  })) as Record<BrainProvider, string>;
  return { provider, models };
}
