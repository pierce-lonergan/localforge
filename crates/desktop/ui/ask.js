// The question before something risky. It must be hard to answer by accident and easy to read.

import { call } from "./backend.js";
import { h, $, icon, mark, row, button } from "./dom.js";
import { base, number, signed } from "./words.js";

const ARMED_AFTER = 500;

/** `onanswer` is told once the app has taken the answer. */
export function askNode(project, ask, onanswer) {
  const edit = ask.kind === "edit";
  const blank = !String(ask.text ?? "").trim();
  const locked = blank && !edit; // nobody can say yes to a command that is not there
  let since = performance.now(), sent = false, seen = false, early = false, waking;

  // Both buttons look the same on purpose. Nothing here should pull towards yes.
  const yes = button(edit ? "Make this edit" : "Run it", (e) => answer(true, e), { disabled: true, "data-key": "ask-yes" });
  const no = button(edit ? "Leave the file alone" : "Do not run it", (e) => answer(false, e), { "data-key": "ask-no" });
  const both = h("div.buttons", null, yes, no);
  const problem = h("p.plain", { role: "alert", hidden: true });

  async function answer(allow, e) {
    // Typing or a stray click must not decide anything.
    if (sent || performance.now() - since < ARMED_AFTER || (allow && (!seen || locked))) return;
    if (early && e.detail) return; // the button was pressed too early and only let go later
    sent = true;
    // A button that is switched off loses the focus to nowhere, so it goes back to where you write.
    if (both.contains(document.activeElement)) $("#message")?.focus({ preventScroll: true });
    yes.disabled = no.disabled = true;
    try { await call("answer", { ask: ask.ask, allow }); onanswer(); } catch (e) {
      sent = false;
      no.disabled = false;
      yes.disabled = !seen || locked;
      problem.textContent = e.message;
      problem.hidden = false;
    }
  }
  const arm = () => {
    since = performance.now();
    both.classList.add("waking");
    clearTimeout(waking);
    waking = setTimeout(() => both.classList.remove("waking"), ARMED_AFTER);
  };
  arm();
  // An early click must not leave the focus on a button either, or the next space would press it.
  both.addEventListener("mousedown", (e) => { early = performance.now() - since < ARMED_AFTER; if (early) e.preventDefault(); });
  // The click that brings the window to the front could land on a button.
  const onfocus = () => (both.isConnected ? arm() : removeEventListener("focus", onfocus));
  addEventListener("focus", onfocus);

  const text = h("pre.full", { tabindex: 0, "aria-label": edit ? "The new text" : "The command" }, blank ? h("span.empty", null, edit ? "Nothing. The file would be empty." : "The command did not arrive, so it cannot be run.") : signed(ask.text));
  const more = h("p.plain.below", { hidden: true }, icon("latest"), "There is more. Scroll to the end, then you can say yes.");
  // Yes only works once the end of the text was in view.
  const look = () => {
    if (!text.clientHeight || sent) return;
    seen ||= text.scrollHeight - text.scrollTop - text.clientHeight < 8;
    more.hidden = seen;
    if (yes.disabled && seen && !locked) { yes.disabled = false; arm(); }
  };
  text.addEventListener("scroll", look, { passive: true });
  new ResizeObserver(look).observe(text);

  const title = h("h3", { id: "ask-title" }, edit ? ["Change ", h("code", null, signed(ask.path || "this file")), "?"] : "Run this command?");
  const odd = title.querySelector(".sign") || text.querySelector(".sign");
  return h("section.card", { role: "group", "aria-labelledby": "ask-title" }, row(mark("Your call"), title,
    h("p.plain", null, edit
      ? "Other programs act on this file by themselves, so LocalForge asks before it changes. The part below would read like this:"
      : `It runs in ${base(project)} and can do anything you can do. There is no sandbox.`),
    text, more,
    odd && h("p.plain.look", null, h("strong", null, "Look closely."), " This text has hidden or repeated characters. They are written out like ", h("mark.sign", null, "this"), "."),
    ask.shortened && h("p.plain", null, `The original has ${number(ask.length)} characters. Long repeats are written as a number.`),
    problem, both));
}
