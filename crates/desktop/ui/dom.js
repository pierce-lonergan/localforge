// Making elements, and the few controls that every page uses.
// Everything that comes from a model, a file or a command reaches the page as text nodes.
// There is no innerHTML in this folder, and there must never be.

const PROPS = new Set(["value", "checked", "disabled", "hidden", "inert"]);
const flat = (kids) => kids.flat(4).filter((x) => x != null && x !== false && x !== "");

/** h("button.btn.main", { onclick }, "Start") makes an element. Strings become text nodes. */
export function h(spec, props, ...kids) {
  const [tag, ...names] = spec.split(".");
  const el = document.createElement(tag);
  if (names.length) el.className = names.join(" ");
  for (const [k, v] of Object.entries(props ?? {})) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (PROPS.has(k)) el[k] = v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  el.append(...flat(kids));
  return el;
}

/** Replace what is inside, and keep the keyboard focus on the same control if it is still there. */
export function fill(el, ...kids) {
  const key = el.contains(document.activeElement) ? document.activeElement.dataset.key : null;
  el.replaceChildren(...flat(kids));
  if (key) el.querySelector(`[data-key="${CSS.escape(key)}"]`)?.focus({ preventScroll: true });
  return el;
}

export const $ = (sel, from = document) => from.querySelector(sel);
export const narrow = matchMedia("(max-width: 960px)");
const still = matchMedia("(prefers-reduced-motion: reduce)");

/** Open or close a part over its height. It can be turned round half way. `gone` runs when it is closed. */
export function slide(el, open, gone) {
  const from = el.hidden ? 0 : el.getBoundingClientRect().height;
  el._slide?.cancel();
  el._slide = null;
  el.hidden = false;
  const close = () => { el.hidden = true; gone?.(); };
  if (still.matches || !el.isConnected) { if (!open) close(); return; }
  const to = open ? el.offsetHeight : 0;
  const side = (height, opacity) => ({ height: `${height}px`, opacity, overflow: "hidden" });
  const move = (el._slide = el.animate([side(from, from ? 1 : 0), side(to, open ? 1 : 0)], { duration: 210, easing: "cubic-bezier(.2, .7, .2, 1)" }));
  move.onfinish = () => { el._slide = null; if (!open) close(); };
}

/** Where the page begins to be seen: below the bar of a narrow window. */
const edge = () => $(".top")?.getBoundingClientRect().bottom ?? 0;
export function inSight(el) {
  const { top, bottom } = el.getBoundingClientRect();
  return bottom > edge() && top < innerHeight;
}
export const reveal = (el) => el.scrollIntoView({ block: "nearest", behavior: still.matches ? "auto" : "smooth" });

/** Put an element in the place of another, so that nothing in sight jumps. The button in it takes
    over the focus. */
export function swap(old, now) {
  const main = $("#main"), at = main.scrollTop, seen = inSight(old), focus = old.contains(document.activeElement);
  const { top, height: from } = old.getBoundingClientRect(), above = top < edge();
  old.replaceWith(now);
  const to = now.getBoundingClientRect().height, next = $("button", now);
  if (focus) next.focus({ preventScroll: true });
  // If its start is out of sight, its end stays where it is, and with it all that stands below.
  const goal = above ? Math.max(0, at + to - from) : at;
  const show = () => { if (focus && seen && next.getBoundingClientRect().bottom > innerHeight) reveal(next); };
  if (!still.matches) {
    // Only clipped from top to bottom, because the focus ring reaches over the side.
    const side = (height) => ({ height: `${height}px`, overflow: "visible clip" });
    now.animate([side(from + goal - at), side(to)], { duration: 210, easing: "cubic-bezier(.2, .7, .2, 1)" }).onfinish = show;
  }
  main.scrollTop = goal; // at the end of the page, the lower height has moved it
  if (still.matches) show();
}

let speaking;
export function speak(text) {
  clearTimeout(speaking);
  speaking = setTimeout(() => { $("#spoken").textContent = text; }, 60);
}

let serial = 0;
export const localId = () => `here-${++serial}`;

// ---- the axis ----------------------------------------------------------------

/** One line of the page: a name to the left of the axis, the content to its right. */
export const row = (label, ...body) => h("div.row", null, h("div.hang", null, label), h("div.only", null, body));
/** The accent. It says: this is alive, it changed, or it needs you. Nothing else may use it. */
export const mark = (...kids) => h("span.mark", null, kids);

/** The sign of life of something that works and cannot say how long. */
export const pulse = () => h("span.pulse", { "aria-hidden": "true" }, h("i"));
export const emblem = () => h("img.emblem", { src: "icon.svg", alt: "" });

export const button = (label, onclick, more = {}, kind = "") => h(`button.btn${kind}`, { type: "button", onclick, ...more }, label);
export const link = (label, onclick, more = {}) => h("button.link", { type: "button", onclick, ...more }, label);
export const iconButton = (name, label, onclick, more = {}) => h("button.bare", { type: "button", "aria-label": label, title: label, onclick, ...more }, icon(name));

// One 16 px grid, one line width, square ends.
const ICONS = {
  plus: "M8 2.5v11M2.5 8h11",
  down: "M3.5 6 8 10.5 12.5 6",
  menu: "M2 4.5h12M2 8h12M2 11.5h7",
  latest: "M8 2v9.5M3.5 7.5 8 12l4.5-4.5",
  enter: "M13.5 3v6H3M6 5.5 2.5 9 6 12.5",
  stop: "M4 4h8v8H4z",
  copy: "M5.5 5.5h8v8h-8zM10.5 2.5h-8v8",
  check: "M2.5 8.5 6 12l7.5-8",
  cross: "m3.5 3.5 9 9M12.5 3.5l-9 9",
  search: "M11.5 7a4.5 4.5 0 1 1-9 0 4.5 4.5 0 0 1 9 0zM10.2 10.2 14 14",
};

export function icon(name) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("class", `icon icon-${name}`);
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", ICONS[name]);
  svg.append(path);
  return svg;
}

export function copyButton(text, label = "Copy") {
  const b = iconButton("copy", label, async () => {
    let ok = true;
    try { await navigator.clipboard.writeText(text ?? ""); } catch { ok = false; }
    fill(b, icon(ok ? "check" : "cross"));
    b.classList.add("said-so");
    speak(ok ? "Copied" : "Could not copy");
    setTimeout(() => { fill(b, icon("copy")); b.classList.remove("said-so"); }, 1400);
  });
  return b;
}

/** A row of choices, of which one is taken. */
export function choices(label, options, value, onpick) {
  const name = `choice-${++serial}`;
  return h("fieldset.choices", null, h("legend.sr", null, label), options.map(([v, text, title]) =>
    h("label", { title }, h("input", { type: "radio", name, checked: v === value, "data-key": `${label} ${v}`, onchange: () => onpick(v) }), text)));
}

/** A sentence that belongs to no other place. It stays until it is closed or 12 s have passed. */
export function tell(text) {
  $(".tell")?.remove();
  const box = h("div.tell", { role: "alert" }, h("span", null, text), iconButton("cross", "Close", () => box.remove()));
  document.body.append(box);
  setTimeout(() => box.remove(), 12_000);
}

// ---- a menu next to a control ------------------------------------------------

/** Closes with Escape, a click elsewhere, or when the focus leaves. The control needs a data-key. */
export function openMenu(anchor, label, kids) {
  closeMenu();
  const { key } = anchor.dataset;
  // The control can be drawn again while its menu is open, so look it up each time.
  const control = () => $(`[data-key="${CSS.escape(key)}"]`) ?? anchor;
  const box = h("div.menu", { role: "menu", "aria-label": label }, kids);
  const at = control().getBoundingClientRect();
  document.body.append(box);
  // Below its control where there is room, so it does not cover what stands above.
  const below = innerHeight - at.bottom - 18;
  const above = box.offsetHeight > below && at.top - 18 > below;
  box.classList.toggle("above", above);
  if (above) box.style.bottom = `${innerHeight - at.top + 6}px`; else box.style.top = `${at.bottom + 6}px`;
  box.style.maxHeight = `${Math.max(160, above ? at.top - 18 : below)}px`;
  box.style.left = `${Math.max(12, Math.min(at.left, innerWidth - box.offsetWidth - 12))}px`;
  control().setAttribute("aria-expanded", "true");
  const away = (e) => { if (!box.contains(e.target) && !control().contains(e.target)) closeMenu(); };
  addEventListener("pointerdown", away, true);
  box._key = key;
  box._close = (back) => {
    removeEventListener("pointerdown", away, true);
    box.remove();
    control().setAttribute("aria-expanded", "false");
    if (back) control().focus();
  };
  box.addEventListener("keydown", (e) => {
    if (e.key === "Tab") return closeMenu(true);
    const all = [...box.querySelectorAll("button")];
    const now = all.indexOf(document.activeElement);
    const to = { ArrowDown: now + 1, ArrowUp: now - 1, Home: 0, End: -1 }[e.key];
    if (to == null) return;
    e.preventDefault();
    all.at(to % all.length).focus();
  });
  ($('[aria-checked="true"]', box) ?? $("button", box))?.focus({ preventScroll: true });
}
export function closeMenu(back = false) { const box = $(".menu"); box?._close(back); return Boolean(box); }
export const menuOf = () => $(".menu")?._key ?? null;

/** One entry of a menu: a name, a line below it, and a tick when it is the one in use. */
export const entry = (name, below, on, onclick) =>
  h("button", { type: "button", role: on == null ? "menuitem" : "menuitemradio", "aria-checked": on == null ? null : String(on), onclick: () => { closeMenu(true); onclick(); } },
    h("strong", null, name), on ? icon("check") : h("span"), below && h("small", null, below));
