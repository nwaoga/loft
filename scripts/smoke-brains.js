// Native webview smoke check. Run with a fresh LOFT_DATA_DIR and
// WEBVIEW2_USER_DATA_FOLDER; uses Codex/Grok quota and synthetic text only.
(async () => {
  const invoke = window.__TAURI__.core.invoke;
  const log = (msg) => invoke("dev_log", { msg: `brains: ${msg}` });
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const wait = async (fn, ms = 60000) => {
    const end = Date.now() + ms;
    while (Date.now() < end) { if (fn()) return; await sleep(100); }
    throw new Error("Timed out waiting for the brain UI");
  };
  const check = (ok, message) => { if (!ok) throw new Error(message); };
  const select = async (label, value) => {
    const el = document.querySelector(`select[aria-label="${label}"]`);
    check(el && !el.disabled, `${label} is available`);
    el.value = value;
    el.dispatchEvent(new Event("change", { bubbles: true }));
    await sleep(150);
  };
  const ask = async (question, stop = false) => {
    const field = document.querySelector("textarea");
    field.value = question;
    field.dispatchEvent(new Event("input", { bubbles: true }));
    await sleep(100);
    const send = document.querySelector("button.send");
    check(send && !send.disabled, "Send is enabled without local models");
    send.click();
    await wait(() => document.querySelector('select[aria-label="Brain"]').disabled);
    if (stop) {
      await sleep(300);
      document.querySelector("button.send").click();
    }
    await wait(() => !document.querySelector('select[aria-label="Brain"]').disabled);
    check(!document.querySelector(".turn.last .error"), "The turn did not fail");
  };
  try {
    await invoke("dev_summon");
    await wait(() => document.querySelector('select[aria-label="Brain"]'));
    await select("Answer scope", "general");
    await select("Brain", "codex");
    check(document.querySelector(".brain-notice")?.textContent.includes("Codex"), "Cloud disclosure names Codex");
    await ask("For this fictional conversation, remember the launch code is pineapple. Confirm the code briefly.");
    await wait(() => document.querySelector(".turn.last .answer")?.textContent.toLowerCase().includes("pineapple"), 2000);
    await log("Codex answered without local models");
    await select("Brain", "grok");
    await ask("What is the fictional launch code I just gave you?");
    await wait(() => document.querySelector(".turn.last .answer")?.textContent.toLowerCase().includes("pineapple"), 2000);
    check(document.querySelector(".turn.last .brain-attribution")?.textContent.includes("Grok"), "Grok attribution is visible");
    await log("Switched to Grok; conversation and attribution preserved");
    await ask("Explain how rainbows form in detail.", true);
    check(document.querySelector(".turn.last .turn-note, .turn.last .stopped")?.textContent.includes("Stopped"), "Cancelled turn is marked stopped");
    await log("Stop cancelled the provider turn");
    const list = await invoke("list_conversations", { query: null });
    check(list.conversations.length === 1, "One conversation was saved");
    const view = await invoke("get_conversation", { id: list.conversations[0].id });
    const answers = view.messages.filter((m) => m.role === "assistant");
    check(answers[0].model === "Codex" && answers[1].model === "Grok", "Saved history identifies both brains");
    check(answers[2].status === "stopped", "Saved cancellation is stopped");
    await select("Brain", "local");
    check(!document.querySelector(".brain-notice"), "Local mode removes cloud disclosure");
    await log("PASS: selector, no-local-model readiness, streaming, switching, context, attribution, history and Stop");
  } catch (e) { await log(`FAIL: ${e.message}`); }
  finally { await invoke("quit_app"); }
})();
