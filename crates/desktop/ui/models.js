// Choosing what runs the agent. Used by the first start and by the settings.

import { call } from "./backend.js";
import { h, fill, icon, link, button, copyButton, tell } from "./dom.js";
import { count, fileSize, memory, modelName, plain } from "./words.js";
import { app, addModel, fitWords, onCard, plan } from "./state.js";

/** The list of models. `chosen` is a value of the settings: { file }, { url, name } or null. */
export function modelPicker(chosen, onpick, suggested = null) {
  const line = (model, on, name, from, title) => {
    const fit = h("span.fit", null, "\u00a0");
    const key = model.file ?? model.url;
    return [h("label", { title }, h("input", { type: "radio", name: "model", checked: on, "data-key": `model ${key}`, onchange: () => onpick(model) }),
      h("span.name", null, name, suggested && key === suggested && h("span.advice", null, "Suggested")), h("span.from", null, from), fit), fit];
  };
  const box = h("fieldset.models", null, h("legend.sr", null, "Model"));
  if (chosen?.url) {
    const [el, fit] = line(chosen, true, plain(chosen.name) || "Model on a server", "By address", plain(chosen.url));
    fit.textContent = `Runs on the server at ${plain(chosen.url)}`;
    box.append(el);
  }
  for (const m of app.models ?? []) {
    const [el, fit] = line({ file: m.path }, m.path === chosen?.file, modelName(m.name), [plain(m.source), m.size ? fileSize(m.size) : ""].filter(Boolean).join(", "), plain(m.path));
    plan(m.path).then((p) => { fit.textContent = fitWords(p, m.size); });
    box.append(el);
  }
  return box;
}

export async function pickModelFile(then) {
  try {
    const path = await call("pick_model");
    if (!path) return;
    addModel(path);
    then({ file: path });
  } catch (e) { tell(e.message); }
}

/** A model that already runs somewhere on this computer: its address, and a name if the server wants one. */
export function serverForm(now, then) {
  const url = h("input.text", { type: "text", inputmode: "url", spellcheck: "false", autocomplete: "off", placeholder: "http://127.0.0.1:8080", value: now?.url ?? "", "data-key": "server-url", "aria-describedby": "server-said" });
  const name = h("input.text", { type: "text", spellcheck: "false", autocomplete: "off", placeholder: "Only if the server has more than one", value: now?.name ?? "", "data-key": "server-name" });
  const said = h("p.state", { id: "server-said", role: "alert" });
  return h("form.by-address", { novalidate: true, onsubmit: (e) => {
    e.preventDefault();
    const address = url.value.trim();
    if (!/^https?:\/\/[^\s/]+/i.test(address)) {
      said.textContent = "Write the whole address, such as http://127.0.0.1:8080";
      return url.focus();
    }
    said.textContent = "";
    then({ url: address, name: name.value.trim() });
  } },
  h("label", null, h("span", null, "Address"), url), h("label", null, h("span", null, "Name"), name), said,
  h("div.row-of", null, h("button.btn", { type: "submit" }, "Use this server"), h("span.state", null, "Any server on this computer that speaks like OpenAI's works.")));
}

/** One stroke for each layer: tall on the graphics card, short on the processor. */
export function layerChart(p) {
  const shown = Math.min(p.layers, 120), on = onCard(p), { system } = app;
  return [
    h("div.layers", { role: "img", "aria-label": `${on} of ${p.layers} layers on the graphics card` }, Array.from({ length: shown }, (_, i) => h(i < (on / p.layers) * shown ? "i.on" : "i"))),
    h("div.legend", null,
      h("span", null, `${on} of ${count(p.layers, "layer")} on ${system?.gpu ? plain(system.gpu.name) : "the graphics card"}`),
      h("span", null, on ? `${memory(p.vram)} of ${memory(p.free_vram)} free there` : `${memory(p.free_vram)} free there`),
      p.cpu_weights > 1e8 && h("span", null, `${memory(p.cpu_weights)} in main memory`)),
  ];
}

// ---- what is missing, as a short list of things to do ------------------------

const address = (text) => h("span.address", null, h("bdi.path", null, text), copyButton(`https://${text}`, `Copy the address ${text}`));

export const getServer = () => [h("strong", null, "Install Ollama."), " It is free, and it brings llama-server, the program that runs a model. LocalForge uses only that part.", address("ollama.com/download")];
export const getModel = () => [h("strong", null, "Get a model."), " We suggest Muse Glimmer 1.5 30B, a free download of 15.7\u00a0GB. Take the file that ends in Q4_K.gguf, and leave it in your downloads or in a folder of LM Studio.", address("huggingface.co/meta-models/Muse-Glimmer-1.5-30B-GGUF")];
export const comeBack = () => [h("strong", null, "Come back to this window."), " LocalForge looks again by itself."];
export const todo = (steps) => h("ol.todo", null, steps.filter(Boolean).map((s) => h("li", null, h("div", null, s))));

export function lookAgain(look, kind) {
  return button("Look again", look, { "data-key": "again" }, kind);
}
