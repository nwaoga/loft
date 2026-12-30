import { test } from "node:test";
import assert from "node:assert/strict";
import { createHoldGesture } from "./hold.ts";

function setup() {
  const calls: string[] = [];
  const hold = createHoldGesture(
    () => calls.push("press"),
    () => calls.push("release"),
  );
  return { calls, hold };
}

test("a pointer presses once and releases once, however it ends", () => {
  const { calls, hold } = setup();
  assert.equal(hold.pointerDown(1, 0), true);
  hold.pointerEnd(1); // up
  hold.pointerEnd(1); // the lost capture that follows
  assert.deepEqual(calls, ["press", "release"]);
});

test("other buttons and other pointers are ignored", () => {
  const { calls, hold } = setup();
  assert.equal(hold.pointerDown(1, 2), false);
  hold.pointerDown(2, 0);
  assert.equal(hold.pointerDown(3, 0), false);
  hold.pointerEnd(3);
  assert.deepEqual(calls, ["press"]);
});

test("key repeat does not press again", () => {
  const { calls, hold } = setup();
  assert.equal(hold.keyDown(" ", false), true);
  assert.equal(hold.keyDown(" ", true), true);
  assert.equal(hold.keyUp(" "), true);
  assert.deepEqual(calls, ["press", "release"]);
});

test("a repeat arriving on a newly focused button does not press", () => {
  const { calls, hold } = setup();
  hold.keyDown("Enter", true);
  hold.keyUp("Enter");
  assert.deepEqual(calls, []);
});

test("other keys are left alone", () => {
  const { calls, hold } = setup();
  assert.equal(hold.keyDown("Tab", false), false);
  assert.equal(hold.keyUp("Escape"), false);
  assert.deepEqual(calls, []);
});

test("lost focus releases, and the late key up does nothing", () => {
  const { calls, hold } = setup();
  hold.keyDown(" ", false);
  hold.cancel();
  hold.keyUp(" ");
  hold.cancel();
  assert.deepEqual(calls, ["press", "release"]);
});
