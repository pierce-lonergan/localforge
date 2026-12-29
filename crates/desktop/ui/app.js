// The LocalForge window: the side, moving between pages, and the start.
//   dom.js, words.js     elements and wording      steps.js, ask.js     steps and approvals
//   markdown.js          text of the model         chat.js              the conversation and its events
//   state.js             what the window knows     welcome.js, notes.js, settings.js, models.js   the other pages

import { call, on, preview } from "./backend.js";
import { h, $, fill, icon, iconButton, link, button, mark, row, emblem, narrow, speak, tell, openMenu, closeMenu, menuOf, entry } from "./dom.js";
import { base, dayGroup, plain } from "./words.js";
import { app, newChat, running, applyTheme, save, know, lacks, withRecent } from "./state.js";
import { chatView, chatReady, leaveChat, drawFacts, drawModelName, onEvent, onScroll, stop } from "./chat.js";
import { welcomeView, startWelcome, drawWelcome, lookOnReturn as welcomeAgain } from "./welcome.js";
import { notesView } from "./notes.js";
import { settingsView, settingsReady, leaveSettings, drawUpdates, restart, lookOnReturn as settingsAgain } from "./settings.js";

export { drawUpdates };

// ---- moving around -----------------------------------------------------------

export function go(view, spot) {
  const same = app.view === view;
  app.view = view;
  app.drawer = false;
  closeMenu();
  if (view !== "chat") leaveChat();
  if (view !== "settings") leaveSettings();
  const main = $("#main");
  const page = { chat: chatView, welcome: welcomeView, notes: notesView, settings: settingsView }[view]();
  main.replaceChildren(view === "welcome" ? "" : h("div.top"), ...page);
  if (!same || view !== "chat") main.scrollTop = 0;
  document.body.classList.toggle("alone", view === "welcome");
  drawTop();
  drawSide();
  drawDrawer();
  if (view === "chat") { chatReady(); $("#message")?.focus({ preventScroll: true }); }
  if (view === "welcome") { drawWelcome(); if (!same) $("h1", main).focus(); }
  if (view === "notes") $("h1", main).focus();
  if (view === "settings") {
    const there = () => { const el = spot && $(`#set-${spot}`); el?.scrollIntoView({ block: "center" }); return el; };
    settingsReady().then(there);
    (there() ? $("button, input", there()) : $("h1", main))?.focus({ preventScroll: true });
  }
}

export async function loadChats() {
  const { project } = app.settings;
  const before = app.trouble;
  try {
    const list = await call("list_chats", { project });
    if (project !== app.settings.project) return;
    app.chats = list;
    app.trouble = null;
  } catch (e) {
    if (project !== app.settings.project) return;
    app.chats = [];
    app.trouble = e.message;
  }
  drawSide();
  const blank = app.view === "chat" && !app.chat.items.length && !app.chat.status;
  if (blank && before !== app.trouble) go("chat");
  else if (blank) drawFacts();
  else if (app.trouble && app.trouble !== before) tell(app.trouble);
}

let opening = 0;
export async function openChat(id) {
  const mine = ++opening;
  let c = id ? app.open.get(id) : app.pending;
  if (!c || c.partial) {
    try {
      const project = c?.project ?? app.settings.project; // a run can go on in another folder
      const got = await call("load_chat", { project, chat: id });
      c = app.open.get(id) ?? newChat(project);
      // Events can arrive while the chat is being read. What they brought is newer.
      const newer = new Set(c.items.map((i) => i.id));
      Object.assign(c, { id, title: got.title, partial: false, items: [...got.items.filter((i) => !newer.has(i.id)), ...c.items] });
      app.open.set(id, c);
    } catch (e) { if (mine === opening) tell(e.message); return; }
  }
  if (mine !== opening) return; // another chat was opened in the meantime
  app.chat = c;
  if (c.project !== app.settings.project) { app.chats = []; await save(withRecent(c.project)); loadChats(); }
  go("chat");
}

function startChat() {
  opening++;
  // A run that has no name yet stays on the page. Otherwise a blank one is used again.
  const blank = app.chat && !app.chat.id && !app.chat.items.length && app.chat.project === app.settings.project;
  if (!blank) app.chat = newChat();
  go("chat");
}

async function openProject(path) {
  if (!path || path === app.settings.project) return;
  // The app says no to a folder that is gone. Then everything stays as it is.
  if (!(await save(withRecent(path)))) return drawSide();
  app.chats = [];
  app.trouble = null;
  finder.value = "";
  startChat();
  loadChats();
}

export async function chooseFolder() {
  try { openProject(await call("pick_folder")); } catch (e) { tell(e.message); }
}

// ---- side --------------------------------------------------------------------

let sideWas = "";

// Finding an old chat by its title. The field appears once there are enough chats to look for one.
const FIND_FROM = 8;
const finder = h("input", { type: "search", placeholder: "Find a chat", "aria-label": "Find a chat", autocomplete: "off", spellcheck: "false", "data-key": "find",
  oninput: (e) => { if (!e.isComposing) drawSide(); }, oncompositionend: () => drawSide(),
  onkeydown: (e) => {
    if (e.isComposing) return;
    if (e.key === "Enter") { e.preventDefault(); $("#chats .side-row")?.click(); }
    // Here Escape only leaves the field. It must not stop a run.
    if (e.key === "Escape" && !app.drawer) { e.stopPropagation(); if (finder.value) { finder.value = ""; drawSide(); } else $("#message")?.focus({ preventScroll: true }); }
  } });

export function drawSide() {
  const side = $("#side");
  if (!side || app.view === "welcome" || !app.settings?.project) return;
  const { project, recent } = app.settings;
  const busy = running();
  const chats = [...app.chats];
  if (busy?.id && busy.project === project && !chats.some((x) => x.id === busy.id)) chats.unshift({ id: busy.id, title: busy.title, updated: Date.now() });
  const here = app.view === "chat" ? app.chat : null;
  const rows = chats.map((x) => ({ id: x.id, title: plain(x.title) || "Untitled", day: dayGroup(x.updated), live: x.id !== busy?.id ? "" : busy.asks.length ? "asks you" : "working" }));
  const canFind = rows.length >= FIND_FROM;
  const wanted = canFind ? finder.value.toLowerCase().split(/\s+/).filter(Boolean) : [];
  const found = rows.filter((r) => wanted.every((w) => r.title.toLowerCase().includes(w)));
  const away = busy && busy.project !== project;
  const u = app.update, isNew = here && !here.id && !here.items.length;

  // Events come many times a second. Only draw when something here is different.
  const is = JSON.stringify([project, recent, found, canFind, app.restarting, u.state === "ready" && u.version, Boolean(busy), away && [busy.id, busy.asks.length > 0], app.trouble, isNew, here?.id, app.view]);
  if (is === sideWas && side.firstChild) return;
  sideWas = is;

  const page = (on) => (on ? "page" : null);
  // The search field stays the same element. Moving it takes the focus away, so that is put back below.
  const typing = document.activeElement === finder && [finder.selectionStart, finder.selectionEnd];
  const kept = $("#chats", side)?.scrollTop ?? 0;
  let day = "";
  fill(side,
    h("div.project", null, h("button", { type: "button", "aria-haspopup": "menu", "aria-expanded": String(menuOf() === "project"), "data-key": "project", title: plain(project), onclick: (e) => projectMenu(e.currentTarget) },
      h("b", null, base(project)), icon("down"), h("span.where", null, plain(project)))),
    h("div.side-new", null, h("button.side-row", { type: "button", "data-key": "new", "aria-current": page(isNew), onclick: startChat }, h("span", null, "New chat"), h("kbd", null, "Ctrl N"))),
    canFind && h("div.side-find", null, icon("search"), finder, h("kbd", null, "Ctrl K")),
    h("div", { id: "chats" }, found.map((r) => [r.day !== day && h("h2", null, (day = r.day)),
      h("button.side-row", { type: "button", "data-key": `chat ${r.id}`, title: r.title, "aria-current": page(here?.id === r.id), onclick: () => openChat(r.id) },
        h("span", null, r.title), r.live && h("em.live.mark", null, r.live))]),
      rows.length > 0 && !found.length && h("p.none", null, "No title has these words."),
      !rows.length && !app.trouble && h("p.none", null, "Your chats about this folder will be listed here.")),
    h("div.side-foot", null,
      away && h("div.fresh", null, h("p", null, mark(busy.asks.length ? "Asks you" : "Working"), h("span", null, `in ${base(busy.project)}`)), link("Go there", () => openChat(busy.id))),
      u.state === "ready" && h("div.fresh", null, h("p", null, mark("Update ready"), h("span.version", null, plain(u.version))),
        busy ? h("p.why", null, "You can restart when the current task is done.")
          : h("div", null, link(app.restarting ? "Restarting" : "Restart now", restart, { "data-key": "restart", disabled: app.restarting }), link("What is new", () => go("settings", "updates")))),
      h("button.side-row", { type: "button", "data-key": "notes", "aria-current": page(app.view === "notes"), onclick: () => go("notes") }, h("span", null, "Notes")),
      h("button.side-row", { type: "button", "data-key": "settings", "aria-current": page(app.view === "settings"), onclick: () => go("settings") }, h("span", null, "Settings"))));
  $("#chats", side).scrollTop = kept;
  if (typing && finder.isConnected) { finder.focus({ preventScroll: true }); finder.setSelectionRange(...typing); }
}

function projectMenu(anchor) {
  if (closeMenu(true)) return;
  const { project, recent } = app.settings;
  openMenu(anchor, "Recent folders", [
    [...new Set([project, ...recent])].map((p) => entry(base(p), plain(p), p === project, () => openProject(p))),
    h("hr"), entry("Open another folder", null, null, chooseFolder)]);
}

// ---- the bar on top of a narrow window, and the title --------------------------

export function drawTop() {
  const busy = running();
  const asks = busy?.asks.length > 0;
  const place = app.settings?.project ? base(app.settings.project) : "";
  document.title = `${asks ? "Answer needed - " : ""}${place ? `${place} - ` : ""}LocalForge`;
  const bar = $(".top");
  if (!bar) return;
  const away = busy && !(app.view === "chat" && app.chat === busy);
  const title = { notes: "Notes", settings: "Settings" }[app.view] ?? (plain(app.chat?.title) || "New chat");
  const is = JSON.stringify([title, away && [asks, busy.id], app.update.state === "ready"]);
  if (bar.dataset.is === is) return;
  bar.dataset.is = is;
  fill(bar,
    iconButton("menu", "Projects and chats", () => { app.drawer = true; drawDrawer(); }, { "data-key": "drawer" }),
    h("span.title", null, title),
    away ? h("button.news", { type: "button", onclick: () => openChat(busy.id) }, mark(asks ? "Asks you" : "Working"))
      : app.update.state === "ready" && h("button.news", { type: "button", onclick: () => go("settings", "updates") }, mark("Update ready")),
    iconButton("plus", "New chat (Ctrl N)", startChat, { "data-key": "top-new" }));
}

function drawDrawer() {
  const open = app.drawer && narrow.matches;
  $("#side").classList.toggle("open", open);
  $("#side").inert = narrow.matches && !open;
  $("#shade").hidden = !open;
  $("#main").inert = open;
  if (open) $("#side button")?.focus();
}
function closeDrawer() { app.drawer = false; drawDrawer(); $(".top button")?.focus(); }

// ---- the window --------------------------------------------------------------

function frame() {
  $("#app").replaceChildren(
    h("a.skip", { href: "#main" }, "Skip to the page"),
    h("nav", { id: "side", "aria-label": "Projects and chats" }),
    h("div", { id: "shade", hidden: true, onclick: closeDrawer }),
    h("main", { id: "main", tabindex: -1 }));
  $("#main").addEventListener("scroll", onScroll, { passive: true });
  narrow.addEventListener("change", () => { app.drawer = false; drawDrawer(); });
}

addEventListener("keydown", (e) => {
  if (!app.settings || !app.view || app.view === "welcome") { if (e.key === "Escape") closeMenu(true); return; }
  if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey) {
    if (e.key.toLowerCase() === "n") { e.preventDefault(); startChat(); }
    if (e.key === ",") { e.preventDefault(); go("settings"); }
    if (e.key.toLowerCase() === "k" && finder.isConnected) {
      e.preventDefault();
      if (narrow.matches && !app.drawer) { app.drawer = true; drawDrawer(); }
      finder.focus();
      finder.select();
    }
  }
  if (e.key !== "Escape" || e.isComposing || e.repeat) return;
  if (closeMenu(true)) return;
  if (app.drawer) return closeDrawer();
  if (app.view === "chat" && app.chat?.status && !app.chat.stopping) { e.preventDefault(); stop(app.chat); }
});

// A page that is loaded again loses the question it was asked, so that has to wait for the end of a run.
addEventListener("keydown", (e) => {
  if ((e.key === "F5" || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "r")) && app.settings && running()) e.preventDefault();
});
// The menu of the browser offers the same. For text it stays, because there it copies and pastes.
addEventListener("contextmenu", (e) => {
  if (!e.target.closest?.("input, textarea") && !String(getSelection()).trim()) e.preventDefault();
});

// Somebody may come back after installing something, or after bringing a folder back.
addEventListener("focus", async () => {
  if (!app.settings || !app.view) return;
  if (app.view === "welcome") return welcomeAgain();
  if (app.view === "settings") return settingsAgain();
  if (app.view !== "chat") return;
  if (app.trouble) loadChats();
  else if (lacks.server()) { await know(); drawFacts(); drawModelName(); }
});
// A window that was asleep may show yesterday as today.
document.addEventListener("visibilitychange", () => { if (!document.hidden && app.settings) drawSide(); });

const early = []; // events that came before the settings were here

async function boot() {
  await on((e) => (app.view ? onEvent(e) : early.push(e)));
  const [info, settings] = await Promise.all([call("app_info"), call("get_settings")]);
  app.version = info.version;
  app.settings = settings;
  applyTheme();
  frame();
  if (!settings.project || !settings.model) { go("welcome"); startWelcome(); } else {
    app.chat = newChat();
    go("chat");
    loadChats();
    know().then(() => { drawFacts(); drawModelName(); });
  }
  early.splice(0).forEach(onEvent);
  // The app may have found an update before this window could listen.
  if (settings.auto_update) setTimeout(() => call("check_update").then((u) => {
    if (!u?.state || u.state === "checking") return;
    if (u.state === "ready") speak(`Update ${plain(u.version)} is ready`);
    onEvent({ type: "update", ...u });
  }).catch(() => {}), 1500);
}

boot().then(preview, (e) => {
  app.view = "";
  document.body.classList.add("alone");
  const top = row(emblem(), h("h1", null, "LocalForge could not start"));
  top.classList.add("head");
  const why = row([icon("cross"), "Problem"], h("p.value", { role: "alert" }, e.message), h("div.row-of", null, button("Try again", () => location.reload(), {}, ".main.big")));
  why.classList.add("field", "problem");
  $("#app").replaceChildren(h("main", { id: "main" }, h("div.sheet.welcome", null, top, why)));
});
