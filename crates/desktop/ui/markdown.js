// Simple Markdown, made of nodes. A link stays text, with its real address next to it.

import { h, $, copyButton } from "./dom.js";
import { steady, visible } from "./words.js";
import { typeset } from "./code.js";

const FENCE = /^\s{0,3}(`{3,}|~{3,})\s*([\w+#.-]*)[^`]*$/;
const LIST = /^(\s*)([-*+]|\d{1,9}[.)])(\s+)/;
const RULE = /^\s{0,3}([-*_])(\s*\1){2,}\s*$/;
const TABLE = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)+\|?\s*$/;

/** A heading without the marks that close it. No pattern here, because a long row of them would take seconds. */
function bareEnd(text) {
  let end = text.trimEnd().length;
  while (text[end - 1] === "#") end--;
  return text.slice(0, end).trimEnd();
}

/** Cut a text into blocks. `raw` tells later whether a block is still the same. */
function blocks(src) {
  const lines = src.replace(/\r\n?/g, "\n").split("\n");
  const out = [];
  for (let i = 0; i < lines.length;) {
    if (!lines[i].trim()) { i++; continue; }
    const from = i;
    let m, b;
    if ((m = FENCE.exec(lines[i]))) {
      const end = m[1];
      for (i++; i < lines.length && !(lines[i].trim().startsWith(end) && /^[`~]+$/.test(lines[i].trim())); i++);
      b = { type: "code", lang: m[2], text: lines.slice(from + 1, i).join("\n") };
      i++;
    } else if ((m = /^\s{0,3}(#{1,6})\s+(.*)$/.exec(lines[i]))) {
      b = { type: "heading", level: m[1].length, text: bareEnd(m[2]) };
      i++;
    } else if (RULE.test(lines[i])) {
      b = { type: "rule" };
      i++;
    } else if (/^\s*>/.test(lines[i])) {
      while (i < lines.length && /^\s*>/.test(lines[i])) i++;
      b = { type: "quote", text: lines.slice(from, i).map((l) => l.replace(/^\s*> ?/, "")).join("\n") };
    } else if (lines[i].includes("|") && TABLE.test(lines[i + 1] ?? "")) {
      while (i < lines.length && lines[i].includes("|")) i++;
      const cells = (l) => l.trim().replace(/^\||\|$/g, "").split("|").map((c) => c.trim());
      b = { type: "table", right: cells(lines[from + 1]).map((c) => /^-+:$/.test(c)), head: cells(lines[from]), rows: lines.slice(from + 2, i).map(cells) };
    } else if (LIST.test(lines[i])) {
      const indent = LIST.exec(lines[i])[1].length;
      const items = [];
      for (; i < lines.length; i++) {
        const l = LIST.exec(lines[i]);
        if (l && l[1].length <= indent + 1) items.push([lines[i].slice(l[0].length)]);
        else if (/^\s{2,}\S/.test(lines[i]) || (lines[i].trim() && lines[i - 1].trim())) items.at(-1).push(lines[i].replace(new RegExp(`^\\s{0,${indent + 3}}`), ""));
        else if (!lines[i].trim() && (LIST.test(lines[i + 1] ?? "") || /^\s{2,}\S/.test(lines[i + 1] ?? ""))) items.at(-1).push("");
        else break;
      }
      const start = parseInt(LIST.exec(lines[from])[2], 10);
      b = { type: "list", start: Number.isNaN(start) ? null : start, items: items.map((x) => x.join("\n")) };
    } else {
      for (i++; i < lines.length && lines[i].trim() && !FENCE.test(lines[i]) && !LIST.test(lines[i]) && !/^\s{0,3}(#{1,6}\s|>)/.test(lines[i]); i++);
      b = { type: "text", text: lines.slice(from, i).join("\n") };
    }
    b.raw = `${b.type}\n${lines.slice(from, i).join("\n")}`;
    out.push(b);
  }
  return out;
}

const letter = (c) => c !== undefined && /[\p{L}\p{N}_]/u.test(c);
const address = (text) => h("bdi.addr", null, visible(text));

/** Code, bold, italic, struck out, links. Reads the text once from left to right, so long lines stay quick. */
export function inline(text, depth = 0) {
  const out = [];
  let plain = "";
  const put = (node) => { if (plain) out.push(steady(plain)); plain = ""; out.push(node); };
  const closing = new Map(); // where a mark was not found again, so it is not looked for twice
  const find = (mark, from) => {
    if (closing.get(mark) === -1) return -1;
    const at = text.indexOf(mark, from);
    if (at < 0) closing.set(mark, -1);
    return at;
  };
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "\\" && /[!-/:-@[-`{-~]/.test(text[i + 1] ?? "")) { plain += text[++i]; continue; }
    if (c === "`") {
      let ticks = "`";
      while (text[i + ticks.length] === "`") ticks += "`";
      const end = find(ticks, i + ticks.length);
      if (end > 0) { put(h("code", null, visible(text.slice(i + ticks.length, end).replace(/^ (.+) $/, "$1")))); i = end + ticks.length - 1; continue; }
      plain += ticks;
      i += ticks.length - 1;
      continue;
    }
    if (depth < 5 && (c === "*" || c === "_" || c === "~")) {
      const two = text[i + 1] === c;
      const mark = two ? c + c : c;
      const next = text[i + mark.length];
      const opens = next && !/\s/.test(next) && !(c === "_" && letter(text[i - 1])) && (c !== "~" || two);
      const end = opens ? find(mark, i + mark.length + 1) : -1;
      if (end > 0 && !/\s/.test(text[end - 1]) && !(c === "_" && letter(text[end + mark.length]))) {
        put(h(c === "~" ? "s" : two ? "strong" : "em", null, inline(text.slice(i + mark.length, end), depth + 1)));
        i = end + mark.length - 1;
        continue;
      }
      plain += mark;
      i += mark.length - 1;
      continue;
    }
    if (c === "[" || (c === "!" && text[i + 1] === "[")) {
      const m = /^!?\[([^\]]{0,500})\]\(<?([^)\s>]{1,2000})>?(?:\s+"[^"]*")?\)/.exec(text.slice(i, i + 2600));
      if (m) {
        if (m[1] && m[1] !== m[2]) {
          inline(m[1], depth + 1).forEach((n) => (typeof n === "string" ? (plain += n) : put(n)));
          plain += " (";
          put(address(m[2]));
          plain += ")";
        } else put(address(m[2]));
        i += m[0].length - 1;
        continue;
      }
    }
    if (c === "h" && !letter(text[i - 1]) && /^https?:\/\/[^\s<>)\]]/.test(text.slice(i, i + 9))) {
      const url = /^[^\s<>)\]]+/.exec(text.slice(i, i + 2000))[0].replace(/[.,;:!?'"*_]+$/, "");
      put(address(url));
      i += url.length - 1;
      continue;
    }
    plain += c;
  }
  if (plain) out.push(steady(plain));
  return out;
}

function codeNode(text, lang) {
  const lines = typeset(visible(text).split("\n"), lang);
  const pre = h("pre", null, h("code", null, lines.map((l, i) => (i ? ["\n", l] : l))));
  // Only a box that scrolls sideways has to be reached with the keyboard.
  requestAnimationFrame(() => { if (pre.scrollWidth > pre.clientWidth) pre.tabIndex = 0; });
  return h("div.code", null, pre, copyButton(text, "Copy this code"));
}

const DEEPEST = 6;

function blockNode(b, depth = 0) {
  const inside = (text) => (depth < DEEPEST ? blocks(text).map((x) => blockNode(x, depth + 1)) : [h("p", null, steady(text))]);
  switch (b.type) {
    case "code": return codeNode(b.text, b.lang);
    case "heading": return h(`h${Math.min(b.level + 2, 6)}`, null, inline(b.text));
    case "rule": return h("hr");
    case "quote": return h("blockquote", null, inside(b.text));
    case "table": return h("div.table", { tabindex: 0 }, h("table", null,
      h("thead", null, h("tr", null, b.head.map((c, i) => h("th", { class: b.right[i] && "right" }, inline(c))))),
      h("tbody", null, b.rows.map((r) => h("tr", null, b.head.map((_, i) => h("td", { class: b.right[i] && "right" }, inline(r[i] ?? ""))))))));
    case "list": return h(b.start == null ? "ul" : "ol", { start: b.start > 1 ? b.start : null }, b.items.map((text) => {
      const [start, ...rest] = depth < DEEPEST ? blocks(text) : [{ type: "text", text }];
      return h("li", null, start && (start.type === "text" ? inline(start.text) : blockNode(start, depth + 1)), rest.map((x) => blockNode(x, depth + 1)));
    }));
    default: return h("p", null, inline(b.text));
  }
}

/** Draw a text into `el`, and touch only the blocks that changed since the last time. */
export function draw(el, text) {
  const next = blocks(text);
  const have = el._blocks ?? [];
  next.forEach((b, i) => {
    if (have[i]?.raw === b.raw) { next[i] = have[i]; return; }
    b.node = blockNode(b);
    if (have[i]) have[i].node.replaceWith(b.node);
    else el.append(b.node);
  });
  have.slice(next.length).forEach((b) => b.node.remove());
  el._blocks = next;
}

/** Text that is still being written, with a caret at its end. */
export function drawLive(el, text) {
  $(".caret", el)?.remove();
  draw(el, closeOpen(text));
  let at = el.lastElementChild ?? el;
  while (at.lastElementChild?.matches("p, li, ul, ol, pre, pre > code, blockquote")) at = at.lastElementChild;
  if (at.matches(".code")) at = $("code", at);
  at.append(h("span.caret", { "aria-hidden": "true" }));
}
export function drawDone(el, text) { $(".caret", el)?.remove(); draw(el, text); }

/** Close a mark that is still open in the last line, so half a code word does not flicker. */
function closeOpen(text) {
  if (text.split("\n").filter((l) => /^\s{0,3}(```|~~~)/.test(l)).length % 2) return text;
  const at = text.lastIndexOf("\n") + 1;
  const last = text.slice(at).replace(/[`*_]+$/, "");
  const bare = last.replace(/`[^`]*`/g, "");
  return text.slice(0, at) + last + (bare.includes("`") ? "`" : bare.split("**").length % 2 ? "" : "**");
}
