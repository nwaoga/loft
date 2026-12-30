// Run with `npm test` (Node's own runner; no devices, models or timers).

import { test } from "node:test";
import assert from "node:assert/strict";
import { createVoiceController, visualState } from "./controller.ts";
import { createSimulatedAdapter, type SimulatedStep } from "./simulated.ts";
import type { AskOutcome, AskPort } from "./types";

/** Let everything already resolved run. */
const settle = () => new Promise<void>((done) => setImmediate(done));

async function setup(held: (SimulatedStep | "ask")[] = []) {
  const gates: Partial<Record<SimulatedStep | "ask", (() => void)[]>> = {};
  const hold = (step: SimulatedStep | "ask") =>
    held.includes(step) ? new Promise<void>((done) => (gates[step] ??= []).push(done)) : Promise.resolve();
  /** Let the oldest waiting run of a step finish. */
  async function open(step: SimulatedStep | "ask") {
    await settle();
    const done = gates[step]?.shift();
    assert.ok(done, `nothing is waiting on "${step}"`);
    done();
    await settle();
  }

  const adapter = createSimulatedAdapter({ wait: hold });
  const world = {
    asked: [] as string[],
    cancelled: 0,
    typing: false,
    session: 1,
    spoken: true,
    outcome: { status: "complete", answer: "Sales queue locally." } as AskOutcome | null,
  };
  let pending = false;
  const ask: AskPort = {
    busy: () => world.typing || pending,
    session: () => world.session,
    async submit(text) {
      world.asked.push(text);
      pending = true;
      await hold("ask");
      pending = false;
      return world.outcome;
    },
    async cancel() {
      world.cancelled++;
    },
  };
  let turn = 0;
  const seen: string[] = [];
  const voice = createVoiceController({
    adapter,
    ask,
    spokenReplies: () => world.spoken,
    speechText: (answer) => answer,
    newTurnId: () => `t${++turn}`,
    onChange: (s) => {
      if (seen.at(-1) !== s.turn) seen.push(s.turn);
    },
  });
  await voice.refresh();
  /** Press and release, without waiting for the rest of the turn. */
  async function say() {
    await voice.press();
    const done = voice.release();
    await settle();
    return { done };
  }
  const state = () => voice.snapshot().turn;
  const noDeviceOpen = () => assert.deepEqual([adapter.capturing.size, adapter.playing.size], [0, 0]);
  return { voice, adapter, world, open, say, state, seen, noDeviceOpen };
}

test("a whole turn: listen, transcribe, ask once, speak", async () => {
  const t = await setup();
  await (await t.say()).done;
  assert.deepEqual(t.seen, ["idle", "listening", "transcribing", "thinking", "speaking", "idle"]);
  assert.deepEqual(t.world.asked, ["What if the till is offline?"]);
  t.noDeviceOpen();
});

test("nothing starts unless the provider is ready and Ask is free", async () => {
  const t = await setup();
  t.world.typing = true;
  await t.voice.press();
  t.world.typing = false;
  for (const readiness of ["off", "missing-assets", "unavailable"] as const) {
    t.adapter.setStatus({ readiness });
    await t.voice.refresh();
    await t.voice.press();
  }
  assert.deepEqual(t.adapter.calls, []);
});

test("duplicate presses and releases ask only once", async () => {
  const t = await setup(["finish"]);
  await t.voice.press();
  await t.voice.press();
  const first = t.voice.release();
  await t.voice.release();
  await t.voice.press();
  await t.open("finish");
  await first;
  await t.voice.release();
  assert.equal(t.world.asked.length, 1);
  assert.equal(t.adapter.calls.filter((c) => c.startsWith("startCapture")).length, 1);
  assert.equal(t.adapter.calls.filter((c) => c.startsWith("finishCapture")).length, 1);
});

for (const [name, end] of [
  ["released", (t: Awaited<ReturnType<typeof setup>>) => void t.voice.release()],
  ["stopped", (t: Awaited<ReturnType<typeof setup>>) => t.voice.stop()],
] as const) {
  test(`${name} during the permission prompt: the late microphone is closed`, async () => {
    const t = await setup(["start"]);
    const pressed = t.voice.press();
    await settle();
    assert.equal(t.voice.snapshot().starting, true);
    end(t);
    await t.open("start");
    await pressed;
    assert.equal(t.state(), "idle");
    assert.equal(t.voice.snapshot().starting, false);
    assert.deepEqual(t.world.asked, []);
    t.noDeviceOpen();
  });
}

test("empty audio is discarded", async () => {
  const t = await setup();
  t.adapter.setTranscript("  \n");
  await (await t.say()).done;
  assert.equal(t.state(), "idle");
  assert.deepEqual(t.world.asked, []);
});

test("stop while transcribing: no late submission", async () => {
  const t = await setup(["finish"]);
  const { done } = await t.say();
  t.voice.stop();
  await t.open("finish");
  await done;
  assert.deepEqual(t.world.asked, []);
  assert.equal(t.world.cancelled, 0);
});

test("stop while thinking cancels this turn's request and says nothing later", async () => {
  const t = await setup(["ask"]);
  const { done } = await t.say();
  t.voice.stop();
  t.voice.stop();
  assert.equal(t.world.cancelled, 1);
  await t.open("ask");
  await done;
  assert.equal(t.state(), "idle");
  assert.ok(!t.adapter.calls.some((c) => c.startsWith("speak")));
});

test("stop never cancels a typed request", async () => {
  const t = await setup();
  t.world.typing = true;
  t.voice.stop();
  await t.voice.press();
  t.voice.stop();
  assert.equal(t.world.cancelled, 0);
});

test("stop while speaking silences it and leaves the answer alone", async () => {
  const t = await setup(["speak"]);
  const { done } = await t.say();
  assert.equal(t.state(), "speaking");
  t.voice.stop();
  await done;
  assert.equal(t.state(), "idle");
  assert.equal(t.world.cancelled, 0);
  t.noDeviceOpen();
});

test("pressing while speaking ends playback before capture starts", async () => {
  const t = await setup(["speak"]);
  const { done } = await t.say();
  await t.voice.press();
  await done;
  assert.equal(t.state(), "listening");
  assert.equal(t.adapter.playing.size, 0);
  assert.ok(t.adapter.calls.indexOf("cancel t1") < t.adapter.calls.indexOf("startCapture t2"));
});

test("late events from an old turn do not touch the new one", async () => {
  const t = await setup(["finish"]);
  const old = await t.say();
  t.voice.stop();
  await t.voice.press();
  await t.open("finish");
  await old.done;
  assert.equal(t.state(), "listening");
  assert.deepEqual(t.world.asked, []);
  t.adapter.emitLevel("t1", 0.9);
  assert.equal(t.voice.snapshot().level, 0);
  t.adapter.emitLevel("t2", 7);
  assert.equal(t.voice.snapshot().level, 1);
});

test("changing conversation drops the transcript or the spoken answer", async () => {
  const before = await setup(["finish"]);
  const first = await before.say();
  before.world.session++;
  await before.open("finish");
  await first.done;
  assert.deepEqual(before.world.asked, []);

  const during = await setup(["ask"]);
  const second = await during.say();
  during.world.session++;
  await during.open("ask");
  await second.done;
  assert.equal(during.state(), "idle");
  assert.ok(!during.adapter.calls.some((c) => c.startsWith("speak")));
});

test("only a finished answer is read, and only with spoken replies on", async () => {
  const cases: [boolean, AskOutcome | null][] = [
    [false, { status: "complete", answer: "Yes." }],
    [true, { status: "stopped", answer: "Sales que" }],
    [true, { status: "complete", answer: " " }],
    [true, null],
  ];
  for (const [spoken, outcome] of cases) {
    const t = await setup();
    Object.assign(t.world, { spoken, outcome });
    await (await t.say()).done;
    assert.equal(t.state(), "idle");
    assert.ok(!t.adapter.calls.some((c) => c.startsWith("speak")));
  }
});

test("failures release the devices, explain, and allow a new turn", async () => {
  for (const step of ["start", "finish", "speak", "ask"] as const) {
    const t = await setup();
    if (step === "ask") t.world.outcome = { status: "failed", answer: "" };
    else t.adapter.failNext(step, "device lost");
    await (await t.say()).done;
    await settle();
    const { turn, error } = t.voice.snapshot();
    assert.equal(turn, "error", step);
    assert.ok(error?.reason && error.recovery, step);
    t.noDeviceOpen();

    t.world.outcome = { status: "complete", answer: "Yes." };
    await (await t.say()).done;
    assert.equal(t.state(), "idle", step);
    assert.equal(t.voice.snapshot().error, null);
  }
});

test("turning voice off releases the microphone; a written answer carries on", async () => {
  const listening = await setup();
  await listening.voice.press();
  listening.adapter.setStatus({ readiness: "off" });
  await listening.voice.refresh();
  assert.equal(listening.state(), "idle");
  listening.noDeviceOpen();

  const thinking = await setup(["ask"]);
  const { done } = await thinking.say();
  thinking.adapter.setStatus({ readiness: "off" });
  await thinking.voice.refresh();
  await thinking.open("ask");
  await done;
  assert.equal(thinking.world.cancelled, 0);
  assert.ok(!thinking.adapter.calls.some((c) => c.startsWith("speak")));
});

test("the indicator follows the voice turn, then Ask", () => {
  assert.equal(visualState("idle", true), "thinking");
  assert.equal(visualState("idle", false), "idle");
  assert.equal(visualState("speaking", true), "speaking");
});
