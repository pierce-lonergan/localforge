// The conversation: what is said, what is going on, the line to write on, and the events of a run.

import { call } from "./backend.js";
import { h, $, fill, icon, row, mark, pulse, button, link, copyButton, speak, tell, localId, openMenu, closeMenu, entry } from "./dom.js";
import { base, clock, count, fileSize, modelName, number, plain, spell } from "./words.js";
import { draw, drawLive, drawDone } from "./markdown.js";
import { app, newChat, running, currentModel, remember, recall, save, plan, fitWords, know, lacks, takeDraft } from "./state.js";
import { stepNode, foldSteps, sameVerbs } from "./steps.js";
import { askNode } from "./ask.js";
import { noteNode } from "./notes.js";
import { go, openChat, loadChats, chooseFolder, drawSide, drawTop, drawUpdates } from "./app.js";

let view = null; // the parts of the open chat that change while a run goes on
export const leaveChat = () => { view = null; };
const main = () => $("#main");

// ---- items -------------------------------------------------------------------

const PART = 120; // a very long chat shows its end, and the rest on a click

function itemNode(c, item) {
  switch (item.type) {
    case "user": return userNode(item.text);
    case "text": { const el = h("div.prose"); draw(el, item.text ?? ""); return said(el); }
    case "tool": return stepNode(c, item);
    case "end": return endNode(c, item);
    case "halt": return named("end", row("Stopped", h("p", null, "You stopped this. Changes made so far are still in the folder.")));
    case "problem": return problemNode(c, item);
    default: return named("notice", row("", plain(item.text)));
  }
}
const named = (name, el) => { el.classList.add(name); return el; };
const said = (el) => named("said", row("", el));

const sizeOf = (text) => (text.length <= 110 && !text.includes("\n") ? "size-l" : text.length <= 300 && text.split("\n").length < 5 ? "size-m" : "size-s");

/** Your request is the headline. In a long one the first sentence leads and the rest follows as text. */
function userNode(raw) {
  const text = plain(raw).trim();
  const size = sizeOf(text);
  const lead = size === "size-s" ? /^(?:.{12,170}?[.?!:](?=\s)|.{1,170}(?=\n))/.exec(text)?.[0] : null;
  const rest = lead ? h("div.rest", null, text.slice(lead.length).trimStart()) : null;
  const el = row("You", h(`h2.${lead ? "size-m" : size}`, null, lead ?? text), rest);
  if (rest && (text.length > 1200 || text.split("\n").length > 14)) {
    rest.classList.add("short");
    const more = link("Show all of it", () => {
      const short = rest.classList.toggle("short");
      more.textContent = short ? "Show all of it" : "Show less";
      more.setAttribute("aria-expanded", String(!short));
    }, { "aria-expanded": "false" });
    rest.after(more);
  }
  return named("ask-user", el);
}

function endNode(c, { totals, id }) {
  const t = { steps: 0, seconds: 0, ...totals };
  const at = c.items.findIndex((i) => i.id === id);
  const reply = c.items.slice(0, at < 0 ? undefined : at).findLast((i) => i.type === "text");
  const words = [
    `${count(t.steps, "step")} in ${spell(t.seconds)}.`,
    t.prompt > 0 && `Read ${count(t.prompt, "token")}, ${Math.min(100, Math.round((100 * t.cached) / t.prompt))}% from cache.`,
    t.output > 0 && `Wrote ${number(t.output)}.`,
    t.cleanups > 0 && `Made room ${count(t.cleanups, "time")}.`,
  ].filter(Boolean).join(" ");
  return named("end", row("Done", h("p", null, h("span", null, words), reply && copyButton(reply.text, "Copy the answer"))));
}

/** The end of a run that broke. It is over and wants nothing, so it has no accent and no question. */
function problemNode(c, item) {
  const last = c.items.findLast((i) => i.type === "user");
  // A model that did not fit will not fit the next time either, so another one comes first.
  const model = !currentModel()?.url && /\b(memory|model)\b/i.test(`${item.text} ${item.hint ?? ""}`);
  const again = last && (model ? link : button)("Try again", () => retry(c), { "data-key": "retry" });
  const el = row([icon("cross"), "Failed"], h("h3", null, plain(item.text)), item.hint && h("p.plain", null, plain(item.hint)),
    h("div.buttons", null, model && button("Choose another model", (e) => modelMenu(e.currentTarget), { "data-key": "other-model", "aria-haspopup": "menu", "aria-expanded": "false" }), again, link("Open settings", () => go("settings", "model"))));
  el.setAttribute("role", "alert");
  return named("problem", el);
}

/** Put one item on the page, or replace the node it already has. */
function place(c, item) {
  const { log, nodes } = view;
  const old = nodes.get(item.id);
  if (!old && c.items.indexOf(item) < view.from) return; // it is in the part that is not shown
  const node = itemNode(c, item);
  if (!old && view.ready && item.type !== "user") node.classList.add("arrives");
  nodes.set(item.id, node);
  if (old?.isConnected) {
    const focused = old.contains(document.activeElement);
    node.hidden = old.hidden;
    old.replaceWith(node);
    if (node.matches(".step")) sameVerbs(node.parentElement);
    if (focused) $("button", node)?.focus({ preventScroll: true });
  } else if (item.type === "tool") {
    let group = log.lastElementChild;
    if (!group?.matches(".steps")) log.append((group = h("ol.steps")));
    group.append(node);
    foldSteps(group);
  } else if (item.type === "notice" && c.live?.el?.isConnected) c.live.el.before(node); // the text goes on below it
  else log.append(node);
}

// ---- the page of a conversation ----------------------------------------------

export function chatView() {
  const c = app.chat;
  view = { c, log: null, tail: h("div.tail"), nodes: new Map(), stick: true, from: 0 };
  if (!c.items.length && !c.status) return [blankSheet(c)];
  const me = view;
  me.log = h("div.log", { role: "log", "aria-label": "Conversation", "aria-live": "off" });
  me.from = Math.max(0, c.items.length - PART - c.shown);
  if (me.from) me.log.append(named("before", row("", link(`Show ${count(Math.min(me.from, 200), "earlier entry", "earlier entries")}`, () => showEarlier(c)))));
  c.items.slice(me.from).forEach((i) => place(c, i));
  if (c.live) startLive(c);
  me.dock = h("div.sheet.dock", null, h("div.elsewhere"), writeRow(c, "What next?"), h("div.row.foot", null, h("div.only", null,
    h("button.model", { type: "button", title: "Change the model", "data-key": "model", "aria-haspopup": "menu", "aria-expanded": "false", onclick: (e) => modelMenu(e.currentTarget) }),
    h("span.usage"), h("span.hint"))));
  return [h("div.sheet.doc", null, h("h1.sr", null, plain(c.title) || "Chat"), me.log, me.tail), me.dock];
}

/** Fill in what changes, once the page stands. */
export function chatReady() {
  const me = view, { c } = me;
  drawFacts();
  drawTail(c);
  drawDock(c);
  me.ready = true; // from here on, what is added is new
  if (me.log) requestAnimationFrame(() => {
    if (view !== me) return;
    // A chat that is over opens at its last request, like a page that was left open there.
    const last = [...me.log.querySelectorAll(".ask-user")].at(-1);
    if (!c.status && last && last !== me.log.firstElementChild) last.scrollIntoView();
    else follow();
    onScroll();
  });
}

/** Bring back older entries, and keep the ones in view where they are. */
function showEarlier(c) {
  const m = main();
  const below = m.scrollHeight - m.scrollTop;
  c.shown += 200;
  go("chat");
  requestAnimationFrame(() => requestAnimationFrame(() => {
    m.scrollTop = m.scrollHeight - below;
    $(".before button, .log button")?.focus({ preventScroll: true });
  }));
}

function follow() {
  if (!view?.dock || !view.stick) return;
  const m = main(), card = $(".card:not(.loading)", view.tail);
  m.scrollTop = m.scrollHeight;
  if (!card || card === view.card) return;
  // A question that is taller than the window is shown from its beginning, so nothing of it is passed over.
  view.card = card;
  const lid = $(".top").offsetHeight + 12, { top } = card.getBoundingClientRect();
  if (top < lid) m.scrollTop -= lid - top;
}
export function onScroll() {
  if (!view?.dock) return;
  const m = main();
  view.stick = m.scrollHeight - m.scrollTop - m.clientHeight < 40;
  drawHint(view.c);
}

function startLive(c) {
  if (view?.c !== c || !view.log) return;
  const prose = h("div.prose", { "aria-busy": "true" });
  c.live.prose = prose;
  c.live.el = said(prose);
  view.log.append(c.live.el);
  drawLive(prose, c.live.text);
}

// ---- the page of a new chat: the request is written at the size it will be read ----

function blankSheet(c) {
  if (app.trouble) {
    return h("div.sheet.leaf", null, named("problem", row([icon("cross"), "Not open"], h("h1", null, "This folder cannot be opened"), h("p.plain", { role: "alert" }, app.trouble),
      h("div.buttons", null, button("Open another folder", chooseFolder, {}, ".main"), button("Try again", loadChats)))));
  }
  view.facts = h("div.facts");
  return h("div.sheet.blank", null, h("h1.sr", null, "New chat"), writeRow(c, "What needs doing?"), h("div.elsewhere"), view.facts);
}

const IDEAS = ["Explain how this project is laid out", "Find a failing test and fix it", "Look for code that has no tests"];

/** What there is to know before the first word: where it starts from, and with what. */
export async function drawFacts() {
  const box = view?.facts;
  if (!box) return;
  const { c } = view;
  const s = app.settings;
  const use = (text) => () => { const el = $("#message"); el.value = text; el.dispatchEvent(new Event("input")); el.focus(); };
  const last = app.chats[0];
  const notes = h("p", null, "\u00a0"), about = h("p.soft", null, "\u00a0");
  const first = lacks.server() && row("First", h("p", null, "The program that runs the model, llama-server, was not found. ", link("See what to do", () => go("settings", "server"), { "data-key": "first" })));
  first && first.classList.add("first");
  fill(box, first,
    row("For example", h("ul.ideas", null, IDEAS.map((t) => h("li", null, link(t, use(t)))))),
    last && row("Last time", h("p", null, link(plain(last.title) || "Untitled", () => openChat(last.id), { "data-key": "last" }))),
    row("Notes", notes),
    row("Model", h("button.model", { type: "button", title: "Change the model", "data-key": "model", "aria-haspopup": "menu", "aria-expanded": "false", onclick: (e) => modelMenu(e.currentTarget) }), about),
    row("Asks first", h("p.soft", null, "Before every command, and before it changes a file that other programs act on.")));
  drawModelName();
  call("list_notes", { project: c.project, query: null }).then((all) => {
    const ready = all.filter((n) => !n.stale).length;
    fill(notes, ready ? link(`${count(ready, "note")} about this folder`, () => go("notes")) : h("span.soft", null, "None yet. The agent writes some while it works, and you can too."));
  }, (e) => fill(notes, h("span.soft", null, e.message)));
  if (s.model?.url) return void fill(about, `Runs on the server at ${plain(s.model.url)}`);
  if (s.model?.file && app.system) { const p = await plan(s.model.file); about.textContent = fitWords(p); }
}

// ---- what is going on now, at the end of the text ----------------------------

/** The verb, and what it is about. */
function doing(c) {
  if (c.status !== "reading") return DOING[c.status] ?? ["Working", ""];
  return ["Reading", c.items.at(-1)?.type === "tool" ? "what came back" : c.items.filter((i) => i.type === "user").length > 1 ? "the conversation so far" : "your request"];
}
const DOING = {
  starting: ["Starting", ""], loading_model: ["Loading", "the model"], 
  writing: ["Writing", "the reply"], tool: ["Working", ""], waiting: ["Waiting", "for its question to arrive"],
};

function drawTail(c) {
  if (view?.c !== c || !view.log) return;
  const { tail } = view;
  const ask = c.asks[0];
  const busy = c.items.some((i) => i.type === "tool" && i.state === "running");
  const quiet = !c.status || (c.status === "writing" && c.live) || (c.status === "tool" && busy);
  const key = ask ? `ask ${ask.ask}` : c.status === "loading_model" ? "loading" : quiet ? "" : c.status;
  if (tail.dataset.key === key) { const t = $(".timer", tail); if (t) t.dataset.since = c.since; return; }
  const focused = tail.contains(document.activeElement);
  tail.dataset.key = key;
  if (ask) fill(tail, askNode(c.project, ask, () => answered(c, ask.ask)));
  else if (key === "loading") fill(tail, loadingNode(c));
  else {
    const [verb, what] = doing(c);
    const now = key && named("now", row(mark(verb), h("span.what", null, what), timer(c.since)));
    now && now.append(pulse());
    fill(tail, now);
  }
  if (focused) $("#message")?.focus({ preventScroll: true });
}
const timer = (since) => h("span.timer", { "data-since": since }, clock((Date.now() - since) / 1000));

function loadingNode(c) {
  const model = currentModel();
  const last = Number(recall(`load ${model?.key}`)) || 0;
  const size = app.models?.find((m) => m.path === model?.path)?.size;
  const box = h("section.card.loading", { "aria-label": "Loading the model", "data-last": last || null }, row(mark("Loading"),
    h("h3", null, "Putting the model into memory"),
    h("p.plain", null, `${model?.name ?? "The model"}${size ? `, ${fileSize(size)}` : ""}. This happens after a start and after a change of model. Then your request goes out by itself.`),
    h(`div.track${last ? ".known" : ""}`, { "aria-hidden": "true" }, last ? h("div.fill") : pulse()),
    h("div.scale", null, h("b", null, timer(c.since), h("span.over", null, " so far")), h("span", null, last ? `Last time it took ${clock(last)}` : "The first time can take a few minutes"))));
  measure(box);
  call("list_notes", { project: c.project, query: null }).then((all) => {
    const notes = all.filter((n) => !n.stale && n.trust !== "external").slice(0, 2);
    if (notes.length) box.append(h("div.meanwhile", null, row("", h("p", null, `Meanwhile, this is what it remembers about ${base(c.project)}.`)), notes.map((n) => noteNode(n, "", true))));
    follow();
  }, () => {});
  return box;
}

// Once a second, and only while something runs: move the clocks on.
function tick() {
  for (const el of document.querySelectorAll(".timer[data-since]")) el.textContent = clock(Math.max(0, (Date.now() - Number(el.dataset.since)) / 1000));
  measure($(".loading"));
}
/** How far it is, compared with last time. Once it takes longer, nobody knows, and the bar says so. */
function measure(box) {
  const last = Number(box?.dataset.last);
  if (!last || $(".pulse", box)) return;
  const s = (Date.now() - Number($(".timer", box).dataset.since)) / 1000;
  $(".fill", box).style.width = `${Math.min(100, (100 * s) / last)}%`;
  if (s <= last) return;
  $(".over", box).textContent = " so far, longer than last time";
  $(".track", box).classList.remove("known");
  fill($(".track", box), pulse());
}
setInterval(() => { if (!document.hidden && running()) tick(); }, 1000);

// ---- the line to write on ----------------------------------------------------

function writeRow(c, placeholder) {
  const box = h("textarea.say", { id: "message", rows: 1, "aria-label": "Your request", spellcheck: "true", "data-key": "message", placeholder });
  box.value = c.draft ||= takeDraft(c);
  const size = () => { if (!view?.dock) box.className = `say ${sizeOf(box.value)}`; };
  const submit = () => {
    const text = box.value.trim();
    if (!text) return box.focus({ preventScroll: true });
    const busy = running();
    if (busy) return refuse(c, busy !== c ? "One task at a time. Your text stays here until the other one is done." : c.asks.length ? "It waits for your answer above. Your text stays here until the task is done." : "It is still working. Your text stays here until it is done.", true);
    box.value = c.draft = "";
    send(c, text);
  };
  box.addEventListener("input", () => { c.draft = box.value; size(); if (c.refused) refuse(c, ""); drawGo(c); });
  box.addEventListener("keydown", (e) => { if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); if (!e.repeat) submit(); } });
  const el = named("write", row("You", box, h("span.go")));
  el._submit = submit;
  el._placeholder = placeholder;
  queueMicrotask(size);
  return h("div", null, h("div.refused"), el);
}

/** Say why a text was not sent, right where it was written. */
function refuse(c, text, busy = false) {
  c.refused = text;
  c.tooSoon = busy; // only true while something works
  if (view?.c !== c || !$(".refused")) return;
  fill($(".refused"), text && row([icon("cross"), "Not sent"], h("p", { role: "alert" }, text)));
}

function drawGo(c) {
  const el = $(".write");
  if (view?.c !== c || !el) return;
  const box = $("#message", el), slot = $(".go", el), busy = running(), mine = busy === c;
  const asked = c.asks.length > 0;
  el.closest(".dock")?.classList.toggle("asked", asked);
  box.placeholder = asked ? "It waits for your answer above" : mine ? "You can write ahead" : el._placeholder;
  const want = mine ? (c.stopping ? "stopping" : "stop") : "send";
  if (slot.dataset.is !== want) {
    if (slot.dataset.is) slot.dataset.changed = Date.now();
    slot.dataset.is = want;
    fill(slot, mine ? h("button.btn", { type: "button", "data-key": "go", disabled: c.stopping, title: c.stopping ? "It stops after the current step" : "Stop (Esc)", onclick: () => { if (Date.now() - c.began > 500) stop(c); } }, icon("stop"), c.stopping ? "Stopping" : "Stop")
      : h("button.btn.main", { type: "button", "data-key": "go", title: "Send (Enter)",
        // The second half of a double click on Stop must not send what was written ahead.
        onclick: () => { if (Date.now() - (slot.dataset.changed ?? 0) > 500) el._submit(); } }, "Send", icon("enter")));
  }
  if (!mine) $(".btn", slot).disabled = !box.value.trim() || Boolean(busy);
}

function drawDock(c) {
  if (view?.c !== c) return;
  const busy = running();
  const other = $(".elsewhere");
  const key = busy && busy !== c ? `${busy.id} ${busy.asks.length > 0} ${busy.title}` : "";
  if (other && other.dataset.key !== key) {
    other.dataset.key = key;
    fill(other, key && named("now", row(mark(busy.asks.length ? "Asks you" : "Working"), h("span.what", null, `${plain(busy.title) || "Another chat"} in ${base(busy.project)}`), link("Go there", () => openChat(busy.id)))));
  }
  const u = c.usage;
  const usage = $(".usage");
  if (u?.window && usage) {
    const part = Math.round((100 * u.prompt) / u.window);
    const bar = h("i");
    bar.style.width = `${Math.min(part, 100)}%`;
    fill(usage, h("span.meter", { "aria-hidden": "true" }, bar), `Context ${part}% used`);
    usage.title = `${number(u.prompt)} of ${number(u.window)} tokens. Old output is cleaned up before it gets full.`;
  }
  refuse(c, c.tooSoon && !busy ? "" : c.refused, c.tooSoon && Boolean(busy));
  drawModelName();
  drawGo(c);
  drawHint(c);
}

function drawHint(c) {
  const hint = $(".hint");
  if (view?.c !== c || !hint) return;
  const mine = running() === c;
  const asked = mine && c.asks.length > 0, loading = mine && c.status === "loading_model";
  const is = `${view.stick} ${mine && doing(c).join()} ${asked} ${c.began}`;
  if (hint.dataset.is === is) return;
  hint.dataset.is = is;
  fill(hint, !view.stick ? [mine && c.status !== "starting" && h("span", null, asked ? mark("Asks you") : doing(c).join(" ")), h("button.link", { type: "button", "data-key": "latest", onclick: () => { view.stick = true; follow(); drawHint(c); $("#message").focus({ preventScroll: true }); } }, "Go to the latest")]
    : asked ? [h("span", null, "Shift Tab to answer"), h("span", null, "Esc stops the task")]
    : mine ? [!loading && h("span", null, timer(c.began), " so far"), h("span", null, "Esc stops")] : "Shift Enter for a new line");
}

export function drawModelName() {
  const el = view && $(".model");
  if (el) fill(el, h("span", null, currentModel()?.name ?? "No model"), icon("down"));
}

/** Change the model without leaving the chat. */
async function modelMenu(anchor) {
  if (closeMenu(true)) return;
  if (!app.models) await know();
  if (!anchor.isConnected && !$(`[data-key="${anchor.dataset.key}"]`)) return; // the page was left in the meantime
  const now = app.settings.model;
  const pick = (path) => async () => { if (path !== now?.file) { save({ model: { file: path } }).then(redrawModel); redrawModel(); } };
  const rows = app.models.map((m) => {
    const el = entry(modelName(m.name), "\u00a0", m.path === now?.file, pick(m.path));
    plan(m.path).then((p) => { $("small", el).textContent = fitWords(p); });
    return el;
  });
  openMenu(anchor, "Model", [running() && h("p", null, "From the next request on"), rows, now?.url && entry(currentModel().name, now.url, true, () => {}),
    h("hr"), entry("Model settings", null, null, () => go("settings", "model"))]);
}
function redrawModel() { drawModelName(); drawFacts(); }

// ---- runs --------------------------------------------------------------------

export async function send(c, text) {
  if (running()) return;
  if (c.live) closeLive(c);
  for (const i of c.items) if (i.state === "running") i.state = "cut"; // left over from an earlier run
  const mine = { id: localId(), type: "user", text, mine: true };
  c.items.push(mine);
  c.title ||= text.split("\n")[0].slice(0, 80);
  c.status = "starting";
  c.since = c.began = Date.now();
  c.refused = "";
  c.over = c.stopping = false;
  if (!c.id) app.pending = c;
  redraw(c);
  try {
    const { chat } = await call("send", { project: c.project, chat: c.id, text });
    adopt(c, chat);
    if (c.stopping) stop(c); // Stop was pressed before the chat had a name
    loadChats();
  } catch (e) {
    // The run never began, so the text goes back to where it was written.
    if (app.pending === c) app.pending = null;
    c.status = null;
    c.stopping = false;
    c.items = c.items.filter((i) => i !== mine);
    c.draft = c.draft ? `${text}\n\n${c.draft}` : text;
    c.refused = e.message;
    redraw(c);
    if (app.chat !== c) tell(e.message);
  }
}

/** Send the last request again. If nothing came back the first time, it is not shown twice. */
function retry(c) {
  if (running()) return;
  const at = c.items.findLastIndex((i) => i.type === "user");
  const { text } = c.items[at];
  const rest = c.items.slice(at + 1).filter((i) => i.type !== "problem");
  c.items = [...c.items.slice(0, rest.length ? at + 1 : at), ...rest];
  send(c, text);
}

function redraw(c) {
  if (app.view === "chat" && app.chat === c) go("chat");
  else { drawSide(); drawTop(); }
}

function adopt(c, id) {
  if (c.id === id) return;
  c.id = id;
  app.open.set(id, c);
  if (app.pending === c) app.pending = null;
  drawSide();
}

export async function stop(c) {
  c.stopping = true;
  drawGo(c);
  if (!c.id) return; // `send` stops it as soon as the chat has a name
  try { await call("stop", { chat: c.id }); } catch (e) { tell(e.message); c.stopping = false; drawGo(c); return; }
  setTimeout(() => { if (c.stopping && c.status) { c.stopping = false; drawGo(c); } }, 5000);
}

const settled = new Set(); // questions that have an answer, should one arrive late
function answered(c, ask) {
  settled.add(ask);
  if (!c.asks.some((a) => a.ask === ask)) return;
  c.asks = c.asks.filter((a) => a.ask !== ask);
  if (c.status === "waiting" && !c.asks.length) { c.status = "tool"; c.since = Date.now(); }
  afterAsk(c);
  drawAll(c);
}

/** A running step says "Asks" while the question is open. */
function afterAsk(c) {
  const item = c.items.findLast((i) => i.type === "tool" && i.state === "running");
  if (!item) return;
  if (!c.asks.length) item.since = Date.now();
  if (view?.c === c && view.log) place(c, item);
}

/** The text so far becomes an item of its own, because something else comes after it. */
function closeLive(c, item = null) {
  const { live } = c;
  c.live = null;
  if (!live) return;
  if (!item) c.items.push((item = { id: localId(), type: "text", text: live.text, loose: true }));
  if (view?.c !== c) return;
  if (!live.el?.isConnected) return place(c, item);
  drawDone(live.prose, item.text);
  live.prose.removeAttribute("aria-busy");
  view.nodes.set(item.id, live.el);
}

/** Text arrives in small bits, often many at a time. Draw them together. */
let drawing = 0;
function drawSoon(c) {
  drawing ||= setTimeout(() => { drawing = 0; if (view?.c === c && c.live?.el) { drawLive(c.live.prose, c.live.text); follow(); } }, 30);
}

// ---- events ------------------------------------------------------------------

function chatOf(e) {
  const known = app.open.get(e.chat);
  if (known) return known;
  // The first events of a new chat can be faster than the answer to `send`.
  if (app.pending && !app.chats.some((x) => x.id === e.chat)) { const c = app.pending; adopt(c, e.chat); return c; }
  // A run that began before this window was loaded. Its start is fetched when the chat is opened.
  const c = { ...newChat(e.project), id: e.chat, title: app.chats.find((x) => x.id === e.chat)?.title ?? "", partial: true, began: Date.now() };
  app.open.set(e.chat, c);
  return c;
}

function drawAll(c) {
  // The page of a new chat turns into a conversation with the first thing that happens in it.
  if (view?.c === c && !view.log && (c.items.length || c.status)) return go("chat");
  drawTail(c);
  if (view) drawDock(view.c); // it also says what goes on in another chat
  drawSide();
  drawTop();
  if (view?.c === c) follow();
}

export function onEvent(e) {
  if (e?.type === "update") { if (e.state) app.update = e; drawSide(); drawTop(); drawUpdates(); return; }
  if (!e?.chat) return;
  const c = chatOf(e);
  // What is still on its way when a run has ended must not make it look alive again.
  if (c.over && ["delta", "ask", "done", "error", "stopped"].includes(e.type)) return;

  switch (e.type) {
    case "status": {
      const next = e.state === "idle" ? null : e.state;
      if (c.over && next) return;
      if (c.status === "loading_model" && next && next !== c.status && Date.now() - c.since > 2000) remember(`load ${currentModel()?.key}`, Math.round((Date.now() - c.since) / 1000));
      if (next === c.status) return drawTail(c);
      c.since = Date.now() - (e.seconds ?? 0) * 1000;
      if (next === "loading_model") speak("Loading the model");
      c.status = next;
      if (!next) {
        // The end follows. A step whose question is still open did not run.
        if (c.asks.length) c.items.forEach((i) => { if (i.state === "running") i.never = true; });
        c.asks = [];
        c.stopping = false;
        closeLive(c);
        if (view?.c === c && view.log) c.items.forEach((i) => { if (i.state === "running") place(c, i); });
      }
      break;
    }
    case "delta":
      if (!e.text) return;
      if (!c.live) {
        c.live = { text: "" };
        if (c.status !== "writing" && !c.asks.length) { c.status = "writing"; c.since = Date.now(); }
        startLive(c);
        drawAll(c);
      }
      c.live.text += e.text;
      if (view?.c === c) drawSoon(c);
      return;
    case "item": takeItem(c, e.item); break;
    case "ask":
      if (settled.has(e.ask) || c.asks.some((a) => a.ask === e.ask)) return;
      c.asks.push(e);
      c.status ??= "waiting";
      afterAsk(c);
      speak(`${e.kind === "edit" ? `LocalForge asks to change ${plain(e.path)}.` : "LocalForge asks to run a command."} Shift and Tab lead to the answers.`);
      break;
    case "answered": settled.add(e.ask); answered(c, e.ask); return;
    case "usage": c.usage = e; break;
    case "done": end(c, { type: "end", totals: e.totals }); speak("Done"); break;
    case "error": end(c, { type: "problem", text: e.text, hint: e.hint }); break;
    case "stopped": end(c, { type: "halt" }); speak("Stopped"); break;
    default: return;
  }
  drawAll(c);
}

function takeItem(c, item) {
  if (!item?.id || (c.over && item.state === "running")) return;
  if (item.type !== "tool") item = { ...item, text: String(item.text ?? "") };
  if (item.state === "running") c.status ??= "tool";
  const here = view?.c === c && view.log;
  const at = c.items.findIndex((i) => i.id === item.id || (item.type === "user" && i.mine && i.text === item.text));
  if (at >= 0) {
    const before = c.items[at];
    if (before.state && before.state !== "running" && item.state === "running") return; // it is over, this one is late
    c.items[at] = { since: before.since, ...item };
    if (here) { if (before.id !== item.id) view.nodes.set(item.id, view.nodes.get(before.id)); place(c, c.items[at]); }
    return;
  }
  if (item.type === "text") {
    if (c.live) { c.items.push(item); closeLive(c, item); } else {
      // The bits of this text may have been closed early by a step that came before it.
      const loose = c.items.findLastIndex((i) => i.loose && i.text.trim() && item.text && (item.text.startsWith(i.text.trimEnd()) || i.text.startsWith(item.text)));
      if (loose >= 0) {
        if (here) view.nodes.set(item.id, view.nodes.get(c.items[loose].id));
        c.items[loose] = item;
      } else c.items.push(item);
      if (here) place(c, item);
    }
    speak(plain(item.text).slice(0, 400));
    return;
  }
  if (c.live && item.type !== "notice") closeLive(c);
  c.items.push(item);
  if (here) place(c, item);
}

function end(c, item) {
  closeLive(c);
  const here = view?.c === c && view.log;
  for (const i of c.items) {
    if (i.type !== "tool" || i.state !== "running") continue;
    i.never ||= c.asks.length > 0; // the question was still open, so it did not run
    i.state = item.type === "end" ? "done" : "cut";
    if (here) place(c, i);
  }
  c.items.push((item = { id: localId(), ...item }));
  c.status = null;
  c.asks = [];
  c.stopping = false;
  c.over = true;
  if (here) place(c, item);
  // Stop was pressed with the keyboard or the mouse, and that button is gone now.
  if (here && document.activeElement === document.body && !String(getSelection())) $("#message").focus({ preventScroll: true });
  loadChats();
}
