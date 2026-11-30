import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import { snippetSupport, uiSource } from './ui_test_helpers.mjs';

const html = readFileSync(new URL('../server-rust/src/index.html', import.meta.url), 'utf8');
const source = uiSource(html);
const declaration = name => source.split('\n').find(line => line.trimStart().startsWith(`const ${name} =`));
const section = (start, end) => {
  const from = source.indexOf(start);
  const until = source.indexOf(end, from + start.length);
  assert.ok(from >= 0 && until > from, `Cannot locate production function: ${start}`);
  return source.slice(from, until);
};
const message = (id, extra = {}) => ({ id, sender_type: 'agent', sender_role: 'dev', body: `Message ${id}`, created_at: '2026-01-01T12:00:00Z', ...extra });
const humanMessage = (id, extra = {}) => message(id, { sender_type: 'human', sender_role: 'human', read_by: [], ...extra });
const element = () => ({ textContent: '', innerHTML: '', hidden: false, disabled: false, scrollTop: 23, scrollHeight: 1000, clientHeight: 200, setAttribute() {} });
function harness(members = [{ member_type: 'agent', role: 'dev' }]) {
  const view = { messages: new Map(), cursor: 0, loaded: true, loading: false, unavailable: false, hasOlder: false, newCount: 0 };
  const conversation = { id: 1, type: members.length === 1 ? 'dm' : 'group', members };
  const elements = new Proxy({}, { get: (entries, name) => entries[name] ||= element() });
  const sandbox = {
    state: { currentId: 1, conversations: [conversation], unsupported: new Set() }, elements,
    conversation: () => conversation, viewFor: () => view, sameId: (first, second) => String(first) === String(second),
    nearBottom: () => false, request: async () => ({ messages: [] }),
    updateComposer() {}, renderBreaker() {}, renderConversations() {}, renderHeader() {}, announce() {}, markRead() {}, schedule() {},
  };
  const functions = [
    ...['roles', 'initials', 'escapeHtml', 'timeValue', 'timeLabel', 'dayKey'].map(declaration),
    section('  function dateLabel(', '  function previewTime('),
    section('  function personName(', '  function viewFor('),
    section('  function sortedMessages(', '  function showNotice('),
    section('  function inlineMarkdown(', '  function nearBottom('),
    section('  function renderMessages(', '  async function loadInitial('),
    section('  async function pollMessages(', '  function schedule('),
    section('  async function sendLocal(', '  function submitMessage('),
  ].join('\n');
  vm.createContext(sandbox);
  vm.runInContext(`${snippetSupport(source, sandbox)}\n${functions}\nglobalThis.operations = { renderMessages, mergeMessages, pollMessages, sendLocal };`, sandbox);
  return { view, conversation, elements, sandbox, operations: sandbox.operations };
}
const markup = context => context.elements['message-list'].innerHTML;
const receiptMarkup = context => markup(context).match(/<span class="message-state receipt"[\s\S]*?<\/span>/)?.[0] || '';
const receiptPathCount = context => (receiptMarkup(context).match(/<path\b/g) || []).length;
function* styleRules(css, conditions = []) {
  let position = 0;
  while (position < css.length) {
    const opening = css.indexOf('{', position);
    if (opening < 0) return;
    const selector = css.slice(position, opening).trim();
    let closing = opening + 1;
    let depth = 1;
    while (depth && closing < css.length) { depth += Number(css[closing] === '{') - Number(css[closing] === '}'); closing++; }
    const body = css.slice(opening + 1, closing - 1);
    if (selector.startsWith('@media')) yield* styleRules(body, [...conditions, selector]);
    else if (!selector.startsWith('@')) yield { selector, body, conditions };
    position = closing;
  }
}

test('own pending sends show a spinner and failed sends retain retry and edit controls', () => {
  const context = harness();
  context.view.messages.set('pending', humanMessage('pending', { local: true }));
  context.operations.renderMessages();
  assert.match(markup(context), /class="message-state sending"[^>]*aria-label="发送中"/);
  context.view.messages.set('pending', humanMessage('pending', { local: true, failed: true, errorText: 'Failed fixture' }));
  context.operations.renderMessages();
  assert.match(markup(context), /Failed fixture/);
  assert.match(markup(context), /data-retry-message="pending"/);
  assert.match(markup(context), /data-edit-message="pending"/);
  assert.doesNotMatch(markup(context), /message-state sending|receipt-icon/);
});

test('message entrance marks only newly rendered messages and excludes history and receipt refreshes', () => {
  const context = harness();
  context.view.messages.set('2', humanMessage(2));
  context.operations.renderMessages();
  assert.doesNotMatch(markup(context), /class="message[^"]*\bentering\b/);
  context.operations.mergeMessages(context.view, [humanMessage(2, { read_by: ['dev'] })]);
  context.operations.renderMessages();
  assert.doesNotMatch(markup(context), /class="message[^"]*\bentering\b/);
  context.operations.mergeMessages(context.view, [message(3)]);
  context.operations.renderMessages();
  assert.match(markup(context), /id="message-3" class="message[^"]*\bentering\b/);
  assert.equal((markup(context).match(/\bentering\b/g) || []).length, 1);
  context.operations.renderMessages();
  assert.doesNotMatch(markup(context), /\bentering\b/);
  context.operations.mergeMessages(context.view, [message(1)]);
  context.operations.renderMessages('older');
  assert.doesNotMatch(markup(context), /\bentering\b/);
  context.operations.renderMessages();
  assert.doesNotMatch(markup(context), /\bentering\b/);
});

test('the first message after a rendered empty state receives an entrance', () => {
  const context = harness();
  context.operations.renderMessages();
  context.operations.mergeMessages(context.view, [message(1)]);
  context.operations.renderMessages();
  assert.match(markup(context), /id="message-1" class="message[^"]*\bentering\b/);
});

test('initial history arriving after the loading placeholder does not animate as new messages', () => {
  const context = harness();
  context.view.loaded = false;
  context.view.loading = true;
  context.operations.renderMessages();
  context.operations.mergeMessages(context.view, [message(1), message(2)]);
  context.view.loaded = true;
  context.view.loading = false;
  context.operations.renderMessages('bottom');
  assert.doesNotMatch(markup(context), /\bentering\b/);
});

test('DM acknowledgement shows one SVG check and agent read shows two overlapping checks with a display name', () => {
  const context = harness();
  assert.match(html, /\.message-actions\{[^}]*\bjustify-content:end(?:;|\})/);
  assert.match(html, /\.message\.own \.message-actions\{[^}]*\bjustify-content:start(?:;|\})/);
  assert.match(html, /\.message-state\{[^}]*\bmin-width:12px(?:;|\})/);
  context.view.messages.set('1', humanMessage(1));
  context.operations.renderMessages();
  assert.match(receiptMarkup(context), /title="已发送"/);
  assert.match(receiptMarkup(context), /aria-label="已发送"/);
  assert.equal(receiptPathCount(context), 1);
  context.operations.mergeMessages(context.view, [humanMessage(1, { read_by: ['dev'] })]);
  context.operations.renderMessages();
  assert.equal(receiptPathCount(context), 2);
  assert.match(markup(context), /title="已读：小怪兽"/);
  assert.match(receiptMarkup(context), /stroke=currentColor/);
});

test('only the second check animates when a rendered sent message first becomes read', () => {
  const context = harness();
  context.view.messages.set('1', humanMessage(1));
  context.operations.renderMessages();
  assert.doesNotMatch(receiptMarkup(context), /receipt-enter/);
  context.operations.mergeMessages(context.view, [humanMessage(1, { read_by: ['dev'] })]);
  context.operations.renderMessages();
  assert.equal(receiptPathCount(context), 2);
  const paths = [...receiptMarkup(context).matchAll(/<path\b[^>]*>/g)].map(match => match[0]);
  assert.doesNotMatch(paths[0], /receipt-enter/);
  assert.match(paths[1], /class="[^"]*\breceipt-second\b[^"\n]*\breceipt-enter\b/);
  assert.equal(context.elements.transcript.scrollTop, 23);
  context.operations.renderMessages();
  assert.equal(receiptPathCount(context), 2);
  assert.doesNotMatch(receiptMarkup(context), /receipt-enter/, 'Unrelated rerenders cannot replay a receipt transition');
});

test('already-read initial history and newly loaded older history do not replay receipt transitions', () => {
  const context = harness();
  context.view.messages.set('5', humanMessage(5, { read_by: ['dev'] }));
  context.operations.renderMessages();
  assert.doesNotMatch(markup(context), /receipt-enter/);
  context.operations.mergeMessages(context.view, [humanMessage(1, { read_by: ['dev'] })]);
  context.operations.renderMessages('older');
  assert.doesNotMatch(markup(context), /receipt-enter/);
  context.operations.renderMessages();
  assert.doesNotMatch(markup(context), /receipt-enter/);
});

test('receipt motion uses a fixed SVG box and drawing or translation rather than animated layout', () => {
  assert.match(html, /\.receipt-icon\{[^}]*width:15px[^}]*height:10px/);
  assert.match(html, /\.receipt(?:\b|[\s.{])[^{}]*\{[^}]*width:15px[^}]*height:10px/);
  const animation = html.match(/\.receipt-enter\s*\{([^}]*)\}/)?.[1] || '';
  assert.match(animation, /animation:/);
  const name = animation.match(/animation:\s*([\w-]+)/)?.[1];
  assert.ok(name, 'The second check needs its own finite CSS animation');
  const start = html.indexOf(`@keyframes ${name}`);
  assert.ok(start >= 0);
  let opening = html.indexOf('{', start);
  let closing = opening + 1;
  let depth = 1;
  while (depth && closing < html.length) { depth += Number(html[closing] === '{') - Number(html[closing] === '}'); closing++; }
  const frames = html.slice(opening + 1, closing - 1);
  assert.match(frames, /transform:|stroke-dashoffset:/);
  assert.doesNotMatch(frames, /(?:^|[;{])\s*(?:width|height|margin(?:-[\w-]+)?|padding(?:-[\w-]+)?|left|right|top|bottom):/);
  const css = html.match(/<style\b[^>]*>([\s\S]*?)<\/style>/)[1];
  const rules = [...styleRules(css)];
  const animatedRule = rules.find(rule => /\.receipt-enter\b/.test(rule.selector) && rule.body.includes(`animation:${name}`));
  assert.ok(animatedRule);
  const respectsReducedMotion = animatedRule.conditions.some(condition => /prefers-reduced-motion:\s*no-preference/.test(condition)) || rules.some(rule =>
    rule.conditions.some(condition => /prefers-reduced-motion:\s*reduce\)/.test(condition)) &&
    rule.selector.split(',').some(selector => selector.trim() === '*' || /\.receipt-enter\b/.test(selector)) &&
    /animation(?:-name)?:none/.test(rule.body));
  assert.equal(respectsReducedMotion, true, 'The receipt animation must be disabled when reduced motion is requested');
  assert.match(html, /\.sending\{[^}]*animation:spin 1s linear infinite/);
});

test('group double checks require at least one agent reader and reader titles escape display names', () => {
  const context = harness([{ member_type: 'human', role: 'human' }, { member_type: 'agent', role: 'dev' }, { member_type: 'agent', role: 'custom', display_name: '<img "reader">' }]);
  context.view.messages.set('1', humanMessage(1, { read_by: ['dev', 'outsider', 'human'] }));
  context.operations.renderMessages();
  assert.equal(receiptPathCount(context), 2, 'one agent reader is enough for a group double check');
  assert.match(markup(context), /title="已读：小怪兽"/);
  context.operations.mergeMessages(context.view, [humanMessage(1, { read_by: ['dev', 'custom'] })]);
  context.operations.renderMessages();
  assert.equal(receiptPathCount(context), 2);
  assert.match(markup(context), /title="已读：小怪兽、&lt;img &quot;reader&quot;&gt;"/);
  assert.doesNotMatch(markup(context), /<img/);
});

test('missing agent membership and agent-authored messages never show a read double check', () => {
  const context = harness([]);
  context.view.messages.set('1', humanMessage(1, { read_by: ['dev'] }));
  context.view.messages.set('2', message(2, { read_by: ['human'] }));
  context.operations.renderMessages();
  assert.equal(receiptPathCount(context), 1, 'unknown readers cannot produce a double check');
  assert.equal((markup(context).match(/class="message-state receipt"/g) || []).length, 1);
  assert.doesNotMatch(receiptMarkup(context), /<path d="m7 5/);
});

test('receipt-only polling refreshes own loaded history across multiple pages without moving the forward cursor or counting new messages', async () => {
  const context = harness();
  const entries = Array.from({ length: 501 }, (_, index) => [1, 250].includes(index + 1) ? humanMessage(index + 1) : message(index + 1));
  for (const entry of entries) context.view.messages.set(String(entry.id), entry);
  context.view.cursor = 501;
  context.view.messages.set('future', humanMessage('future', { local: true }));
  let announcements = 0;
  const requests = [];
  context.sandbox.announce = () => announcements++;
  context.sandbox.nearBottom = () => true;
  context.sandbox.request = async path => {
    const query = new URLSearchParams(path.split('?')[1]);
    requests.push(query);
    if (!query.has('before_id')) return { messages: [] };
    const eligible = entries.filter(entry => entry.id > Number(query.get('since_id')) && entry.id < Number(query.get('before_id')));
    return { messages: eligible.slice(-Number(query.get('limit'))).map(entry => ({ ...entry, read_by: entry.sender_type === 'human' ? ['dev'] : [] })) };
  };
  await context.operations.pollMessages();
  assert.equal(context.view.cursor, 501);
  assert.equal(context.view.newCount, 0);
  assert.equal(context.view.messages.size, 502);
  assert.equal(announcements, 0);
  assert.equal(context.elements.transcript.scrollTop, 23);
  assert.deepEqual(Array.from(context.view.messages.get('1').read_by), ['dev']);
  assert.deepEqual(Array.from(context.view.messages.get('250').read_by), ['dev']);
  assert.equal((markup(context).match(/class="message-state receipt"/g) || []).length, 2);
  assert.equal([...markup(context).matchAll(/<span class="message-state receipt"[\s\S]*?<\/span>/g)].filter(match => (match[0].match(/<path\b/g) || []).length === 2).length, 2);
  assert.ok(requests.length >= 3, 'History more than one page old must be refreshed');
  assert.ok(requests.slice(1).every(query => Number(query.get('before_id')) <= 251), 'Receipt refresh must exclude trailing agent-only history');
  requests.length = 0;
  await context.operations.pollMessages();
  assert.equal(requests.length, 1, 'Fully read own messages need no further receipt refresh');
});

test('receipt refresh does not import history gaps or regress the forward GET cursor', async () => {
  const context = harness();
  context.view.messages.set('1', humanMessage(1));
  context.view.messages.set('9', humanMessage(9));
  context.view.cursor = 9;
  context.sandbox.request = async path => path.includes('before_id=') ? { messages: [humanMessage(1, { read_by: ['dev'] }), message(5), humanMessage(9, { read_by: ['dev'] })] } : { messages: [] };
  await context.operations.pollMessages();
  assert.equal(context.view.messages.has('5'), false);
  assert.equal(context.view.messages.size, 2);
  assert.equal(context.view.cursor, 9);
  assert.equal(context.view.newCount, 0);
});

test('retry transitions through spinner and acknowledgement without skipping a message before the POST result', async () => {
  const context = harness();
  const pending = humanMessage('retry', { local: true, failed: true, errorText: 'Failed fixture' });
  context.view.messages.set('4', message(4));
  context.view.messages.set('retry', pending);
  context.view.cursor = 4;
  let acknowledge;
  context.sandbox.request = () => new Promise(resolve => { acknowledge = resolve; });
  const retry = context.operations.sendLocal(1, pending);
  assert.match(markup(context), /message-state sending/);
  assert.doesNotMatch(markup(context), /Failed fixture|data-retry-message/);
  acknowledge(humanMessage(6));
  await retry;
  assert.equal(context.view.cursor, 4, 'POST acknowledgement must not advance the forward GET cursor');
  assert.equal(context.view.messages.has('retry'), false);
  assert.equal(receiptPathCount(context), 1);
  context.sandbox.request = async path => {
    if (!path.includes('before_id=')) {
      assert.match(path, /since_id=4&limit=100$/);
      return { messages: [message(5), humanMessage(6)] };
    }
    return { messages: [humanMessage(6, { read_by: ['dev'] })] };
  };
  await context.operations.pollMessages();
  assert.equal(context.view.messages.has('5'), true);
  assert.equal(context.view.cursor, 6);
  assert.equal(context.view.newCount, 1);
  assert.equal(receiptPathCount(context), 2);
});
