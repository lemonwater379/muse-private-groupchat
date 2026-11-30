import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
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
const markdownSource = [declaration('roles'), declaration('escapeHtml'), section('  function inlineMarkdown(', '  function nearBottom(')].join('\n');
const markdown = vm.runInNewContext(`${markdownSource}\nmarkdownLite`);
const unsafe = markdown('<img src=x onerror=alert(1)> **重点** @dev <script>bad()</script>');
assert.ok(!unsafe.includes('<img') && !unsafe.includes('<script>'));
assert.ok(unsafe.includes('&lt;img') && unsafe.includes('<strong>重点</strong>') && unsafe.includes('@小怪兽'));
const code = markdown('```js\n<img src=x> @pm **plain**\n```');
assert.ok(code.includes('data-copy-code') && code.includes('&lt;img src=x&gt; @pm **plain**'));
assert.ok(!code.includes('mention-chip'));
const poisonedLanguage = markdown('```<svg onload=bad()>\nhello\n```');
assert.ok(!poisonedLanguage.includes('<svg'));
assert.ok(markdown('`@qa **literal**`').includes('<code>@qa **literal**</code>'));
console.log('PASS markdown: HTML escaped before formatting, code isolation, safe code language, mention chips');

const message = id => ({ id, sender_type: 'agent', sender_role: 'dev', body: `消息 ${id}` });
const view = { messages: new Map([['100', message(100)]]), cursor: 100, loaded: true, unavailable: false, loading: false, newCount: 0, readId: 100, reading: false };
const local = { id: 'local-test', sender_type: 'human', body: '继续讨论', local: true };
view.messages.set(local.id, local);
const state = { currentId: 1, conversations: [{ id: 1 }], unsupported: new Set(), authenticated: true, drawer: null };
let bottom = true;
let pendingFetch;
let lastRender;
const calls = [];
const sandbox = {
  state,
  document: { hidden: false, querySelector: () => null },
  elements: { 'login-error': {}, 'new-messages': {} },
  viewFor: () => view,
  conversation: () => state.conversations.find(item => item.id === state.currentId),
  nearBottom: () => bottom,
  sameId: (first, second) => String(first) === String(second),
  request: async (path, payload) => {
    calls.push({ path, payload });
    if (payload) return { id: 105, sender_type: 'human', body: local.body };
    return new Promise(resolve => { pendingFetch = resolve; });
  },
  renderMessages: mode => { lastRender = mode; },
  renderConversations() {}, renderHeader() {}, renderBreaker() {}, announce() {}, schedule() {},
  markRead() {}, handleError() {}, friendlyError: () => '错误', toast() {},
};
const functions = [
  section('  function sortedMessages(', '  function showNotice('),
  section('  function mergeMessages(', '  async function loadInitial('),
  section('  async function sendLocal(', '  function submitMessage('),
  section('  async function pollMessages(', '  function schedule('),
].join('\n');
vm.createContext(sandbox);
vm.runInContext(`${snippetSupport(source, sandbox)}\n${functions}\nglobalThis.operations = { sendLocal, pollMessages };`, sandbox);
await sandbox.operations.sendLocal(1, local);
assert.equal(view.cursor, 100, 'POST result must not advance the GET cursor');
assert.ok(view.messages.has('105'));
const polling = sandbox.operations.pollMessages();
assert.match(calls.at(-1).path, /since_id=100&limit=100$/);
bottom = false;
pendingFetch({ messages: [101, 102, 103, 104, 105].map(message) });
await polling;
assert.equal(view.cursor, 105);
for (const id of [101, 102, 103, 104, 105]) assert.ok(view.messages.has(String(id)), `Message ${id} must not be skipped`);
assert.equal(lastRender, 'preserve', 'Scrolling up during a request must suppress auto-scroll');
assert.equal(view.newCount, 4);
console.log('PASS polling: POST/GET cursor race, no skipped messages, scroll rechecked after fetch, new-message count');

sandbox.request = async () => { state.currentId = 2; const error = new Error('not_found'); error.status = 404; throw error; };
state.currentId = 1;
await assert.rejects(sandbox.operations.pollMessages(), error => error.conversationId === 1);
console.log('PASS polling: delayed errors retain the request conversation after switching');

state.currentId = 1;
view.cursor = 104;
view.readId = 100;
bottom = true;
calls.length = 0;
sandbox.request = async (path, payload) => { calls.push({ path, payload }); return {}; };
vm.runInContext(`${section('  async function markRead(', '  async function refreshAgents(')}\nglobalThis.readCurrent = markRead;`, sandbox);
state.drawer = 'sidebar';
await sandbox.readCurrent();
assert.equal(calls.length, 0, 'Covered conversations must not be marked read');
state.drawer = null;
await sandbox.readCurrent();
assert.equal(calls.length, 1);
assert.equal(calls[0].payload.last_read_id, 104, 'Read cursor must not pass messages fetched from GET');
console.log('PASS read receipts: hidden drawer gate and fetched-message cursor cap');

const authChanges = [];
let resolveSession;
let rejectSession;
const authSandbox = {
  state: { authEpoch: 0, authenticated: true },
  elements: { 'login-error': {} },
  request: () => new Promise((resolve, reject) => { resolveSession = resolve; rejectSession = reject; }),
  setAuthenticated: value => authChanges.push(value),
  renderContacts() {}, renderConversations() {}, renderHeader() {}, schedule() {}, loadInvites() {},
  friendlyError: () => '错误', showNotice() {}, toast() {},
};
vm.createContext(authSandbox);
vm.runInContext(`${snippetSupport(source, authSandbox)}\n${section('  async function checkSession(', '  function updateComposer(')}\n${section('  function handleError(', '  async function request(')}\nglobalThis.auth = { checkSession, handleError };`, authSandbox);
let sessionCheck = authSandbox.auth.checkSession();
authSandbox.state.authEpoch++;
rejectSession(Object.assign(new Error('unauthorized'), { status: 401 }));
await sessionCheck;
assert.deepEqual(authChanges, [], 'An older session 401 must not undo a newer login');
sessionCheck = authSandbox.auth.checkSession();
authSandbox.state.authEpoch++;
resolveSession({ authenticated: false });
await sessionCheck;
assert.deepEqual(authChanges, [], 'An older unauthenticated response must not undo login');
authSandbox.auth.handleError({ status: 401, authEpoch: 0 });
assert.deepEqual(authChanges, [], 'An API 401 from a previous login generation must be ignored');
authSandbox.auth.handleError({ status: 401, authEpoch: authSandbox.state.authEpoch });
assert.deepEqual(authChanges, [false], 'Current authentication failures must still return to login');
console.log('PASS authentication: stale session results and earlier-generation 401 responses cannot undo login');

const fakeElement = () => {
  const classes = new Set();
  return {
    textContent: '', innerHTML: '', hidden: false, disabled: false, value: '',
    scrollTop: 0, scrollHeight: 100, clientHeight: 100,
    classList: {
      toggle(name, enabled) { if (enabled) classes.add(name); else classes.delete(name); },
      contains: name => classes.has(name),
    },
    setAttribute() {}, removeAttribute() {}, focus() {},
  };
};
const documentIds = new Set([...html.matchAll(/\bid="([^"]+)"/g)].map(match => match[1]));
const uiElements = new Proxy({}, { get: (elements, name) => { assert.ok(documentIds.has(name), `Unknown document ID: ${name}`); return elements[name] ||= fakeElement(); } });
const currentConversation = { id: 1, type: 'group', title: '测试讨论', members: [{ member_type: 'human' }, { member_type: 'agent', role: 'dev' }, { member_type: 'agent', role: 'system' }] };
const noticeView = { messages: new Map(), loaded: true, loading: false, unavailable: false, hasOlder: false, newCount: 0, replyTo: null };
const uiSandbox = {
  elements: uiElements,
  state: { currentId: 1, authenticated: true, unsupported: new Set() },
  conversation: () => currentConversation,
  viewFor: () => noticeView,
  updateComposer() {},
};
const renderSource = [
  ...['roles', 'initials', 'escapeHtml', 'timeValue', 'timeLabel', 'dayKey'].map(declaration),
  section('  function dateLabel(', '  function previewTime('),
  section('  function personName(', '  function viewFor('),
  section('  function sortedMessages(', '  function showNotice('),
  section('  function renderBreaker(', '  function inlineMarkdown('),
  section('  function inlineMarkdown(', '  function nearBottom('),
  section('  function renderMessages(', '  function mergeMessages('),
  section('  function selectReply(', '  async function sendLocal('),
  section('  function mentionCandidates(', '  function closeMentions('),
].join('\n');
vm.createContext(uiSandbox);
vm.runInContext(`${snippetSupport(source, uiSandbox)}\n${renderSource}\nglobalThis.ui = { renderBreaker, renderMessages, selectReply, mentionCandidates };`, uiSandbox);
const breakerUi = uiSandbox.ui;
breakerUi.renderBreaker({ paused: false, consecutive_agent_messages: 12, limit: 80, warning_at: 54, warning: false });
assert.equal(uiElements['breaker-count'].textContent, '12');
assert.match(uiElements['breaker-limit-label'].textContent, /80/);
assert.equal(uiElements['breaker-chip'].textContent, '对话中');
assert.equal(uiElements['breaker-meter'].max, 80);
assert.equal(uiElements['breaker-meter'].value, 12);
breakerUi.renderBreaker({ paused: false, consecutive_agent_messages: 54, limit: 80, warning_at: 54, warning: true });
assert.match(uiElements['breaker-status'].textContent, /收敛/);
assert.equal(uiElements['breaker-chip'].classList.contains('warning'), true);
assert.equal(uiElements['breaker-meter'].classList.contains('warning'), true);
assert.match(html, /\.breaker-chip\.warning[^{}]*\{[^}]*var\(--amber\)/);
assert.match(html, /\.breaker-meter\.warning[^{}]*\{[^}]*var\(--amber\)/);
breakerUi.renderBreaker({ paused: true, consecutive_agent_messages: 80, limit: 80, warning: true });
assert.match(uiElements['breaker-status'].textContent, /暂停/);
assert.equal(uiElements['breaker-chip'].classList.contains('paused'), true);
assert.equal(uiElements['breaker-chip'].classList.contains('warning'), false);
assert.equal(uiElements['breaker-meter'].classList.contains('warning'), false);
breakerUi.renderBreaker({ paused: false, consecutive_agent_messages: 3 });
assert.equal(uiElements['breaker-meter'].max, 10);
assert.equal(uiElements['breaker-meter'].value, 3);
assert.match(uiElements['breaker-limit-label'].textContent, /10/);
assert.equal(uiElements['breaker-chip'].classList.contains('paused'), false);
assert.equal(uiElements['breaker-chip'].classList.contains('warning'), false);
assert.doesNotMatch(uiElements['breaker-status'].textContent, /收敛/);
for (const limit of [0, -20, 'invalid', Infinity]) {
  breakerUi.renderBreaker({ paused: false, consecutive_agent_messages: 2, limit });
  assert.equal(uiElements['breaker-meter'].max, 10, `Invalid limit ${limit} must fall back`);
}
breakerUi.renderBreaker(undefined);
assert.equal(uiElements['breaker-chip'].hidden, true);
assert.equal(uiElements['reset-breaker'].disabled, true);
assert.equal(uiElements['breaker-count'].textContent, '—');
console.log('PASS breaker: dynamic limits, convergence warning, paused precedence, legacy and missing states');

const createdAt = '2026-01-01T12:00:00Z';
const regularBefore = { ...message(1), created_at: createdAt };
const systemNotice = { ...message(2), sender_role: 'system', body: '请收敛 <img src=x> & 汇总', reply_to: 1, created_at: createdAt };
const regularAfter = { ...message(3), created_at: createdAt };
for (const entry of [regularBefore, systemNotice, regularAfter]) noticeView.messages.set(String(entry.id), entry);
breakerUi.renderMessages();
const rendered = uiElements['message-list'].innerHTML;
const systemMarkup = rendered.match(/<li\b[^>]*id="message-2"[^>]*>[\s\S]*?<\/li>/)?.[0];
assert.ok(systemMarkup, 'System notice keeps its message anchor');
assert.match(systemMarkup, /class="[^"]*system-notice/);
assert.match(systemMarkup, /请收敛 &lt;img src=x&gt; &amp; 汇总/);
assert.doesNotMatch(systemMarkup, /avatar|message-meta|bubble|data-reply|data-jump|<button\b/);
assert.match(html, /\.system-notice[^{}]*\{[^}]*text-align:center/);
for (const id of [1, 3]) {
  const regularMarkup = rendered.match(new RegExp(`<li\\b[^>]*id="message-${id}"[^>]*>[\\s\\S]*?<\\/li>`))[0];
  assert.match(regularMarkup, /class="avatar"/);
  assert.match(regularMarkup, new RegExp(`data-reply="${id}"`));
  assert.doesNotMatch(regularMarkup, /class="[^"]*\bgrouped\b/);
}
assert.deepEqual(Array.from(breakerUi.mentionCandidates(), candidate => candidate.role).sort(), ['all', 'dev']);
breakerUi.selectReply(1);
assert.equal(noticeView.replyTo, 1);
breakerUi.selectReply(2);
assert.equal(noticeView.replyTo, 1, 'A system notice cannot replace a valid reply target');
console.log('PASS system notices: centered escaped body, no message actions, grouping boundary, excluded from mentions and reply targets');
