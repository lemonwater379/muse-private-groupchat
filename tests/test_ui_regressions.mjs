import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import { snippetSupport, uiSource } from './ui_test_helpers.mjs';

const html = readFileSync(new URL('../server-rust/src/index.html', import.meta.url), 'utf8');
const source = uiSource(html);
const declaration = name => source.split('\n').find(line => line.trimStart().startsWith(`const ${name} =`));
function section(start, end) {
  const from = source.indexOf(start);
  const until = source.indexOf(end, from + start.length);
  assert.ok(from >= 0 && until > from, `Cannot locate ${start}`);
  return source.slice(from, until);
}
function run(functions, sandbox, exports) {
  vm.createContext(sandbox);
  vm.runInContext(`${snippetSupport(source, sandbox)}\n${functions}\nglobalThis.operations = { ${exports} };`, sandbox);
  return sandbox.operations;
}
const sameId = (first, second) => String(first) === String(second);
const message = id => ({ id, sender_type: 'agent', sender_role: 'dev', body: '测试消息' });

test('autocomplete inserts the displayed name for every member and the group mention', () => {
  const view = {};
  const input = {
    value: '@', focus() {},
    setRangeText(text, start, end) { this.value = this.value.slice(0, start) + text + this.value.slice(end); },
  };
  const sandbox = { state: {}, elements: { 'message-body': input }, viewFor: () => view, closeMentions() {}, updateComposer() {} };
  const operations = run(section('  function chooseMention(', '  async function jumpToMessage('), sandbox, 'chooseMention');
  for (const [role, name] of Object.entries({ pm: 'Muse', dev: '小怪兽', qa: '零', ops: '守岸人', human: 'tang', all: '所有人' })) {
    input.value = '@';
    sandbox.state.mention = { start: 0, end: 1, candidates: [{ role, name }] };
    operations.chooseMention(0);
    assert.equal(input.value, `@${name} `);
    assert.equal(view.draft, input.value);
  }
});

test('canonical and legacy mentions have matching chips and complete Unicode token boundaries', () => {
  const sandbox = {};
  const operations = run([
    declaration('roles'), declaration('escapeHtml'),
    section('  function inlineMarkdown(', '  function nearBottom('),
  ].join('\n'), sandbox, 'markdownLite, snippet');
  const rendered = operations.markdownLite('@tang @human @Muse @pm @小怪兽 @dev @零 @qa @守岸人 @ops @所有人 @all');
  for (const name of ['tang', 'Muse', '小怪兽', '零', '守岸人', '所有人']) {
    assert.equal((rendered.match(new RegExp(`class="mention-chip">@${name}<`, 'g')) || []).length, 2);
  }
  assert.doesNotMatch(operations.markdownLite('someone@pm.invalid @developer @tangent @小怪兽继续'), /mention-chip/);
  assert.doesNotMatch(operations.markdownLite('`@human`\n```text\n@dev\n```'), /mention-chip/);
  assert.equal(operations.snippet('@human @dev', 100), '@tang @小怪兽');
  assert.equal(operations.snippet('@human 🦀🦀🦀', 8), '@tang 🦀🦀…');
  assert.equal(operations.snippet('🦀'.repeat(91), 90), '🦀'.repeat(90) + '…');
});

test('redeemed boolean and all other real invitation states render without a revoke action', async () => {
  const sandbox = {
    state: { authenticated: true, unsupported: new Set() }, elements: { invites: {} },
    request: async () => ({ invites: [
      { id: 1, role: 'dev', redeemed: true },
      { id: 2, role: 'qa', revoked: true },
      { id: 3, role: 'ops', expires_at: '2000-01-01T00:00:00Z' },
      { id: 4, role: 'pm', expires_at: '2999-01-01T00:00:00Z' },
    ] }), dateLabel: () => '测试日期', timeLabel: () => '00:00',
  };
  const operations = run([
    declaration('roles'), declaration('escapeHtml'), declaration('timeValue'),
    section('  async function loadInvites(', '  function confirmAction('),
  ].join('\n'), sandbox, 'loadInvites');
  await operations.loadInvites();
  assert.match(sandbox.elements.invites.innerHTML, /已使用/);
  assert.match(sandbox.elements.invites.innerHTML, /已撤销/);
  assert.match(sandbox.elements.invites.innerHTML, /已过期/);
  assert.doesNotMatch(sandbox.elements.invites.innerHTML, /data-revoke-invite="[123]"/);
  assert.match(sandbox.elements.invites.innerHTML, /data-revoke-invite="4"/);
});

test('a read acknowledgement preserves concurrently received unread messages and invalidates old list snapshots', async () => {
  const view = { messages: new Map([['100', message(100)]]), cursor: 100, readId: 0, reading: false, newCount: 0 };
  const conversation = { id: 1, last_message: message(100), unread_count: 1 };
  const sandbox = {
    state: { authenticated: true, currentId: 1, drawer: null, unsupported: new Set(), conversations: [conversation], conversationRevision: 0 },
    document: { hidden: false, querySelector: () => null }, elements: { 'new-messages': {} },
    viewFor: () => view, nearBottom: () => true, sameId, conversation: () => conversation, renderConversations() {},
  };
  let acknowledge;
  sandbox.request = () => new Promise(resolve => { acknowledge = resolve; });
  const operations = run([
    section('  function sortedMessages(', '  function showNotice('),
    section('  async function markRead(', '  async function refreshAgents('),
  ].join('\n'), sandbox, 'markRead');
  const pending = operations.markRead();
  view.messages.set('101', message(101));
  view.cursor = 101;
  view.newCount = 1;
  conversation.last_message = message(101);
  conversation.unread_count = 2;
  acknowledge({ ok: true, last_read_id: 100, unread_count: 1 });
  await pending;
  assert.equal(view.readId, 100);
  assert.ok(conversation.unread_count >= 1);
  assert.equal(view.newCount, 1);
  assert.equal(sandbox.elements['new-messages'].hidden, false);
  assert.ok(sandbox.state.conversationRevision > 0);
});

test('read acknowledgements do not invent unread for human or system events or overwrite newer list counts', async () => {
  for (const sender_role of ['human', 'system', 'dev']) {
    const view = { messages: new Map([['100', message(100)]]), cursor: 100, readId: 0, reading: false, newCount: 0 };
    const original = { id: 1, last_message: message(100), unread_count: 0 };
    const sandbox = {
      state: { authenticated: true, currentId: 1, drawer: null, unsupported: new Set(), conversations: [original], conversationRevision: 0 },
      document: { hidden: false, querySelector: () => null }, elements: { 'new-messages': {} },
      viewFor: () => view, nearBottom: () => true, sameId, conversation: () => original, renderConversations() {},
    };
    let acknowledge;
    sandbox.request = () => new Promise(resolve => { acknowledge = resolve; });
    const operations = run([
      section('  function sortedMessages(', '  function showNotice('),
      section('  async function markRead(', '  async function refreshAgents('),
    ].join('\n'), sandbox, 'markRead');
    const pending = operations.markRead();
    if (sender_role === 'dev') sandbox.state.conversations = [{ id: 1, last_message: message(105), unread_count: 5 }];
    else original.last_message = { ...message(101), sender_role };
    acknowledge({ last_read_id: 100, unread_count: 0 });
    await pending;
    assert.equal(sandbox.state.conversations[0].unread_count, sender_role === 'dev' ? 5 : 0, sender_role);
  }
});

test('a read acknowledgement clears replacement list metadata when every message is covered', async () => {
  const view = { messages: new Map([['100', message(100)]]), cursor: 100, readId: 0, reading: false, newCount: 0 };
  const original = { id: 1, last_message: message(100), unread_count: 1 };
  const sandbox = {
    state: { authenticated: true, authEpoch: 1, currentId: 1, drawer: null, unsupported: new Set(), conversations: [original], conversationRevision: 0 },
    document: { hidden: false, querySelector: () => null }, elements: { 'new-messages': {} },
    viewFor: () => view, nearBottom: () => true, sameId, renderConversations() {},
  };
  sandbox.conversation = () => sandbox.state.conversations[0];
  let acknowledge;
  sandbox.request = () => new Promise(resolve => { acknowledge = resolve; });
  const operations = run([
    section('  function sortedMessages(', '  function showNotice('),
    section('  async function markRead(', '  async function refreshAgents('),
  ].join('\n'), sandbox, 'markRead');
  const pending = operations.markRead();
  sandbox.state.conversations = [{ id: 1, last_message: message(100), unread_count: 1 }];
  acknowledge({ last_read_id: 100, unread_count: 0 });
  await pending;
  assert.equal(view.readId, 100);
  assert.equal(sandbox.state.conversations[0].unread_count, 0);
});

test('successful API responses from an earlier login generation cannot expose an invite', async () => {
  let deliver;
  const sandbox = {
    state: { authEpoch: 1 }, base: new URL('https://muse.invalid/'),
    fetch: () => new Promise(resolve => { deliver = resolve; }),
    AbortController, URL, setTimeout, clearTimeout,
  };
  const operations = run(section('  async function request(', '  function setAuthenticated('), sandbox, 'request');
  const pending = operations.request('admin/invites', { role: 'dev' });
  sandbox.state.authEpoch++;
  deliver({ ok: true, json: async () => ({ code: 'synthetic-invite-fixture' }) });
  await assert.rejects(pending, error => error.authEpoch === 1);
});

test('a session expiry queued after request completion cannot apply stale conversation state', async () => {
  for (const status of [200, 404]) {
    let deliver;
    let signalReady;
    const ready = new Promise(resolve => { signalReady = resolve; });
    const state = { authenticated: true, authEpoch: 2, conversationRevision: 0, unsupported: new Set(), conversations: [], currentId: 1 };
    const fetch = async () => ({ ok: status === 200, status, json: () => new Promise(resolve => { deliver = resolve; signalReady(); }) });
    const rendered = [];
    const fixture = { state, elements: {} };
    const operations = Function('state', 'elements', 'fetch', 'base', 'renderConversations', 'renderHeader', 'conversation', 'renderMessages', 'showNotice', 'friendlyError', [
      snippetSupport(source, fixture),
      section('  async function request(', '  function setAuthenticated('),
      section('  async function refreshConversations(', '  async function pollMessages('),
      'return { refreshConversations };',
    ].join('\n'))(fixture.state, fixture.elements, fetch, 'https://muse.invalid/', () => rendered.push('conversations'), () => rendered.push('header'), () => ({ id: 1 }), () => rendered.push('messages'), () => rendered.push('notice'), () => '测试错误');
    const pending = operations.refreshConversations();
    await ready;
    deliver(status === 200 ? { conversations: [{ id: 7, title: '测试会话' }] } : { error: 'not_found' });
    queueMicrotask(() => { state.authEpoch++; state.authenticated = false; });
    await pending;
    assert.equal(state.authEpoch, 3);
    assert.deepEqual(state.conversations, [], String(status));
    assert.deepEqual([...state.unsupported], [], String(status));
    assert.deepEqual(rendered, [], String(status));
  }
});

test('DM and group creation ignore responses from an earlier login generation', async () => {
  for (const kind of ['dm', 'group']) {
    let deliver;
    const applied = [];
    const sandbox = {
      state: { authenticated: true, authEpoch: 1, conversations: [] },
      request: () => new Promise(resolve => { deliver = resolve; }),
      upsertConversation: () => applied.push('upsert'), openConversation: async () => applied.push('open'),
      schedule: () => applied.push('schedule'), handleError: error => { throw error; },
    };
    let pending;
    if (kind === 'dm') {
      const operations = run(section('  async function openDm(', '  async function markRead('), sandbox, 'openDm');
      pending = operations.openDm('dev', { disabled: false });
    } else {
      let handler;
      sandbox.elements = {
        'group-form': { addEventListener: (_event, callback) => { handler = callback; }, reset: () => applied.push('reset') },
        'group-name': { value: '测试群聊' }, 'group-choices': { querySelectorAll: () => [{ value: 'dev' }] },
        'create-group': { disabled: false }, 'group-error': { textContent: '' },
        'group-dialog': { close: () => applied.push('close') },
      };
      run(section("  elements['group-form'].addEventListener(", "  elements['invite-form'].addEventListener("), sandbox, '');
      pending = handler({ preventDefault() {} });
    }
    deliver({ id: 7, type: kind });
    sandbox.state.authEpoch++;
    sandbox.state.authenticated = false;
    await pending;
    assert.deepEqual(applied, [], kind);
  }
});

test('invite submission rechecks the login generation after the awaited request resumes', async () => {
  let handler;
  let deliver;
  const elements = new Proxy({}, { get: (entries, name) => entries[name] ||= { textContent: '', value: name === 'invite-role' ? 'dev' : '24', addEventListener: (_event, callback) => { handler = callback; }, focus() {} } });
  const response = { code: 'synthetic-private-invite' };
  const sandbox = {
    state: { authEpoch: 1, authenticated: true, unsupported: new Set() }, elements,
    hideInvite() {}, handleError() {}, loadInvites() {}, dateLabel: () => '', timeLabel: () => '',
    request: () => new Promise(resolve => { deliver = resolve; }),
  };
  run(section("  elements['invite-form'].addEventListener(", "  elements['copy-invite'].addEventListener("), sandbox, '');
  const pending = handler({ preventDefault() {} });
  deliver(response);
  sandbox.state.authEpoch++;
  sandbox.state.authenticated = false;
  await pending;
  assert.equal(elements['invite-code'].textContent, '');
});

test('payload limits and administration conflicts receive actionable errors', () => {
  const operations = run(section('  function friendlyError(', '  function handleError('), { featureName: () => '测试功能' }, 'friendlyError');
  assert.match(operations.friendlyError({ status: 413 }), /过大|长度|大小/);
  assert.match(operations.friendlyError({ status: 409 }), /状态|处理|刷新/);
});

test('breaker reset has one explicit room target and never falls back to the lobby', async () => {
  const calls = [];
  let handler;
  const sandbox = {
    state: { currentId: 7, conversations: [{ id: 7, breaker: {} }] },
    elements: { 'reset-breaker': { addEventListener: (_event, callback) => { handler = callback; } } },
    request: async (path, payload) => { calls.push({ path, payload }); throw Object.assign(new Error('invalid_request'), { status: 400 }); },
    sameId, conversation: () => ({ breaker: {} }), handleError() {}, renderBreaker() {}, toast() {}, schedule() {},
  };
  run(section("  elements['reset-breaker'].addEventListener(", '  document.querySelectorAll(\'[data-close]\')'), sandbox, '');
  await handler();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].path, 'conversations/7/breaker/reset');
});
