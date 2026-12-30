import { mount } from "svelte";
import "../app.css";
import { initTheme } from "../lib/theme.svelte";

initTheme();

// The demo pulls in the simulated provider, so it loads in development only.
if (import.meta.env.DEV) {
  import("./Demo.svelte").then(({ default: Demo }) => mount(Demo, { target: document.getElementById("app")! }));
}
