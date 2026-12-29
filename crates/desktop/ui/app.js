import { call, on } from './backend.js';

const $ = (id) => document.getElementById(id);
const items = new Map();
let settings;
let chat = null;

/** All text goes in as text, never as HTML. */
function block(id) {
  if (!items.has(id)) items.set(id, $('log').appendChild(document.createElement('pre')));
  return items.get(id);
}

const say = (text) => { block(`say${items.size}`).textContent = text; };
const attempt = (f) => async (e) => { try { await f(e); } catch (error) { say(error.message); } };

function question(event) {
  const box = block(`ask${event.ask}`);
  box.textContent = `${event.kind === 'edit' ? `Change ${event.path}?` : 'Run this command?'}\n${event.text}\n`;
  const shown = performance.now();
  for (const [label, allow] of [['Allow', true], ['Decline', false]]) {
    const button = box.appendChild(document.createElement('button'));
    button.textContent = label;
    button.onclick = attempt(() => performance.now() - shown > 500 && call('answer', { ask: event.ask, allow }));
  }
}

function receive(event) {
  if (event.chat) chat = event.chat;
  if (event.type === 'item') {
    items.get('draft')?.remove();
    items.delete('draft');
    const { id, type, text, tool, target, state, output } = event.item;
    block(id).textContent = type === 'tool' ? `${tool} ${target} (${state})\n${output}` : `${type}: ${text}`;
  } else if (event.type === 'delta') block('draft').textContent += event.text;
  else if (event.type === 'ask') question(event);
  else if (event.type === 'answered') block(`ask${event.ask}`).textContent = event.allow ? 'Allowed' : 'Declined';
  else if (event.type === 'error') say(`${event.text}\n${event.hint ?? ''}`);
  else if (event.type === 'update') $('update').hidden = event.state !== 'ready';
}

async function save(change) {
  settings = await call('save_settings', { settings: { ...settings, ...change } });
  $('folder').textContent = settings.project ?? 'Choose a folder';
}

$('folder').onclick = attempt(async () => {
  const project = await call('pick_folder');
  if (project) await save({ project });
});
$('models').onchange = attempt(() => save({ model: { file: $('models').value } }));
$('update').onclick = attempt(() => call('install_update'));
$('stop').onclick = attempt(() => chat && call('stop', { chat }));
$('form').onsubmit = attempt(async (e) => {
  e.preventDefault();
  ({ chat } = await call('send', { project: settings.project ?? '', chat, text: $('text').value }));
  $('text').value = '';
});

await attempt(async () => {
  await on(receive);
  $('version').textContent = (await call('app_info')).version;
  settings = await call('get_settings');
  await save({});
  $('models').append(new Option('Choose a model', ''));
  for (const m of await call('find_models')) $('models').append(new Option(`${m.name} (${m.source})`, m.path));
  $('models').value = settings.model?.file ?? '';
})();
