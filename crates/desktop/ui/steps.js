// The steps of the agent: one line for each, and the details on a click.

import { h, $, fill, icon, mark, link, pulse, slide } from "./dom.js";
import { languageOf, typeset } from "./code.js";
import { clock, count, number, visible, printed, unbroken } from "./words.js";

const VERBS = {
  read_file: ["Reading", "Read"], list_files: ["Listing", "Listed"], search: ["Searching", "Searched"],
  edit_file: ["Editing", "Edited"], run_command: ["Running", "Ran"], code_query: ["Looking up", "Looked up"],
  memory_save: ["Noting", "Noted"], memory_search: ["Recalling", "Recalled"], restore_turn: ["Fetching", "Fetched again"],
};
VERBS.memory_recall = VERBS.memory_search;
const PROSE = new Set(["memory_save", "memory_search", "memory_recall", "restore_turn"]);

// The first line of an output can be a note of the app, such as [exit 1] or [src/a.rs lines 1-20 of 80].
const EXIT = /^\[exit (-?\d+)\]\n?/;
const RANGE = /^\[.* lines (\d+)-(\d+) of (\d+)\]\n?/;

function outcome(item) {
  const out = String(item.output ?? "");
  if (item.state === "declined") return "You said no";
  if (item.state === "cut" || item.state === "running") return "Stopped";
  const exit = EXIT.exec(out)?.[1];
  if (item.state === "failed") return [icon("cross"), exit ? `Failed, exit ${exit}` : "Failed"];
  const lines = out ? out.trimEnd().split("\n").length : 0;
  switch (item.tool) {
    case "read_file": {
      const [, from, to, all] = RANGE.exec(out) ?? [];
      return !all ? "" : from === "1" && to === all ? count(+all, "line") : `Lines ${from} to ${to} of ${all}`;
    }
    case "list_files": return !lines ? "" : out.startsWith("[no") ? "No files" : count(lines, "file");
    case "search": return !lines ? "" : out.startsWith("[no") ? "No matches" : count(lines, "match", "matches");
    case "edit_file": {
      if (!item.diff?.length) return out.startsWith("created") ? "New file" : "";
      const n = (kind) => item.diff.filter((d) => d.kind === kind).length;
      return [n("+") && `${n("+")} added`, n("-") && `${n("-")} removed`].filter(Boolean).join(", ");
    }
    case "run_command": return exit ? `Exit ${exit}` : "";
    default: return "";
  }
}

/** The one line that says why a step failed. */
function trouble(item) {
  const lines = printed(item.output).split("\n").map((l) => l.trim()).filter((l) => l && !EXIT.test(l));
  return (lines.find((l) => /\b(FAILED|failed|error|Error|panicked|not found|denied)\b/.test(l)) ?? lines.at(-1) ?? "").slice(0, 300);
}

// ---- what is inside a step ---------------------------------------------------

const AT_ONCE = 300;
function lines(text, first = null, lang = "") {
  const all = text.split("\n");
  const put = (list) => (first === null ? h("pre", null, list.join("\n"))
    : typeset(list, lang).map((l, i) => h("div.ln", null, h("span", { "aria-hidden": "true" }, String(first + i)), h("span", null, l))));
  const box = h("div", null, put(all.slice(0, AT_ONCE)));
  if (all.length > AT_ONCE) box.append(h("p.more", null, link(`Show all ${number(all.length)} lines`, () => fill(box, put(all)))));
  return box;
}

/** Added lines stand on a tint behind a solid edge, removed ones are quiet behind a dotted edge. Both have their sign. */
const diffLine = (lang) => (d) => h(`div.ln${d.kind === "+" ? ".add" : d.kind === "-" ? ".del" : ""}`, null, h("span", null, d.kind === "-" ? "\u2212" : d.kind), h("span", null, typeset([visible(d.text)], lang)[0]));

function inside(item) {
  const box = h("div.lines", { tabindex: 0, role: "group", "aria-label": "Details" });
  const target = visible(item.target);
  if (target.includes("\n") || target.length > 60) box.append(h("pre.full", null, target));
  if (item.diff?.length) {
    const some = item.diff.slice(0, AT_ONCE), line = diffLine(languageOf(target));
    const diff = h("div.diff", null, some.map(line));
    box.append(diff);
    if (some.length < item.diff.length) diff.append(h("p.more", null, link(`Show all ${number(item.diff.length)} lines`, () => fill(diff, item.diff.map(line)))));
    return box;
  }
  const out = String(item.output ?? "");
  const range = item.tool === "read_file" ? RANGE.exec(out) : null;
  const text = printed(range ? out.slice(range[0].length) : out.replace(EXIT, ""));
  box.append(text.trim() ? lines(text, range ? +range[1] : null, languageOf(target))
    : h("p.quiet", null, { running: "No output yet.", declined: "Nothing was done.", cut: "It was stopped before it ended." }[item.state] ?? "No output."));
  return box;
}

// ---- the line itself ---------------------------------------------------------

export function stepNode(c, item) {
  const name = String(item.tool ?? "").replace(/_/g, " ");
  const [doing, did] = VERBS[item.tool] ?? ["Using", "Used"];
  const live = item.state === "running" && Boolean(c.status); // a run that is over has nothing alive in it
  const asked = live && c.asks.length > 0; // it waits for the answer below
  const verb = asked ? "Asks" : live ? doing : item.state === "declined" || item.never ? "Not done" : did;
  const words = PROSE.has(item.tool) || !VERBS[item.tool];
  const target = visible(item.target);
  // One line is enough for what is over. What runs now is shown in full.
  const text = (VERBS[item.tool] ? "" : `${visible(name)} `) + (live ? (target.length > 600 ? `${target.slice(0, 600)}\u2026` : target) : target.replace(/\s*\n\s*/g, "  ").slice(0, 400));
  const why = item.state === "failed" ? trouble(item) : "";
  const id = `in-${item.id}`;
  const open = c.opened.has(item.id);
  const body = h("div.row.inside", { id, hidden: !open }, h("div.only", null, open && inside(item)));
  const head = h("button.row", { type: "button", "aria-expanded": String(open), "aria-controls": id, "data-key": id, onclick: () => {
    const now = !c.opened.has(item.id);
    if (now) c.opened.add(item.id); else c.opened.delete(item.id);
    head.setAttribute("aria-expanded", String(now));
    if (now) fill(body.firstChild, inside(item));
    slide(body, now, () => fill(body.firstChild));
  } },
  h("span.hang.verb", null, live && !asked ? mark(verb) : verb),
  h("span.only.line", null,
    h(`span.target${words ? "" : ".code-like"}`, null, item.tool === "edit_file" && item.state === "done" ? mark(text) : live ? unbroken(text) : text),
    h("span.result", null, live ? !asked && h("span.timer", { "data-since": (item.since ??= Date.now()) }, clock((Date.now() - item.since) / 1000)) : outcome(item)),
    h("span.sign"), why && h("span.why", null, why)));
  return h(`li.step.is-${item.state === "running" && !live ? "cut" : item.state}`, { "data-verb": live ? null : verb }, head, body, live && !asked && pulse());
}

// ---- a row of steps ----------------------------------------------------------

/** The same verb is said once, for the first of several steps. */
export function sameVerbs(group) {
  let before = null;
  for (const li of group.children) {
    if (li.hidden) continue;
    const same = Boolean(li.dataset.verb) && before?.dataset.verb === li.dataset.verb;
    li.classList.toggle("same", same);
    li.classList.remove("goes-on");
    before?.classList.toggle("goes-on", same); // the line between the two starts at the axis
    before = li;
  }
}

/** A long row of steps shows its end. One click brings back the rest. */
export function foldSteps(group) {
  if (!group.dataset.whole) {
    const steps = [...group.querySelectorAll(".step")];
    const extra = steps.length > 9 ? steps.length - 6 : 0;
    steps.forEach((s, i) => { s.hidden = i < extra; });
    $(".earlier", group)?.remove();
    if (extra) {
      group.prepend(h("li.row.earlier", null, h("div.only", null, link(`Show ${count(extra, "earlier step")}`, () => {
        group.dataset.whole = "1";
        for (const s of group.querySelectorAll(".step")) s.hidden = false;
        $(".earlier", group).remove();
        sameVerbs(group);
        $("button", group).focus();
      }))));
    }
  }
  sameVerbs(group);
}
