# How voice is wired (ticket E)

- `app-voice.svelte.ts` holds the one controller. `Ask.svelte` plugs its `submit`
  in as the `AskPort`, so a spoken question takes the same path as a typed one.
- `App.svelte` mounts the collapsed-pill indicator and stops voice on Escape,
  panel dismissal and leaving the Ask tab while listening.
- `Ask.svelte` stops voice on a new or opened conversation, retry and a typed
  question. Suspend is reported by the native side (`voice:suspended`).
- With Voice off no control or indicator is drawn and no voice command is run.
- A transcript heard while a typed draft is in the box is held for review.

Simulated demo: `npm run dev`, then <http://localhost:1420/voice-demo.html>.
It is not part of `npm run build`. Keep `simulated.ts` out of release code paths.
