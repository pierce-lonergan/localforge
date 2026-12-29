// The first start: a folder and a model, and then you can type.

import { call } from "./backend.js";
import { h, $, fill, link, button, row, mark, emblem, tell } from "./dom.js";
import { base, plain } from "./words.js";
import { app, addModel, know, newChat, save, suggest, withRecent } from "./state.js";
import { comeBack, getModel, getServer, lookAgain, modelPicker, pickModelFile, serverForm, todo } from "./models.js";
import { go, loadChats } from "./app.js";

const at = { project: null, model: null, best: null, looking: true, address: false, starting: false, picked: 0 };
let boxes = null;

export function welcomeView() {
  boxes = { folder: h("div"), model: h("div"), go: h("div.start") };
  const field = (name, box) => { const r = row(name, box); r.classList.add("field"); return r; };
  const top = row(emblem(), h("h1", { tabindex: -1 }, "A coding agent that ", mark("stays on this computer")));
  top.classList.add("head");
  const last = row("", boxes.go);
  last.classList.add("begin");
  return [h("div.sheet.welcome", null, top, field("Folder", boxes.folder), field("Model", boxes.model), last)];
}

export function startWelcome() {
  at.project = app.settings.project;
  at.model = app.settings.model;
  look();
}

const noServer = () => !app.system?.server && !at.model?.url;
const noModel = () => !app.models?.length && !at.model;

async function look(quiet = false) {
  at.looking = true;
  if (!quiet) draw();
  await know();
  if (at.model?.file) addModel(at.model.file);
  if (!at.model) { at.best = await suggest(); if (at.best) at.model = { file: at.best }; }
  at.looking = false;
  draw();
}

/** Somebody who went away to install something does not have to press "Look again". */
export function lookOnReturn() {
  if (at.looking || (!noServer() && !noModel()) || boxes.model.contains(document.activeElement?.closest("form"))) return;
  look(true);
}

const pick = (model) => { at.model = model; at.address = false; draw(); };
async function pickFolder() {
  try { at.project = (await call("pick_folder")) ?? at.project; } catch (e) { tell(e.message); }
  draw();
  at.picked = performance.now();
  if (at.project) $('[data-key="start"]')?.focus({ preventScroll: true });
}

function drawModel() {
  const { model } = at;
  if (at.looking && !app.models) return fill(boxes.model, h("p.value", null, "Looking for models"), h("p.under", null, "In the folders of Ollama, LM Studio and Hugging Face."));
  const more = [
    link("Choose a model file", () => pickModelFile(pick), { "data-key": "file" }),
    link(at.address ? "Leave out the server" : "Use a model server", () => { at.address = !at.address; draw(); if (at.address) $('[data-key="server-url"]').focus(); }, { "data-key": "address", "aria-expanded": String(at.address) }),
  ];
  const form = at.address && serverForm(model?.url ? model : null, pick);
  const picker = (app.models?.length || model) && modelPicker(model, pick, app.models?.length > 1 ? at.best : null);
  if (!noServer() && !noModel()) return fill(boxes.model, picker, h("div.row-of", null, more), form);
  const both = noServer() && noModel();
  fill(boxes.model,
    !noModel() && picker,
    h("div.missing", null,
      h("p.value", null, both ? "This computer has no model yet" : noServer() ? "One more thing: the program that runs it" : "This computer has no model yet"),
      h("p.under", null, both ? "And nothing that runs one. This is how you get both:" : noServer() ? "The model is there, but llama-server was not found. This is how you get it:" : "LocalForge looked in the folders of Ollama, LM Studio and Hugging Face. This is how you get one:"),
      todo([noServer() && getServer(), noModel() && getModel(), comeBack()])),
    h("div.row-of", null, lookAgain(() => look()), more), form);
}

/** The button is always there, and says what is still to be done. */
function drawStart() {
  const { project, model } = at;
  const lacking = !project ? "First choose a folder." : at.looking && !model ? "Looking for models." : noServer() ? "The program that runs the model is still missing." : !model ? "Then it needs a model." : null;
  const start = async () => {
    // The Enter that closed the folder window must not press this button too.
    if (lacking || at.starting || performance.now() - at.picked < 400) return;
    at.starting = true;
    const ok = await save({ ...withRecent(project), model });
    at.starting = false;
    if (!ok) return draw(); // it could not be stored, and the reason is on the page
    app.chat = newChat();
    go("chat");
    loadChats();
  };
  fill(boxes.go, button("Start", start, { "aria-disabled": lacking ? "true" : null, "aria-describedby": "start-needs", "data-key": "start" }, lacking ? ".big" : ".main.big"),
    h("p.state", { id: "start-needs" }, lacking ?? `Everything is there. You can change it later in the settings.`));
}

function draw() {
  if (app.view !== "welcome") return;
  const { project } = at;
  fill(boxes.folder, project
    ? [h("p.value", null, base(project)), h("p.under", null, plain(project)), h("div.row-of", null, link("Choose another", pickFolder, { "data-key": "folder" }))]
    : [h("p.value", null, "Which project should it work on?"), h("p.under", null, "It can read and change files inside this folder, and nowhere else. Commands always ask first."),
      h("div.row-of", null, button("Choose a folder", pickFolder, { "data-key": "folder" }, ".main.big"))]);
  drawModel();
  drawStart();
}
export const drawWelcome = draw;
