import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import { exposeState, uiSource } from './ui_test_helpers.mjs';

const html = readFileSync(new URL('../server-rust/src/index.html', import.meta.url), 'utf8');
const source = uiSource(html);
const prefix = source.slice(0, source.indexOf("  elements['login-form'].addEventListener("));
const message = (id, extra = {}) => ({ id, conversation_id: 1, sender_type: 'agent', sender_role: 'dev', sender_display_name: '小怪兽', body: `消息 ${id}`, created_at: '2026-11-29T12:00:00Z', pinned: false, ...extra });
const pin = (id, extra = {}) => ({ ...message(id), body: undefined, body_snippet: `置顶摘要 ${id}`, pinned_at: '2026-11-29T12:01:00Z', pinned_by: 'human', pinned: true, ...extra });

function harness() {
  const calls = [];
  const listeners = new Map();
  const timers = [];
  const elements = Object.fromEntries([...html.matchAll(/\bid="([^"]+)"/g)].map(match => {
    const classes = new Set();
    const attributes = new Map();
    const node = { id: match[1], textContent: '', innerHTML: '', hidden: true, disabled: false, value: '', dataset: {},
      scrollTop: 120, scrollHeight: 1000, clientHeight: 300,
      setAttribute(name, value) { attributes.set(name, String(value)); },
      getAttribute(name) { return attributes.get(name); },
      removeAttribute(name) { attributes.delete(name); },
      addEventListener(type, handler) { listeners.set(`${this.id}:${type}`, handler); },
      querySelectorAll() { return []; }, contains() { return false; }, focus() {},
      showModal() { this.open = true; }, close() { this.open = false; },
      scrollIntoView(options) { this.scrolled = options; },
      classList: { add(...names) { names.forEach(name => classes.add(name)); }, remove(...names) { names.forEach(name => classes.delete(name)); },
        contains(name) { return classes.has(name); }, toggle(name, force) { if (force) classes.add(name); else classes.delete(name); } },
    };
    return [match[1], node];
  }));
  const document = { hidden: false, activeElement: null, documentElement: { dataset: {} },
    querySelectorAll: selector => selector === '[id]' ? Object.values(elements) : [],
    querySelector: () => null, getElementById: id => context.ui?.elements[id] || elements[id] || null, addEventListener() {},
  };
  const context = { document, URL, AbortController, localStorage: { getItem() { return null; } },
    window: { location: { href: 'https://muse.invalid/muse/' }, matchMedia: () => ({ matches: false }), addEventListener() {} },
    setTimeout(handler) { timers.push(handler); return timers.length; }, clearTimeout() {},
    fetch: async (url, options) => { calls.push({ url: String(url), options }); return { ok: true, status: 200, json: async () => ({ pins: [] }) }; },
  };
  vm.createContext(context);
  vm.runInContext(`${prefix}\nglobalThis.ui = {state, elements, viewFor, renderMessages, loadOlder, renderPins: typeof renderPins === 'function' ? renderPins : null, loadPins: typeof loadPins === 'function' ? loadPins : null, toggleMessagePin: typeof toggleMessagePin === 'function' ? toggleMessagePin : null, jumpPinnedMessage: typeof jumpPinnedMessage === 'function' ? jumpPinnedMessage : null};\n})();`, context);
  exposeState(context.ui.state);
  Object.assign(context.ui.state, { authenticated: true, authEpoch: 1, currentId: 1, conversations: [{ id: 1, type: 'group', title: '测试', members: [{ member_type: 'agent', role: 'dev' }] }, { id: 2, type: 'group', title: '第二群', members: [] }] });
  context.ui.viewFor(1).loaded = true;
  return { ...context.ui, context, calls, listeners, timers };
}

test('pin bar shows newest snippet and count while the list escapes message content', () => {
  const ui = harness();
  assert.equal(typeof ui.renderPins, 'function', 'pin bar rendering must exist');
  ui.renderPins();
  assert.equal(ui.elements['pins-bar'].hidden, true);
  ui.viewFor().pins = [pin(8, { body_snippet: '<img src=x onerror=bad()> @all' }), pin(3)];
  ui.renderPins();
  assert.equal(ui.elements['pins-bar'].hidden, false);
  assert.match(ui.elements['pins-preview'].textContent, /<img src=x onerror=bad\(\)> @所有人/);
  assert.match(ui.elements['pins-count'].textContent, /2/);
  assert.match(ui.elements['pins-list'].innerHTML, /data-pin-jump="8"/);
  assert.match(ui.elements['pins-list'].innerHTML, /&lt;img/);
  assert.doesNotMatch(ui.elements['pins-list'].innerHTML, /<img/);
});

test('message pin controls reflect pin state and exclude system messages and pending sends', () => {
  const ui = harness();
  for (const entry of [message(1), message(2, { pinned: true }), message(3, { sender_role: 'system' }), message('local-4', { local: true })]) ui.viewFor().messages.set(String(entry.id), entry);
  ui.renderMessages();
  const markup = ui.elements['message-list'].innerHTML;
  assert.match(markup, /data-message-pin="1"[^>]*aria-pressed="false"/);
  assert.match(markup, /data-message-pin="2"[^>]*aria-pressed="true"/);
  assert.match(markup, /class="pin-marker"[^>]*>[^<]*置顶/);
  assert.doesNotMatch(markup, /data-message-pin="(?:3|local-4)"/);
});

test('pin refresh updates loaded markers without moving transcript and ignores stale responses', async () => {
  const ui = harness();
  assert.equal(typeof ui.loadPins, 'function', 'pin refresh must exist');
  ui.viewFor().messages.set('3', message(3));
  let first;
  let second;
  ui.context.fetch = (url, options) => new Promise(resolve => { ui.calls.push({ url: String(url), options }); if (!first) first = resolve; else second = resolve; });
  const older = ui.loadPins();
  const newer = ui.loadPins();
  second({ ok: true, status: 200, json: async () => ({ pins: [pin(3)] }) });
  await newer;
  first({ ok: true, status: 200, json: async () => ({ pins: [] }) });
  await older;
  assert.equal(ui.viewFor().messages.get('3').pinned, true);
  assert.equal(ui.viewFor().pins[0].id, 3);
  assert.equal(ui.elements.transcript.scrollTop, 120);
  assert.equal(ui.calls[0].url, 'https://muse.invalid/muse/api/conversations/1/pins');
  ui.context.fetch = async () => ({ ok: true, status: 200, json: async () => ({ pins: [] }) });
  await ui.loadPins();
  assert.equal(ui.viewFor().messages.get('3').pinned, false);
  assert.equal(ui.elements['pins-bar'].hidden, true);
});

test('pin mutations use the active conversation route and preserve state on failure', async () => {
  const ui = harness();
  assert.equal(typeof ui.toggleMessagePin, 'function', 'pin mutations must exist');
  ui.viewFor().messages.set('6', message(6));
  ui.context.fetch = async (url, options) => {
    ui.calls.push({ url: String(url), options });
    return { ok: true, status: 200, json: async () => options.method === 'POST' ? { id: 6, conversation_id: 1, pinned: true } : { pins: [pin(6)] } };
  };
  await ui.toggleMessagePin('6');
  assert.equal(ui.calls[0].url, 'https://muse.invalid/muse/api/conversations/1/messages/6/pin');
  assert.equal(ui.calls[0].options.method, 'POST');
  assert.equal(ui.viewFor().messages.get('6').pinned, true);
  assert.match(ui.elements['toast'].textContent, /已置顶/);
  ui.calls.length = 0;
  ui.context.fetch = async (url, options) => { ui.calls.push({ url: String(url), options }); return { ok: false, status: 500, json: async () => ({ error: 'fixture_failure' }) }; };
  await ui.toggleMessagePin('6');
  assert.equal(ui.calls[0].options.method, 'DELETE');
  assert.equal(ui.viewFor().messages.get('6').pinned, true);
  assert.match(ui.elements['toast'].textContent, /重试/);
  assert.equal(Boolean(ui.viewFor().pinBusy), false);
});

test('a successful pin stays within the 20-pin cap when the follow-up list refresh fails', async () => {
  const ui = harness();
  const view = ui.viewFor();
  view.pins = Array.from({ length: 20 }, (_, index) => pin(index + 1));
  for (const entry of view.pins) ui.viewFor().messages.set(String(entry.id), message(entry.id, { pinned: true }));
  ui.viewFor().messages.set('21', message(21));
  ui.renderPins();
  ui.context.fetch = async (url, options) => {
    ui.calls.push({ url: String(url), options });
    if (options?.method === 'POST') return { ok: true, status: 200, json: async () => ({ id: 21, conversation_id: 1, pinned: true }) };
    return { ok: false, status: 500, json: async () => ({ error: 'fixture_failure' }) };
  };

  await ui.toggleMessagePin('21');

  assert.equal(view.pins.length, 20);
  assert.deepEqual(view.pins.map(entry => entry.id), [21, ...Array.from({ length: 19 }, (_, index) => index + 2)]);
  assert.equal(view.messages.get('1').pinned, false, 'The oldest evicted pin must lose its message marker');
  assert.equal(view.messages.get('21').pinned, true);
  assert.match(ui.elements['pins-count'].textContent, /20 条置顶/);
  assert.equal(ui.calls.length, 2, 'Pin mutation should be followed by one authoritative list refresh');
});

test('pin refresh cannot leak another conversation or an earlier login into the bar', async () => {
  const ui = harness();
  assert.equal(typeof ui.loadPins, 'function', 'pin refresh must exist');
  let deliver;
  ui.context.fetch = () => new Promise(resolve => { deliver = resolve; });
  let pending = ui.loadPins();
  ui.state.currentId = 2;
  ui.renderPins();
  deliver({ ok: true, status: 200, json: async () => ({ pins: [pin(1)] }) });
  await pending;
  assert.equal(ui.elements['pins-bar'].hidden, true);
  assert.equal(ui.viewFor(2).pins?.length || 0, 0);
  ui.state.currentId = 1;
  pending = ui.loadPins();
  ui.state.authEpoch++;
  deliver({ ok: true, status: 200, json: async () => ({ pins: [pin(99)] }) });
  await pending;
  assert.equal(ui.viewFor(1).pins[0].id, 1);
});

test('jumping a loaded pin highlights it without making an API request', async () => {
  const ui = harness();
  assert.equal(typeof ui.jumpPinnedMessage, 'function', 'pin navigation must exist');
  ui.elements['message-7'] = { classList: { add(name) { this.added = name; }, remove() {} }, scrollIntoView(options) { this.scrolled = options; } };
  ui.viewFor().messages.set('7', message(7));
  await ui.jumpPinnedMessage('7');
  assert.equal(ui.elements['message-7'].classList.added, 'flash');
  assert.equal(ui.elements['message-7'].scrolled.block, 'center');
  assert.equal(ui.calls.length, 0);
});

test('an unloaded pin fetches one bounded message without skipping intervening older history', async () => {
  const ui = harness();
  const view = ui.viewFor();
  view.cursor = 100;
  view.readId = 95;
  view.hasOlder = true;
  view.messages.set('100', message(100));
  ui.context.fetch = async (url, options) => {
    ui.calls.push({ url: String(url), options });
    const query = new URL(String(url)).searchParams;
    if (query.get('since_id') === '6') {
      ui.elements['message-7'] = { classList: { add(name) { this.added = name; }, remove() {} }, scrollIntoView(options) { this.scrolled = options; } };
      return { ok: true, status: 200, json: async () => ({ messages: [message(7)] }) };
    }
    return { ok: true, status: 200, json: async () => ({ messages: [message(99)] }) };
  };
  await ui.jumpPinnedMessage('7');
  const query = new URL(ui.calls[0].url).searchParams;
  assert.equal(query.get('since_id'), '6');
  assert.equal(query.get('before_id'), '8');
  assert.equal(query.get('limit'), '1');
  assert.equal(view.messages.has('7'), true);
  assert.equal(ui.elements['message-7'].classList.added, 'flash');
  assert.equal(ui.elements['message-7'].scrolled.block, 'center');
  assert.equal(view.cursor, 100);
  assert.equal(view.readId, 95);
  assert.equal(view.newCount, 0);
  await ui.loadOlder();
  const older = new URL(ui.calls[1].url).searchParams;
  assert.equal(older.get('before_id'), '100', 'A sparse pin insertion must not move the regular history boundary to 7');
  assert.equal(view.messages.has('99'), true);
  assert.equal(view.cursor, 100);
});

test('pin navigation rejects stale room and login responses and explains missing messages', async () => {
  for (const stale of ['room', 'login', 'missing']) {
    const ui = harness();
    let deliver;
    ui.context.fetch = () => new Promise(resolve => { deliver = resolve; });
    const pending = ui.jumpPinnedMessage('7');
    if (stale === 'room') ui.state.currentId = 2;
    if (stale === 'login') ui.state.authEpoch++;
    deliver({ ok: true, status: 200, json: async () => ({ messages: stale === 'missing' ? [] : [message(7)] }) });
    await pending;
    assert.equal(ui.viewFor(1).messages.has('7'), false, stale);
    assert.equal(ui.viewFor(2).messages.has('7'), false, stale);
    if (stale === 'missing') assert.match(ui.elements['toast'].textContent, /不可用|不存在|找到/);
  }
});

test('the pinned bar stays under the header and long previews truncate within mobile width', () => {
  assert.ok(html.indexOf('id="pins-bar"') > html.indexOf('id="chat-title"'));
  assert.ok(html.indexOf('id="pins-bar"') < html.indexOf('id="transcript"'));
  assert.match(html, /\.pins-preview[^{}]*\{[^}]*overflow:hidden[^}]*text-overflow:ellipsis[^}]*white-space:nowrap/);
  assert.match(html, /\.pins-bar\{[^}]*width:100%/);
  assert.match(html, /\.grow\{[^}]*min-width:0/);
  const ui = harness();
  ui.viewFor().pins = [pin(9, { body_snippet: '超长摘要'.repeat(100) })];
  ui.renderPins();
  assert.equal(ui.elements['pins-bar'].hidden, false);
  assert.match(ui.elements['pins-count'].textContent, /1/);
});

test('old servers without a pins route keep chat usable without a notice or repeated polling', async () => {
  const ui = harness();
  assert.equal(typeof ui.loadPins, 'function', 'pin refresh must exist');
  ui.context.fetch = async (url, options) => { ui.calls.push({ url: String(url), options }); return { ok: false, status: 404, json: async () => ({ error: 'not_found' }) }; };
  await ui.loadPins();
  await ui.loadPins();
  assert.equal(ui.calls.length, 1);
  assert.equal(ui.elements['notice-text'].textContent, '');
  assert.equal(ui.elements['pins-bar'].hidden, true);
});
