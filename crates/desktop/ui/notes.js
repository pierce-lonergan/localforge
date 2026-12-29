// What the agent remembers about a folder.

import { call } from "./backend.js";
import { h, fill, icon, row, button } from "./dom.js";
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

export function noteNode(n, query = "", short = false) {
  const body = h("div.body", null, inline(String(n.content ?? "")));
  markWords(body, query);
  const files = (n.files ?? []).map(plain).join(", ");
  const meta = short ? null : h("p.meta", null, n.stale
    ? [h("b", null, "Out of date, not used."), ` ${files || "A file"} has changed since.`]
    : [TRUST[n.trust] ?? plain(n.trust), files && [". Tied to ", h("code", null, files)]]);
  const el = row(KINDS[n.kind]?.[0] ?? "Note", body, meta);
  el.classList.add("note");
  if (n.stale) el.classList.add("stale");
  return el;
}

export function notesView() {
  const { project } = app.settings;
  const list = h("div", { role: "list" });
  const state = h("p.state", { role: "status" });
  let round = 0, wait, kind = "fact";
  const find = h("input.text", { type: "search", placeholder: "Search the notes", "aria-label": "Search the notes", oninput: () => { clearTimeout(wait); wait = setTimeout(load, 180); } });
  async function load() {
    const mine = ++round, query = find.value.trim();
    try {
      const notes = await call("list_notes", { project, query: query || null });
      if (mine !== round) return;
      const stale = notes.filter((n) => n.stale).length;
      fill(list, notes.length || query ? notes.map((n) => { const el = noteNode(n, query); el.setAttribute("role", "listitem"); return el; })
        : Object.values(KINDS).map(([name, what]) => { const el = row(name, h("div.body", null, what)); el.classList.add("note", "sort"); return el; }));
      tally.hidden = !notes.length && !query;
      state.textContent = !notes.length ? (query ? "Nothing matches. Try another word." : "")
        : `${count(notes.length, "note")}${query ? " found" : ""}${stale ? `, ${stale} out of date` : ""}`;
    } catch (e) { if (mine === round) { fill(list); tally.hidden = false; state.textContent = e.message; } }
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
