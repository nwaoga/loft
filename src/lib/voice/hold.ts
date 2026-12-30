// Hold to talk as a gesture: one pointer or one key holds the button at a time,
// and whatever takes it away (lost capture, lost focus) counts as letting go.
// Plain TypeScript, so it can be tested without a DOM.

export interface HoldGesture {
  pointerDown(pointerId: number, button: number): boolean;
  /** Pointer up, cancel or lost capture. */
  pointerEnd(pointerId: number): void;
  /** True if the key is one the button uses: the caller prevents its default. */
  keyDown(key: string, repeat: boolean): boolean;
  keyUp(key: string): boolean;
  /** Focus or window lost, or the button is going away. */
  cancel(): void;
}

const KEYS = [" ", "Enter"];

export function createHoldGesture(press: () => void, release: () => void): HoldGesture {
  /** What is holding the button: a pointer ID, a key, or nothing. */
  let holder: number | string | null = null;

  function take(by: number | string) {
    if (holder !== null) return false;
    holder = by;
    press();
    return true;
  }
  function drop(by: number | string) {
    if (holder !== by) return;
    holder = null;
    release();
  }

  return {
    pointerDown: (pointerId, button) => button === 0 && take(pointerId),
    pointerEnd: drop,
    keyDown(key, repeat) {
      if (!KEYS.includes(key)) return false;
      if (!repeat) take(key);
      return true;
    },
    keyUp(key) {
      if (!KEYS.includes(key)) return false;
      drop(key);
      return true;
    },
    cancel() {
      if (holder !== null) drop(holder);
    },
  };
}
