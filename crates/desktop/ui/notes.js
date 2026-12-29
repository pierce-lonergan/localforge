// What the agent remembers about a folder.

import { call } from "./backend.js";
import { h, $, fill, icon, row, button, link, inSight, reveal, swap, speak, tell } from "./dom.js";
import { base, count, plain } from "./words.js";
import { inline } from "./markdown.js";
import { app } from "./state.js";

const KINDS = {
  fact: ["Fact", "Something that is true about the project."],
  process: ["Process", "How something is done here."],
  rule: ["Rule", "Something the agent must always keep to."],
  trap: ["Trap", "Something that went wrong before."],
};
const TRUST = { you: "From you", verified: "Checked by the agent", agent: "Written by the agent, not checked", external: "Came from outside text, so it is never a rule" };

/** Underline every place where one of the searched words stands. */
function markWords(el, query) {
  const words = query.toLowerCase().split(/\s+/).filter((w) => w.length > 1);
  if (!words.length) return;
  const texts = [];
  for (const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT); walk.nextNode();) texts.push(walk.currentNode);
  const find = new RegExp(`(${words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|")})`, "i");
  for (const t of texts) {
    const parts = t.data.split(find);
    if (parts.length > 1) t.replaceWith(...parts.map((p, i) => (i % 2 ? h("mark.hit", null, p) : p)));
  }
}

const label = (n) => KINDS[n.kind]?.[0] ?? "Note";

/** A quiet button at the end of a note. The second click of a double click does not count, and
    neither does a key that is held down, because the next button may be there by then. */
function act(word, what, n, run) {
  let busy = false;
  const name = plain(n.content).replace(/[`*\s]+/g, " ").trim();
  return link(word, async (e) => {
    if (busy || e.detail > 1) return;
    busy = true;
    await run();
    busy = false;
  }, {
    "aria-label": `${word}${what}: ${name.length > 80 ? `${name.slice(0, 80)}\u2026` : name}`, "data-key": `note ${n.id}`,
    onkeydown: (e) => { if (e.repeat && e.key === "Enter") e.preventDefault(); },
  });
}

export function noteNode(n, query = "", short = false, forget = null) {
  const body = h("div.body", null, inline(String(n.content ?? "")));
  markWords(body, query);
  const files = (n.files ?? []).map(plain).join(", ");
  const meta = short ? null : h("div.meta", null, h("p", null, n.stale
    ? [h("b", null, "Out of date, not used."), ` ${files || "A file"} has changed since.`]
    : [TRUST[n.trust] ?? plain(n.trust), files && [". Tied to ", h("code", null, files)]]), forget);
  const el = row(label(n), body, meta);
  el.classList.add("note");
  if (n.stale) el.classList.add("stale");
  return el;
}

// A list that is read while a note is being forgotten could still have it.
let changes = Promise.resolve();

export function notesView() {
  const { project } = app.settings;
  const list = h("div", { role: "list" });
  const state = h("p.state", { role: "status" });
  let round = 0, drawn = 0, shown = [], asked = "", wait, kind = "fact";

  const item = (el) => { el.setAttribute("role", "listitem"); return el; };
  const noted = (n) => {
    const el = item(noteNode(n, asked, false, act("Forget", " the note", n, () => change(el, "forget_note", n))));
    return el;
  };
  const forgotten = (n) => {
    const el = item(row(label(n), h("div.meta", null, h("p", null, "Forgotten. New chats will not use it."),
      act("Undo", " and keep the note", n, () => change(el, "restore_note", n)))));
    el.classList.add("note", "forgotten");
    return el;
  };
  /** Is the list here to stay? What is written into it is lost when it is read again. */
  const lasts = () => drawn === round && !adding && find.value.trim() === asked;
  /** Forget a note or take that back, and show in its place what it is now. */
  async function change(el, command, n) {
    const back = command === "restore_note";
    try {
      const done = call(command, { project, id: n.id });
      changes = Promise.allSettled([changes, done]);
      const now = await done;
      speak(back ? "The note is back." : "Forgotten. New chats will not use it.");
      if (!list.isConnected) return;
      if (!el.isConnected || !lasts()) return load();
      shown = shown.filter((x) => x !== n);
      if (back) shown.push(now);
      swap(el, back ? noted(now) : forgotten(n));
      tellCount();
    } catch (e) {
      const failed = back ? "Still forgotten." : "Not forgotten.";
      if (!inSight(el) || !lasts()) return tell(`${failed} ${e.message}`);
      $(".trouble", el)?.remove();
      const trouble = h("p.trouble", { role: "alert" }, h("b", null, failed), ` ${e.message}`);
      el.lastChild.append(trouble);
      reveal(trouble);
    }
  }
  function tellCount() {
    const stale = shown.filter((n) => n.stale).length;
    state.textContent = `${shown.length ? count(shown.length, "note") : "No notes"}${asked ? " found" : ""}${stale ? `, ${stale} out of date` : ""}`;
  }

  const find = h("input.text", { type: "search", placeholder: "Search the notes", "aria-label": "Search the notes", oninput: () => { clearTimeout(wait); wait = setTimeout(load, 180); } });
  /** Fill the list. If the button with the focus is gone, the search field gets it. */
  function draw(...kids) {
    const inside = list.contains(document.activeElement);
    fill(list, kids);
    if (inside && !list.contains(document.activeElement)) find.focus();
  }
  async function load() {
    const mine = ++round, query = find.value.trim();
    try {
      await changes;
      const notes = await call("list_notes", { project, query: query || null });
      if (mine !== round) return;
      [drawn, shown, asked] = [mine, notes, query];
      draw(notes.length || query ? notes.map(noted)
        : Object.values(KINDS).map(([name, what]) => { const el = row(name, h("div.body", null, what)); el.classList.add("note", "sort"); return el; }));
      tally.hidden = !notes.length && !query;
      if (notes.length) tellCount();
      else state.textContent = query ? "Nothing matches. Try another word." : "";
    } catch (e) { if (mine === round) { drawn = mine; tally.hidden = false; draw(); state.textContent = e.message; } }
  }

  const tally = row("", h("div.tally", null, state, h("div.find", null, icon("search"), find)));
  const said = h("p.state", { role: "status" });
  const text = h("textarea.text", { rows: 1, "aria-label": "Text of the note", placeholder: KINDS.fact[1], onkeydown: (e) => { if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); if (!e.repeat) add(); } } });
  let adding = false;
  async function add() {
    const words = text.value.trim();
    if (!words) return text.focus();
    if (adding) return;
    adding = true;
    try {
      const { redacted } = await call("add_note", { project, kind, text: words });
      text.value = find.value = "";
      said.textContent = redacted ? "Saved. A part that looked like a password or key was left out." : "Saved.";
      load();
    } catch (e) { said.textContent = e.message; }
    adding = false;
  }
  const kinds = h("fieldset.kinds", null, h("legend.sr", null, "Kind of note"), Object.entries(KINDS).map(([k, [name, what]]) =>
    h("label", { title: what }, h("input", { type: "radio", name: "kind", checked: k === kind, onchange: () => { kind = k; text.placeholder = what; } }), name)));
  const fresh = row("New", text, h("div.row-of", null, kinds, said, button("Add note", add)));
  fresh.classList.add("new-note");
  load();
  return [h("div.sheet.leaf", null,
    row("", h("header", null, h("h1", { tabindex: -1 }, "Notes"), h("p", null, `What the agent remembers about ${base(project)}. The notes stay on this computer, outside the folder.`))),
    fresh, tally, list)];
}
