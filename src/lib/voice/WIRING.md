# Wiring the voice UI (for the integrator, ticket E)

Ticket B adds components only. Nothing below is mounted in the app yet, so the
one visible change there is the Pulse swatch in Settings.

See it working, simulated: `npm run dev`, then
<http://localhost:1420/voice-demo.html>. It is not part of `npm run build`.

## One controller

Create it once (`createVoiceController`) and mirror `onChange` into `$state`,
as `src/voice-demo/Demo.svelte` does. The `AskPort` there is pretend: the real
one is described in `types.ts` and needs `Ask.svelte`'s `submit` to resolve
with how the request ended, or null if it was not sent.

The real adapter is not written yet (tickets C and D). Keep `simulated.ts` out
of release code paths.

## Where the components go

| Component | Mount in | Props |
|---|---|---|
| `VoiceIndicator` (strip) | `Ask.svelte`, above the question box | `state={visualState(voice.turn, ui.asking)}`, `level`, `starting`, `error`, `visible={ui.expanded && ui.tab === "ask"}`, `onstop={controller.stop}` |
| `VoiceIndicator` `variant="edge"` | inside `.pill` in `App.svelte` | the same without `onstop`; `visible={!ui.expanded}`; `vertical={placement.value === "right" && windowStyle.value !== "floating"}` |
| `VoiceControls` | `Ask.svelte`, beside the `.field` input | `voice`, `asking={ui.asking}`, `onpress`, `onrelease`, `onstop` |
| `VoiceSettings` | a `<section>` in `Settings.svelte` | `readiness`, `reason={voice.readinessReason}`, `onchange={controller.refresh}`, `onpreview` once ticket D can speak |

- With Voice off, `VoiceControls` draws nothing. Do not mount either indicator
  then (`voicePrefs.enabled`), so that today's layout is unchanged.
- The adapter's `status()` must report `off` while `voicePrefs.enabled` is
  false, without starting a speech process or asking for the microphone.
- `voicePrefs.spokenReplies` feeds the controller's `spokenReplies`;
  `voicePrefs.style` is for ticket D's `speechText`.
- The pill is a `<button>`: the edge indicator has no button, on purpose.
- Call `controller.stop()` on Escape, dismissal, panel hide, new chat (before
  its `cancelAsk`), opening a conversation, typed submit, retry, suspend and
  quit. Call `refresh()` after device changes.
- Settings has a four-column theme grid; five themes leave Pulse on its own
  row. `repeat(5, 1fr)` puts them on one.
