// What the window knows, and the few things that change it from more than one place.

import { call } from "./backend.js";
import { tell } from "./dom.js";
import { memory, modelName, plain } from "./words.js";

export const app = {
  version: "", settings: null, system: null, models: null, plans: new Map(),
  view: "", chats: [], chat: null, drawer: false,
  open: new Map(), // chats that were opened or that had events, by id
  pending: null,   // a new chat that the app has not given an id yet
  update: { state: "unknown" }, // until somebody has looked for one
  restarting: false,
  trouble: null,   // why the folder could not be opened, in the words of the app
};

export const newChat = (project = app.settings.project) => ({
  id: null, project, title: "", items: [], live: null, status: null, since: 0, began: 0, usage: null, asks: [], draft: "",
  refused: "",     // why the last text could not be sent
  opened: new Set(), shown: 0,
  over: false,     // the run has ended, so late events of it are ignored
  stopping: false, // Stop was pressed
  partial: false,  // made from events alone, the earlier part is not here yet
});

/** The chat that works at the moment. There is never more than one. */
export const running = () => [...app.open.values(), app.pending].find((c) => c?.status) ?? null;

export function currentModel() {
  const m = app.settings?.model;
  if (!m) return null;
  if (m.url) return { name: plain(m.name) || "Model on a server", url: m.url, key: m.url };
  return { name: modelName(app.models?.find((x) => x.path === m.file)?.name ?? m.file), path: m.file, key: m.file };
}

export function remember(key, value) { try { localStorage.setItem(`lf.${key}`, value); } catch { /* only a comfort */ } }
export function recall(key) { try { return localStorage.getItem(`lf.${key}`); } catch { return null; } }

// ---- text that was written and not sent --------------------------------------

let drafts = {};
try { drafts = JSON.parse(recall("drafts")) ?? {}; } catch { /* only a comfort */ }
dropDrafts();
export function dropDrafts() { try { localStorage.removeItem("lf.drafts"); } catch { /* only a comfort */ } }
const draftKey = (c) => c.id ?? `new ${c.project}`;
/** Store them before a restart. */
export function keepDrafts() {
  const all = { ...drafts };
  for (const c of new Set([...app.open.values(), app.pending, app.chat])) if (c?.draft) all[draftKey(c)] = c.draft;
  remember("drafts", JSON.stringify(all));
}
/** Hand out what was stored for a chat, once. */
export function takeDraft(c) {
  if (!c.id && c.items.length) return "";
  const key = draftKey(c), text = Object.hasOwn(drafts, key) ? drafts[key] : "";
  delete drafts[key];
  return typeof text === "string" ? text : "";
}

// ---- settings ----------------------------------------------------------------

export function applyTheme() {
  const t = app.settings?.theme;
  if (t === "light" || t === "dark") document.documentElement.dataset.theme = t;
  else delete document.documentElement.dataset.theme;
  remember("theme", t ?? "");
}

let stored = null, saving = Promise.resolve(), waiting = 0;

/** Change some settings. Shown at once, stored in order, and put back if the app refuses. Tells whether it worked. */
export function save(patch) {
  stored ??= app.settings;
  app.settings = { ...app.settings, ...patch };
  applyTheme();
  waiting++;
  const mine = saving.then(async () => {
    let ok = true;
    try { stored = await call("save_settings", { settings: { ...stored, ...patch } }); } catch (e) { ok = false; tell(e.message); }
    if (--waiting === 0) { app.settings = stored; stored = null; applyTheme(); }
    return ok;
  });
  saving = mine;
  return mine;
}
export const withRecent = (project) => ({ project, recent: [project, ...app.settings.recent.filter((p) => p !== project)].slice(0, 10) });

// ---- models and this computer ------------------------------------------------

/** The plan for a model, or { error }. */
export function plan(path, ctx = app.settings.ctx) {
  const key = `${ctx} ${path}`;
  if (!app.plans.has(key)) app.plans.set(key, call("plan_model", { path, ctx }).catch((e) => ({ error: e.message })));
  return app.plans.get(key);
}

/** Layers on the graphics card, never more than there are. */
export const onCard = (p) => Math.max(0, Math.min(p.gpu_layers, p.layers));
const share = (p) => (p.layers ? onCard(p) / p.layers : 0);
/** Main memory that a model takes: its weights, and the context of the layers that run there. */
const inMemory = (p) => p.cpu_weights + (p.kv ?? 0) * (1 - share(p));
/** Where models are looked for. */
export const PLACES = "the folders of Ollama, LM Studio and Hugging Face, and in your downloads";

/** How a model fits this computer, in plain words. */
export function fitWords(p, size = 0) {
  if (p.error) return p.error;
  const { system } = app;
  const need = inMemory(p);
  if (system && need > system.ram_free) return `Not enough free memory. It needs ${memory(need)}${onCard(p) ? " next to the graphics card" : ""}, and ${memory(system.ram_free)} is free.`;
  const small = size && size < 6e9 ? " Models this small often get coding tasks wrong." : "";
  if (system && !system.gpu) return `No NVIDIA graphics card was found, so it runs on the processor. Expect long waits.${small}`;
  const s = share(p);
  if (s === 1) return `Fits on the graphics card completely, so it answers fast.${small}`;
  if (s === 0) return `Does not fit on the graphics card. It runs on the processor, which is slow.${small}`;
  const about = s > 0.85 ? "Almost all" : s > 0.62 ? "About two thirds" : s > 0.42 ? "About half" : s > 0.2 ? "About a third" : "A small part";
  return `${about} fits on the graphics card. The rest runs on the processor, so answers come slower.${small}`;
}

/** Bigger models write better code, so this is the biggest one with a fair share on the card. */
export async function suggest() {
  const rated = await Promise.all((app.models ?? []).map(async (m) => {
    const p = await plan(m.path);
    const bad = p.error || (app.system && inMemory(p) > app.system.ram_free);
    return { m, fair: bad ? -1 : Math.min(share(p), 0.4) };
  }));
  rated.sort((a, b) => b.fair - a.fair || b.m.size - a.m.size);
  return rated[0]?.fair >= 0 ? rated[0].m.path : null;
}

/** Find out about this computer and its models. */
export async function know() {
  const [system, models] = await Promise.all([call("system_info").catch(() => null), call("find_models").catch(() => [])]);
  app.plans.clear(); // the free memory may be another one now
  app.system = system;
  app.models = models;
  if (app.settings.model?.file) addModel(app.settings.model.file);
}
/** Whether something is missing that a run needs. */
export const lacks = {
  server: () => Boolean(app.system) && !app.system.server && !app.settings.model?.url,
  model: () => Boolean(app.models) && !app.models.length && !app.settings.model,
};

/** Keep a file that was picked by hand in the list. */
export function addModel(path) {
  app.models ??= [];
  if (!app.models.some((m) => m.path === path)) app.models = [{ name: path, path, size: 0, source: "Chosen by you" }, ...app.models];
}
