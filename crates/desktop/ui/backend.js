// The only file that talks to the app. In a normal browser, mock.js answers instead.

import { plain } from "./words.js";

const app = window.__TAURI__;
let standIn;
const mock = () => (standIn ??= import("./mock.js"));

/** Ask the app for something. Rejects with an Error whose message is a sentence for people. */
export async function call(name, args = {}) {
  try {
    return app ? await app.core.invoke(name, args) : await (await mock()).call(name, args);
  } catch (e) {
    // The sentence can carry the name of a file.
    throw new Error(plain(typeof e === "string" ? e : e?.message) || "Something went wrong.");
  }
}

/** Get every event. Resolves once the app is listening. */
export async function on(handler) {
  if (app) return app.event.listen("lf", (e) => handler(e.payload));
  return (await mock()).on(handler);
}

/** In a browser, ?state=... plays one scene for a look at it. The app has nothing like that. */
export async function preview() {
  if (!app) await (await mock()).preview();
}
