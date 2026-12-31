import { test } from "node:test";
import assert from "node:assert/strict";
import { parseBrainPrefs } from "./brains.ts";
test("new and invalid preferences keep the offline default", () => {
  for (const raw of [null, "bad json", "null", '{"provider":"unknown"}']) assert.equal(parseBrainPrefs(raw).provider, "local");
});
test("provider models survive switching and unsafe model IDs are rejected", () => {
  const prefs = parseBrainPrefs('{"provider":"claude","models":{"codex":"gpt-model","claude":"sonnet","grok":"x; run command"}}');
  assert.equal(prefs.provider, "claude");
  assert.equal(prefs.models.codex, "gpt-model");
  assert.equal(prefs.models.claude, "sonnet");
  assert.equal(prefs.models.grok, "");
});
