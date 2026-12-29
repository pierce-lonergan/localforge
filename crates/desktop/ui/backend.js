// The only file that talks to the app.

/** Ask the app for something. Rejects with an Error whose message is a sentence for people. */
export async function call(name, args = {}) {
  try {
    return await window.__TAURI__.core.invoke(name, args);
  } catch (e) {
    throw new Error(typeof e === 'string' ? e : e?.message || 'Something went wrong.');
  }
}

/** Get every event. Resolves once the app is listening. */
export function on(handler) {
  return window.__TAURI__.event.listen('lf', (e) => handler(e.payload));
}
