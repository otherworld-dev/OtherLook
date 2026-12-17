import { mount } from "svelte";
import "./styles/theme.css";
import "./styles/base.css";
import "./styles/brand.css";
import "./styles/looks/classic.css";
import "./styles/looks/fluent.css";
import "./styles/looks/otherworld.css";
import "./styles/touch.css";
import { applyLook, cachedLook } from "./lib/look";
import { watchTouch } from "./lib/mobile.svelte";
import App from "./App.svelte";

// Apply the last theme and look before the first paint; settings load asynchronously after.
// (The app's CSP forbids inline scripts, so this lives here rather than in index.html.)
try {
  const override = new URLSearchParams(location.search).get("theme");
  const cached = localStorage.getItem("otherlook.theme");
  const system = window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  const theme = override === "dark" || override === "light" ? override : (cached ?? system);
  document.documentElement.dataset.theme = theme;
} catch {
  /* storage unavailable */
}

watchTouch();

// Otherworld waits (briefly) for its bundled faces so the first paint is already in them.
await applyLook(cachedLook());

const app = mount(App, { target: document.getElementById("app")! });

export default app;
