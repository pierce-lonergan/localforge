// The settings. Changes are kept as they are made.

import { call } from "./backend.js";
import { h, $, fill, link, button, choices, row, mark, emblem, tell } from "./dom.js";
import { ctxName, memory, number, plain } from "./words.js";
import { draw } from "./markdown.js";
import { app, know, plan, running, save, lacks, keepDrafts, dropDrafts, PLACES } from "./state.js";
import { comeBack, getServer, layerChart, lookAgain, modelPicker, pickModelFile, serverForm, todo } from "./models.js";
import { drawSide, drawTop } from "./app.js";

let parts = null, byAddress = false;

const set = (id, name, ...body) => { const r = row(name, ...body); r.classList.add("set"); r.id = `set-${id}`; return r; };

/** Keep a change, and say so. If the app refuses, the page shows the old value again. */
async function keep(patch) {
  const ok = await save(patch);
  if (!parts) return ok;
  parts.said.textContent = ok ? "Saved." : "";
  if (!ok) drawAll();
  return ok;
}

export function settingsView() {
  byAddress = Boolean(app.settings.model?.url);
  parts = { said: h("p.state", { role: "status" }), theme: h("div"), model: h("div"), chart: h("div.chart"), ctx: h("div"), ctxHelp: h("p.help"), updates: h("div"), server: h("div"), heat: h("div") };
  const { said, theme, model, chart, ctx, ctxHelp, updates, server, heat } = parts;
  return [h("div.sheet.leaf", null,
    row("", h("header", null, h("h1", { tabindex: -1 }, "Settings"), h("p", null, "Changes are kept as you make them."))),
    set("theme", "Theme", theme), set("model", "Model", model), set("fit", "On your card", chart), set("context", "Context", ctx, ctxHelp),
    set("updates", "Updates", updates), set("server", "llama-server", server), set("heat", "Temperature", heat), row("", said))];
}
export const leaveSettings = () => { parts = null; };

export async function settingsReady() {
  drawAll();
  if (!app.models || !app.system) { await know(); drawAll(); }
}
/** Something was missing, and the window has the focus again. */
export async function lookOnReturn() {
  if (!parts || (!lacks.server() && app.models?.length) || document.activeElement?.closest("form, input")) return;
  await know();
  drawAll();
}

function drawAll() {
  if (!parts) return;
  const s = app.settings;
  fill(parts.theme, choices("Theme", [["system", "Same as the system"], ["light", "Light"], ["dark", "Dark"]], s.theme, (theme) => keep({ theme })));
  const heat = h("input.text.number", { type: "number", min: 0, max: 2, step: 0.1, value: String(Number(Number(s.temperature).toFixed(2))), "aria-label": "Temperature", "data-key": "heat", onchange: () => {
    const n = Number(heat.value);
    if (heat.value.trim() && n >= 0 && n <= 2) keep({ temperature: n }); else heat.value = app.settings.temperature;
  } });
  fill(parts.heat, heat, h("p.help", null, "Low keeps to the likely answer. High varies more. Some models ask for 1.0, and Muse Glimmer 1.5 is one of them."));
  drawModels();
  drawContext();
  drawServer();
  drawUpdates();
}

async function pick(model) {
  byAddress = Boolean(model.url);
  const kept = keep({ model });
  drawModels();
  drawChart();
  drawServer();
  await kept;
}

function drawModels() {
  if (!parts) return;
  const { model } = app.settings;
  fill(parts.model,
    !app.models ? h("p.help", null, "Looking for models") : app.models.length || model ? modelPicker(model, pick) : h("p", null, `No model was found in ${PLACES}.`),
    h("div.buttons", null,
      link("Choose a model file", () => pickModelFile(pick), { "data-key": "file" }),
      link("Use a model server", () => { byAddress = !byAddress; drawModels(); if (byAddress) $('[data-key="server-url"]').focus(); }, { "data-key": "address", "aria-expanded": String(byAddress) }),
      link("Look again", async () => { app.models = null; drawModels(); await know(); drawAll(); }, { "data-key": "again" })),
    byAddress && serverForm(model?.url ? model : null, pick));
}

async function drawChart() {
  const { chart, ctxHelp } = parts;
  const s = app.settings;
  const about = `About ${number(Math.round((s.ctx * 0.7) / 1000) * 1000)} words of code and conversation at once. More context leaves less room on the graphics card.`;
  ctxHelp.textContent = about;
  if (!s.model?.file) return fill(chart, h("p.help", null, s.model?.url ? "The server takes care of the model, so there is nothing to plan here." : "Choose a model first."));
  const p = await plan(s.model.file, s.ctx);
  if (app.settings.model?.file !== s.model.file || app.settings.ctx !== s.ctx) return; // a newer choice was made
  fill(chart, p.error ? h("p.help", null, p.error) : layerChart(p));
  if (!p.error) ctxHelp.textContent = `${about} It takes ${memory(p.kv)} now.`;
}

function drawContext() {
  const s = app.settings;
  const sizes = [...new Set([8192, 16384, 32768, 65536, 131072, s.ctx])].sort((a, b) => a - b);
  fill(parts.ctx, choices("Context size", sizes.map((n) => [n, ctxName(n), `${number(n)} tokens`]), s.ctx, (ctx) => { keep({ ctx }); drawModels(); drawChart(); }));
  drawChart();
}

function drawServer() {
  if (!parts) return;
  const { server: path, model } = app.settings;
  const input = h("input.text", { type: "text", spellcheck: "false", value: path ?? "", placeholder: "Found automatically", "aria-label": "Path of llama-server", "data-key": "server", onchange: async () => {
    if (await keep({ server: input.value.trim() || null })) { app.system = null; await know(); drawServer(); drawModels(); }
  } });
  fill(parts.server, input, !app.system ? h("p.help", null, "\u00a0")
    : model?.url ? h("p.help", null, "Not needed while the model runs on a server.")
    : app.system.server ? h("p.help.path", null, `Using ${plain(app.system.server)}`)
    : [h("p.missing-words", null, "llama-server was not found, so no model can run yet."), todo([getServer(), comeBack()]), h("div.buttons", null, lookAgain(async () => { await know(); drawAll(); }), h("span.help", null, "Or write its path above."))]);
}

export function drawUpdates() {
  if (!parts) return;
  const u = app.update, v = plain(u.version);
  // While a download counts, only its number changes. A click on what stands around it is not lost.
  const is = JSON.stringify([u.state, v, u.notes, u.error, Boolean(running()), app.restarting, app.settings.auto_update]);
  const words = {
    unknown: "Nobody has looked for a new version yet.", none: "This is the newest version.", checking: "Looking for a new version.", downloading: `Downloading ${v}${u.percent ? `, ${Math.round(u.percent)}%` : ""}.`,
    failed: u.error ?? "The last check did not work. LocalForge tries again later.", off: app.settings.auto_update ? "This copy does not update itself." : "Automatic updates are off.",
  }[u.state] ?? "";
  const line = $("[role=status]", parts.updates);
  if (line && parts.updates.dataset.is === is) {
    if (line.textContent !== words) line.textContent = words;
    $('[data-key="auto"]', parts.updates).checked = app.settings.auto_update; // the app may have refused the change
    return;
  }
  parts.updates.dataset.is = is;
  const notes = h("div.what-new.prose", { role: "group", tabindex: 0, "aria-label": "What the release says about itself" });
  if (u.state === "ready" && u.notes) draw(notes, u.notes);
  const auto = h("input", { type: "checkbox", checked: app.settings.auto_update, "data-key": "auto", onchange: () => keep({ auto_update: auto.checked }) });
  fill(parts.updates,
    h("div.about", null, emblem(), h("div", null, h("p", null, h("b", null, "LocalForge"), ` ${plain(app.version)}`),
      u.state === "ready" ? h("p.help", null, mark(`${v} is ready`), " It is installed when you restart or close the app.") : h("p.help", { role: "status" }, words))),
    u.state === "ready" && u.notes && notes,
    h("div.buttons", null,
      // Switched off means that the app does not go online at all.
      u.state === "off" ? null : u.state !== "ready" ? button("Look for updates", check, { "data-key": "check", disabled: u.state === "checking" || u.state === "downloading" })
        : running() ? h("span.help", null, "You can restart when the current task is done.") : button(app.restarting ? "Restarting" : "Restart now", restart, { "data-key": "check", disabled: app.restarting }),
      h("label.check", null, auto, "Download updates automatically")));
}

function show(update) { if (update?.state) app.update = update; drawUpdates(); drawSide(); drawTop(); }

async function check() {
  show({ state: "checking" });
  try { show(await call("check_update")); } catch (e) { show({ state: "failed", error: e.message }); }
}

/** Restart into the new version. What was written and not sent is there again afterwards. */
export async function restart() {
  if (app.restarting) return;
  app.restarting = true;
  keepDrafts();
  show(app.update);
  try { await call("install_update"); } catch (e) {
    app.restarting = false;
    dropDrafts();
    show(app.update);
    tell(e.message);
  }
}
