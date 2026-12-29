// Numbers, times, names and hidden characters, in words for people.

import { h } from "./dom.js";

export const number = (n) => Math.round(n).toLocaleString("en-US");
export const count = (n, one, many = `${one}s`) => `${number(n)} ${n === 1 ? one : many}`;
export const fileSize = (b) => `${(b / 1e9).toFixed(1)} GB`;
export const memory = (b) => (b >= 2 ** 30 || !b ? `${(b / 2 ** 30).toFixed(1)} GB` : `${Math.round(b / 2 ** 20)} MB`);
export const ctxName = (n) => `${Math.round(n / 1024)}K`;
export const clock = (s) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;
export function spell(seconds) {
  const s = Math.max(1, Math.round(seconds));
  return s < 60 ? count(s, "second") : s % 60 ? `${Math.floor(s / 60)} min ${s % 60} s` : `${s / 60} min`;
}

export function dayGroup(ms) {
  const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(ms).setHours(0, 0, 0, 0)) / 864e5);
  return days <= 0 ? "Today" : days === 1 ? "Yesterday" : days < 7 ? "Last seven days" : "Earlier";
}

// ---- characters that cannot be seen ------------------------------------------

// Control characters, marks that turn the direction of a text around, blanks without a width.
const HIDDEN = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u00ad\u034f\u061c\u115f\u1160\u17b4\u17b5\u180b-\u180f\u200b-\u200f\u2028-\u202e\u2060-\u206f\u2800\u3164\ufe00-\ufe0e\ufeff\uffa0\ufff9-\ufffb]|[\u{1d173}-\u{1d17a}\u{e0000}-\u{e0fff}]/gu;
const TURNING = /[\u061c\u200b\u200e\u200f\u202a-\u202e\u2060-\u2069\ufeff\u{e0000}-\u{e0fff}]/gu;

/** Write hidden characters out, so that a command or a path cannot look like another one. */
export const visible = (text) => String(text ?? "").replace(HIDDEN, (c) => `\\u{${c.codePointAt(0).toString(16)}}`);
/** Leave them out, where the text is only a name to click on. */
export const plain = (text) => String(text ?? "").replace(HIDDEN, "");
/** Running text of a model. Emoji and scripts that need joiners keep them, but nothing turns the direction around. */
export const steady = (text) => String(text ?? "").replace(TURNING, "");
/** What a command wrote, without colour codes and without lines that it wrote over. */
export const printed = (text) => visible(String(text ?? "").replace(/\u001b\[[0-9;?]*[A-Za-z]/g, "").split("\n")
  .map((line) => { const l = line.replace(/\r+$/, ""); return l.slice(l.lastIndexOf("\r") + 1); }).join("\n"));

const SIGNS = /(\\u\{[0-9a-f]+\}|\[\d+ times(?: '(?:[^']|\\'){1,12}')?\])/i;
/** Text of a question. The signs for hidden or repeated characters stand out from what is around them. */
export const signed = (text) => visible(text).split(SIGNS).map((part, i) => (i % 2 ? h("mark.sign", null, part) : unbroken(part)));

/** Lines break between words only. A break inside "--check" would read as something else. */
export const unbroken = (text) => text.split(/(\s+)/).map((t) => (t.includes("-") && t.length < 50 ? h("span.whole", null, t) : t));

// ---- names -------------------------------------------------------------------

export const base = (path) => plain(path).split(/[\\/]/).filter(Boolean).at(-1) ?? plain(path);

/** "Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf" reads better as "Muse Glimmer 1.5 30B". Names from Ollama stay as they are. */
export function modelName(raw) {
  const name = base(raw).replace(/\.gguf$/i, "");
  if (name.includes(":")) return name;
  const parts = name.split("-").filter((p) => !/^(i?q\d\w*|int\d+|gguf|b?f16|mxfp4|ud|it)$/i.test(p));
  return parts.join(/[A-Z]/.test(parts[0] ?? "") ? " " : "-") || name;
}
