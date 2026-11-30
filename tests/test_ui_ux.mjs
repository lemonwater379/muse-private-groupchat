import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import { exposeState, uiSource } from './ui_test_helpers.mjs';

const html = readFileSync(new URL('../server-rust/src/index.html', import.meta.url), 'utf8');
const source = uiSource(html);
const prefix = source.slice(0, source.indexOf("  elements['login-form'].addEventListener("));
const eventSource = source.slice(prefix.length, source.lastIndexOf('  applyTheme(theme);'));
const functions = [...prefix.matchAll(/^  (?:async )?function (\w+)\(/gm)].map(match => match[1]);
const message = (id, extra = {}) => ({ id, sender_type: 'agent', sender_role: 'dev', body: `合成消息 ${id}`, created_at: '2026-01-01T12:00:00Z', ...extra });
const room = (id, extra = {}) => ({ id, type: 'group', title: `合成群 ${id}`, members: [{ member_type: 'human', role: 'human' }, { member_type: 'agent', role: 'dev' }], unread_count: 0, last_read_id: 0, pinned: false, archived: false, ...extra });

function harness(options = {}) {
  const entries = new Map(options.storage || []);
  const listeners = new Map();
  const document = {
    hidden: false, activeElement: null, documentElement: { dataset: {} },
    querySelector: selector => selector === 'dialog[open]' ? Object.values(elements).find(element => element.open) || null : null,
    querySelectorAll: selector => selector === '[id]' ? Object.values(elements) : selector === 'dialog[open]' ? Object.values(elements).filter(element => element.open) : selector === '.theme-toggle' ? themeToggles : [],
    getElementById: id => elements[id] || null,
    addEventListener: (event, handler) => listeners.set(`document:${event}`, handler),
  };
  function makeElement(id) {
    const classes = new Set();
    const attributes = new Map();
    return {
      id, value: '', textContent: '', innerHTML: '', hidden: false, disabled: false, inert: false, open: false, dataset: {},
      scrollTop: 0, scrollHeight: 1000, clientHeight: 300, selectionStart: 0, selectionEnd: 0, isConnected: true,
      classList: {
        add: (...names) => names.forEach(name => classes.add(name)),
        remove: (...names) => names.forEach(name => classes.delete(name)),
        contains: name => classes.has(name),
        toggle(name, force) { const enabled = force === undefined ? !classes.has(name) : force; if (enabled) classes.add(name); else classes.delete(name); return enabled; },
      },
      setAttribute: (name, value) => attributes.set(name, String(value)),
      getAttribute: name => attributes.get(name) ?? null,
      removeAttribute: name => attributes.delete(name),
      addEventListener: (event, handler) => listeners.set(`${id}:${event}`, handler),
      contains: element => element === document.activeElement && element?.container === id,
      querySelector: () => ({ focus() {} }), querySelectorAll: () => [],
      focus() { document.activeElement = this; }, select() { this.selected = true; },
      showModal() { this.open = true; }, close() { this.open = false; },
      getClientRects: () => [1], scrollIntoView() {},
      setRangeText(value, start, end) { this.value = this.value.slice(0, start) + value + this.value.slice(end); this.selectionStart = this.selectionEnd = start + value.length; },
    };
  }
  const elements = Object.fromEntries([...html.matchAll(/\bid="([^"]+)"/g)].map(match => [match[1], makeElement(match[1])]));
  document.body = makeElement('body');
  document.documentElement.style = { setProperty() {} };
  const themeToggles = [makeElement('login-theme'), makeElement('sidebar-theme')];
  const media = new Map();
  const calls = [];
  const context = {
    document, URL, AbortController,
    localStorage: {
      getItem(key) { if (options.storageThrows) throw new Error('storage unavailable'); return entries.get(key) ?? null; },
      setItem(key, value) { if (options.storageThrows) throw new Error('storage unavailable'); entries.set(key, String(value)); },
      removeItem(key) { if (options.storageThrows) throw new Error('storage unavailable'); entries.delete(key); },
    },
    window: {
      location: { href: 'https://muse.invalid/chat/' },
      matchMedia(query) { const item = { matches: false, addEventListener() {} }; media.set(query, item); return item; },
      addEventListener: (event, handler) => listeners.set(`window:${event}`, handler),
    },
    setTimeout: () => 1, clearTimeout() {},
    fetch: async (url, request) => { calls.push({ url: String(url), options: request }); return { ok: true, status: 200, json: async () => ({}) }; },
  };
  vm.createContext(context);
  vm.runInContext(`${prefix}\n${options.bindEvents ? eventSource : ''}\nglobalThis.ui = { state, elements, mobile, compact, ${functions.join(', ')} };\n})();`, context);
  exposeState(context.ui.state);
  context.ui.state.authenticated = true;
  context.ui.state.authEpoch = 1;
  context.ui.state.conversations = [room(1), room(2)];
  context.ui.state.currentId = 1;
  return { ...context.ui, context, entries, listeners, media, calls, themeToggles };
}

test('theme switches synchronize the visible theme, accessible state, label and saved preference', () => {
  const context = harness({ bindEvents: true });
  context.applyTheme('dark');
  assert.equal(context.context.document.documentElement.dataset.theme, 'dark');
  for (const button of context.themeToggles) {
    assert.equal(button.getAttribute('role'), 'switch');
    assert.equal(button.getAttribute('aria-checked'), 'false');
    assert.match(button.getAttribute('aria-label'), /浅色/);
  }
  context.listeners.get('login-theme:click')();
  assert.equal(context.context.document.documentElement.dataset.theme, 'light');
  assert.equal(context.entries.get('muse-theme'), 'light');
  for (const button of context.themeToggles) {
    assert.equal(button.getAttribute('aria-checked'), 'true');
    assert.match(button.getAttribute('aria-label'), /深色/);
  }
  context.listeners.get('sidebar-theme:click')();
  assert.equal(context.context.document.documentElement.dataset.theme, 'dark');
  assert.ok(context.themeToggles.every(button => button.getAttribute('aria-checked') === 'false'));
  assert.doesNotThrow(() => harness({ storageThrows: true }).applyTheme('light'));
});

test('mention candidates exclude the human sender while mentions resolve to public display names', () => {
  const context = harness();
  context.state.conversations[0].members = ['human', 'pm', 'dev', 'qa', 'ops', 'system'].map(role => ({ member_type: role === 'human' ? 'human' : 'agent', role }));
  const candidates = Array.from(context.mentionCandidates(), candidate => [candidate.role, candidate.name]);
  assert.deepEqual(candidates, [['pm', 'Muse'], ['dev', '小怪兽'], ['qa', '零'], ['ops', '守岸人'], ['all', '所有人']]);
  const input = context.elements['message-body'];
  for (const query of ['@tang', '@human', '@我']) {
    input.value = query;
    input.selectionStart = input.selectionEnd = query.length;
    context.updateMentions();
    assert.equal(context.elements['mention-list'].hidden, true, `${query} cannot mention the sender`);
  }
  for (const [query, expected] of [['@pm', '@Muse '], ['@dev', '@小怪兽 '], ['@qa', '@零 '], ['@ops', '@守岸人 '], ['@all', '@所有人 ']]) {
    input.value = query;
    input.selectionStart = input.selectionEnd = query.length;
    context.updateMentions();
    const markup = context.elements['mention-list'].innerHTML;
    assert.doesNotMatch(markup.replace(/<[^>]*>/g, ''), /@(pm|dev|qa|ops|human|我)\b/i);
    context.chooseMention(0);
    assert.equal(input.value, expected);
  }
  context.state.currentId = 2;
  context.state.conversations[1].type = 'dm';
  assert.deepEqual(Array.from(context.mentionCandidates(), candidate => candidate.name), ['小怪兽']);
  assert.equal(context.personName({ sender_type: 'human', sender_role: 'human', display_name: '你 · 管理员' }), 'tang');
  assert.equal(context.formatMentions('@human @我'), '@tang @tang', 'Agent-authored legacy human mentions use tang');
});

test('legacy human mentions render as @tang in chips and compact message previews', () => {
  const context = harness();
  const mentions = '@human @我 @tang @pm @dev @qa @ops @all';
  const expected = '@tang @tang @tang @Muse @小怪兽 @零 @守岸人 @所有人';
  assert.equal(context.formatMentions(mentions), expected);
  assert.equal(context.snippet(mentions, 200), expected);
  const markup = context.markdownLite(mentions);
  assert.equal(markup.replace(/<[^>]*>/g, ''), expected);
  assert.equal((markup.match(/class="mention-chip"/g) || []).length, 8);
  assert.equal(context.personName({ sender_type: 'human', display_name: '你 · 管理员' }), 'tang');
  assert.equal(context.personName({ member_type: 'human', display_name: 'human' }), 'tang');
});

test('member, invite, breaker and system notice surfaces expose display names without internal roles', async () => {
  const context = harness();
  const names = ['tang', 'Muse', '小怪兽', '零', '守岸人'];
  context.state.conversations[0].members = ['human', 'pm', 'dev', 'qa', 'ops'].map(role => ({ member_type: role === 'human' ? 'human' : 'agent', role, display_name: role }));
  context.state.conversations[0].breaker = { paused: true, warning: false, consecutive_agent_messages: 10, limit: 10 };
  context.renderContacts();
  context.renderHeader();
  const view = context.viewFor(1);
  view.loaded = true;
  view.messages.set('90', message(90, { sender_role: 'system', body: '系统预警：本会话智能体连续发言已达 8/10 条，请收敛并给出阶段结论与下一步。' }));
  view.messages.set('91', message(91, { sender_role: 'system', body: '系统通知：本会话已暂停，等待本周管理代理处理。' }));
  view.messages.set('92', message(92, { sender_role: 'system', body: '管理代理 Muse 重置断路器：完成阶段总结。' }));
  context.renderMessages();
  context.context.fetch = async () => ({ ok: true, status: 200, json: async () => ({ invites: ['pm', 'dev', 'qa', 'ops'].map((role, index) => ({ id: index + 1, role, expires_at: '2030-01-01T00:00:00Z' })) }) });
  await context.loadInvites();
  const presentation = markup => [markup.replace(/<[^>]*>/g, ''), ...[...markup.matchAll(/(?:aria-[a-z-]+|title|placeholder|alt)="([^"]*)"/g)].map(match => match[1])].join(' ');
  const surfaces = [context.elements.contacts.innerHTML, context.elements.members.innerHTML, context.elements.invites.innerHTML,
    context.elements['breaker-status'].textContent, context.elements['breaker-help'].textContent,
    context.elements['message-list'].innerHTML,
    html.replace(/<script\b[^>]*>[\s\S]*?<\/script>|<style\b[^>]*>[\s\S]*?<\/style>/g, '')];
  for (const markup of surfaces) assert.doesNotMatch(presentation(markup), /\b(?:pm|dev|qa|ops|OPDEV|human)\b|@(?:human|我)|你\s*·\s*管理员/i);
  for (const name of names) assert.ok(presentation(context.elements.members.innerHTML).includes(name));
  for (const name of names.slice(1)) assert.ok(presentation(context.elements.invites.innerHTML).includes(name));
  const humanMember = context.elements.members.innerHTML.match(/<div class="member">[\s\S]*?<\/div>/)?.[0] || '';
  assert.match(humanMember.replace(/<[^>]*>/g, ''), /tang/);
  assert.doesNotMatch(presentation(humanMember), /你\s*·\s*管理员|\bhuman\b/i);
  assert.match(humanMember, /title="tang"/);
  assert.match(humanMember, /aria-label="tang"/);
});

test('per-conversation drafts survive reload, stay isolated, and blank saves remove old content', () => {
  const first = harness();
  first.elements['message-body'].value = '第一群的合成草稿';
  first.saveDraft();
  first.state.currentId = 2;
  first.elements['message-body'].value = '第二群的合成草稿';
  first.saveDraft();
  const reloaded = harness({ storage: first.entries });
  assert.equal(reloaded.viewFor(1).draft, '第一群的合成草稿');
  assert.equal(reloaded.viewFor(2).draft, '第二群的合成草稿');
  first.state.currentId = 1;
  first.elements['message-body'].value = '';
  first.saveDraft();
  const cleared = harness({ storage: first.entries });
  assert.equal(cleared.viewFor(1).draft, '');
  assert.equal(cleared.viewFor(2).draft, '第二群的合成草稿');
});

test('draft editing remains available when browser storage is blocked', () => {
  const context = harness({ storageThrows: true });
  context.elements['message-body'].value = '仅保留在内存的合成草稿';
  assert.doesNotThrow(() => context.saveDraft());
  assert.equal(context.viewFor(1).draft, '仅保留在内存的合成草稿');
});

test('typing persists immediately and sending cannot erase a newer draft after acknowledgement', async () => {
  const context = harness({ bindEvents: true });
  context.elements['message-body'].value = '准备发送的合成内容';
  context.listeners.get('message-body:input')();
  assert.equal(harness({ storage: context.entries }).viewFor(1).draft, '准备发送的合成内容');
  const deliver = deferredFetch(context);
  context.submitMessage({ preventDefault() {} });
  assert.equal(harness({ storage: context.entries }).viewFor(1).draft, '');
  context.elements['message-body'].value = '发送期间写入的新草稿';
  context.listeners.get('message-body:input')();
  deliver(message(101, { sender_type: 'human', sender_role: 'human', body: '准备发送的合成内容' }));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(context.elements['message-body'].value, '发送期间写入的新草稿');
  assert.equal(harness({ storage: context.entries }).viewFor(1).draft, '发送期间写入的新草稿');
});

test('presence follows inbox polling and expires independently of message activity', () => {
  const context = harness();
  const fresh = new Date(Date.now() - 10000).toISOString();
  const stale = new Date(Date.now() - 181000).toISOString();
  context.state.agents.set('dev', { has_active_token: true, last_seen: fresh, last_message_at: null, online: true });
  assert.equal(context.agentStatus('dev').className, 'online');
  context.state.agents.set('dev', { has_active_token: true, last_seen: stale, last_message_at: fresh, online: false });
  assert.notEqual(context.agentStatus('dev').className, 'online');
  context.state.agents.set('dev', { has_active_token: true, last_seen: null, last_message_at: fresh, online: false });
  assert.notEqual(context.agentStatus('dev').className, 'online');
  context.state.agents.set('dev', { has_active_token: false, last_seen: fresh, online: true });
  assert.notEqual(context.agentStatus('dev').className, 'online');
});

test('normal conversation navigation separates pinned rooms and hides archived rooms without deleting them', () => {
  const context = harness();
  context.state.conversations = [
    room(1, { title: '较新的普通群', last_message: message(30) }),
    room(2, { title: '最旧但置顶的群', last_message: message(10), pinned: true }),
    room(3, { title: '已归档的合成群', last_message: message(40), archived: true }),
  ];
  context.renderConversations();
  const markup = context.elements.conversations.innerHTML;
  assert.match(markup, /置顶/);
  assert.match(markup, /最近/);
  assert.ok(markup.indexOf('data-conversation="2"') < markup.indexOf('data-conversation="1"'));
  assert.doesNotMatch(markup, /data-conversation="3"/);
  assert.equal(context.state.conversations.length, 3);
});

test('conversation filtering matches titles and member names and keeps archived rooms recoverable', () => {
  const context = harness();
  context.state.conversations = [room(1, { title: '合成设计讨论' }), room(2, { title: '合成发布计划', archived: true })];
  context.elements['conversation-search'].value = '设计';
  context.renderConversations();
  assert.match(context.elements.conversations.innerHTML, /data-conversation="1"/);
  assert.doesNotMatch(context.elements.conversations.innerHTML, /data-conversation="2"/);
  context.elements['conversation-search'].value = '小怪兽';
  context.renderConversations();
  assert.match(context.elements.conversations.innerHTML, /data-conversation="1"/);
  context.elements['conversation-search'].value = '不存在的合成词';
  context.renderConversations();
  assert.doesNotMatch(context.elements.conversations.innerHTML, /data-conversation=/);
  assert.match(context.elements['conversation-notice'].textContent, /匹配|找到|结果/);
});

test('the archived-list control exposes saved conversations and returns to the normal list', () => {
  const context = harness({ bindEvents: true });
  context.state.conversations = [room(1), room(2, { archived: true })];
  context.renderConversations();
  assert.doesNotMatch(context.elements.conversations.innerHTML, /data-conversation="2"/);
  context.listeners.get('archived-toggle:click')();
  assert.match(context.elements.conversations.innerHTML, /data-conversation="2"/);
  assert.doesNotMatch(context.elements.conversations.innerHTML, /data-conversation="1"/);
  context.listeners.get('archived-toggle:click')();
  assert.match(context.elements.conversations.innerHTML, /data-conversation="1"/);
  assert.doesNotMatch(context.elements.conversations.innerHTML, /data-conversation="2"/);
});

test('desktop panel preferences persist independently and mobile drawers remain accessible', () => {
  const context = harness();
  context.togglePanel('sidebar');
  assert.equal(context.state.panels.sidebar, false);
  assert.equal(context.state.panels.details, true);
  context.togglePanel('details');
  const reloaded = harness({ storage: context.entries });
  assert.equal(reloaded.state.panels.sidebar, false);
  assert.equal(reloaded.state.panels.details, false);
  reloaded.applyPanels();
  assert.equal(reloaded.elements.sidebar.inert, true);
  assert.equal(reloaded.elements.details.inert, true);
  reloaded.mobile.matches = true;
  reloaded.compact.matches = true;
  reloaded.openDrawer('sidebar');
  assert.equal(reloaded.elements.sidebar.inert, false);
  assert.equal(reloaded.elements.chat.inert, true);
  assert.equal(reloaded.elements.details.inert, true);
  reloaded.closeDrawer();
  assert.equal(reloaded.elements.sidebar.inert, true);
  assert.equal(reloaded.elements.chat.inert, false);
});

test('panel toggles work with blocked browser storage and Ctrl/Cmd+B toggles the sidebar', () => {
  const context = harness({ storageThrows: true });
  assert.doesNotThrow(() => context.togglePanel('sidebar'));
  for (const modifier of ['ctrlKey', 'metaKey']) {
    context.state.panels.sidebar = true;
    let prevented = false;
    context.handleShortcuts({ key: 'b', [modifier]: true, preventDefault() { prevented = true; } });
    assert.equal(prevented, true);
    assert.equal(context.state.panels.sidebar, false);
  }
  for (const modifier of ['ctrlKey', 'metaKey']) {
    context.state.panels.sidebar = false;
    let prevented = false;
    context.handleShortcuts({ key: 'k', [modifier]: true, preventDefault() { prevented = true; } });
    assert.equal(prevented, true);
    assert.equal(context.context.document.activeElement, context.elements['conversation-search']);
    assert.equal(context.state.panels.sidebar, true);
  }
  context.elements['search-dialog'].open = true;
  context.handleShortcuts({ key: 'Escape', preventDefault() {} });
  assert.equal(context.elements['search-dialog'].open, false);
});

test('closing a mobile sidebar drawer restores its opener while keeping the chat inert only when open', () => {
  const context = harness();
  context.mobile.matches = true;
  context.compact.matches = true;
  context.elements['message-body'].disabled = false;
  context.elements['open-sidebar'].focus();
  context.openDrawer('sidebar');
  assert.equal(context.elements.chat.inert, true);
  assert.equal(context.elements['drawer-backdrop'].hidden, false);
  context.closeDrawer();
  assert.equal(context.elements.chat.inert, false);
  assert.equal(context.elements['drawer-backdrop'].hidden, true);
  assert.equal(context.context.document.activeElement, context.elements['open-sidebar']);
});

test('Escape at a mobile viewport does not open hidden panels or change desktop preferences', () => {
  const context = harness();
  context.mobile.matches = true;
  context.compact.matches = true;
  context.handleShortcuts({ key: 'Escape', preventDefault() {} });
  assert.equal(context.state.drawer, null);
  assert.equal(context.state.panels.sidebar, true);
  assert.equal(context.state.panels.details, true);
  assert.equal(context.elements.sidebar.classList.contains('open'), false);
  assert.equal(context.elements.details.classList.contains('open'), false);
});

test('the unread divider uses a frozen boundary and ignores human and system messages', () => {
  const context = harness();
  const view = context.viewFor(1);
  view.loaded = true;
  view.unreadBoundary = 10;
  view.unreadActive = true;
  view.readId = 10;
  for (const entry of [message(10), message(11, { sender_type: 'human', sender_role: 'human' }), message(12, { sender_role: 'system' }), message(13), message(14)]) view.messages.set(String(entry.id), entry);
  context.renderMessages();
  const markup = context.elements['message-list'].innerHTML;
  assert.equal((markup.match(/以下为未读/g) || []).length, 1);
  assert.ok(markup.indexOf('message-12') < markup.indexOf('以下为未读'));
  assert.ok(markup.indexOf('以下为未读') < markup.indexOf('message-13'));
  view.readId = 14;
  context.renderMessages();
  assert.equal((context.elements['message-list'].innerHTML.match(/以下为未读/g) || []).length, 1);
  assert.equal(view.unreadBoundary, 10);
});

test('reopening a room cannot regress its divider behind an acknowledged read cursor', async () => {
  const context = harness();
  context.state.currentId = 2;
  context.state.conversations[0].last_read_id = 0;
  context.state.conversations[0].unread_count = 1;
  const view = context.viewFor(1);
  view.loaded = true;
  view.readId = 100;
  view.cursor = 101;
  view.messages.set('100', message(100));
  view.messages.set('101', message(101));
  await context.openConversation(1);
  assert.equal(view.unreadBoundary, 100);
  const markup = context.elements['message-list'].innerHTML;
  assert.ok(markup.indexOf('message-100') < markup.indexOf('以下为未读'));
  assert.ok(markup.indexOf('以下为未读') < markup.indexOf('message-101'));
});

test('jump to latest remains available while reading old messages without new arrivals', () => {
  const context = harness({ bindEvents: true });
  const view = context.viewFor(1);
  view.loaded = true;
  view.newCount = 0;
  view.messages.set('1', message(1));
  context.renderMessages();
  assert.equal(context.elements['new-messages'].hidden, false);
  assert.match(context.elements['new-messages'].textContent, /最新/);
  context.elements.transcript.scrollTop = context.elements.transcript.scrollHeight;
  context.renderMessages();
  assert.equal(context.elements['new-messages'].hidden, true);
  context.elements.transcript.scrollTop = 200;
  context.listeners.get('transcript:scroll')();
  assert.equal(context.elements['new-messages'].hidden, false);
});

test('a delayed read acknowledgement cannot hide jump-to-latest after scrolling away', async () => {
  const context = harness({ bindEvents: true });
  const view = context.viewFor(1);
  view.loaded = true;
  view.cursor = 100;
  view.messages.set('100', message(100));
  context.elements.transcript.scrollTop = 1000;
  const deliver = deferredFetch(context);
  const pending = context.markRead();
  context.elements.transcript.scrollTop = 200;
  context.listeners.get('transcript:scroll')();
  deliver({ last_read_id: 100, unread_count: 0 });
  await pending;
  assert.equal(view.newCount, 0);
  assert.equal(context.elements['new-messages'].hidden, false);
});

function deferredFetch(context) {
  let deliver;
  context.context.fetch = async (url, options) => {
    context.calls.push({ url: String(url), options });
    return new Promise(resolve => { deliver = value => resolve({ ok: true, status: 200, json: async () => value }); });
  };
  return value => { assert.ok(deliver, 'The production helper must issue a request'); deliver(value); };
}

test('full-history search escapes results and never imports a page or advances a read cursor', async () => {
  const context = harness();
  const view = context.viewFor(1);
  view.loaded = true;
  view.cursor = 100;
  view.readId = 80;
  view.messages.set('100', message(100));
  context.openSearch();
  context.elements['message-search'].value = '合成';
  const deliver = deferredFetch(context);
  const pending = context.searchMessages({ preventDefault() {} });
  assert.match(context.calls.at(-1).url, /conversations\/1\/search\?q=/);
  deliver({ messages: [message(5, { body: '<img src=x> 合成搜索结果' })], limit: 50, truncated: false });
  await pending;
  assert.match(context.elements['message-search-results'].innerHTML, /&lt;img/);
  assert.doesNotMatch(context.elements['message-search-results'].innerHTML, /<img/);
  assert.equal(view.cursor, 100);
  assert.equal(view.readId, 80);
  assert.deepEqual([...view.messages.keys()], ['100']);
  assert.equal(context.calls.length, 1);
});

test('search drops stale room, query, dialog and authentication responses', async () => {
  for (const stale of ['room', 'query', 'dialog', 'authentication']) {
    const context = harness();
    context.openSearch();
    context.elements['message-search'].value = '原始合成搜索';
    const deliver = deferredFetch(context);
    const pending = context.searchMessages({ preventDefault() {} });
    if (stale === 'room') context.state.currentId = 2;
    if (stale === 'query') context.elements['message-search'].value = '新的合成搜索';
    if (stale === 'dialog') context.elements['search-dialog'].open = false;
    if (stale === 'authentication') { context.state.authEpoch++; context.state.authenticated = false; }
    deliver({ messages: [message(5, { body: '不得显示的旧搜索响应' })], limit: 50, truncated: false });
    await pending;
    assert.doesNotMatch(context.elements['message-search-results'].innerHTML, /不得显示的旧搜索响应/, stale);
  }
});

test('editing a search query away and back invalidates its earlier in-flight response', async () => {
  const context = harness({ bindEvents: true });
  context.openSearch();
  context.elements['message-search'].value = '原始合成查询';
  const deliver = deferredFetch(context);
  const pending = context.searchMessages({ preventDefault() {} });
  context.elements['message-search'].value = '中间合成查询';
  context.listeners.get('message-search:input')();
  context.elements['message-search'].value = '原始合成查询';
  context.listeners.get('message-search:input')();
  deliver({ messages: [message(5, { body: '不得显示的先前查询结果' })], limit: 50, truncated: false });
  await pending;
  assert.doesNotMatch(context.elements['message-search-results'].innerHTML, /不得显示的先前查询结果/);
});

test('conversation updates use PATCH and retain the original target after a room switch', async () => {
  const context = harness();
  const deliver = deferredFetch(context);
  const pending = context.updateConversation({ title: '更新后的合成群', pinned: true });
  const call = context.calls.at(-1);
  assert.match(call.url, /conversations\/1$/);
  assert.equal(call.options.method, 'PATCH');
  assert.deepEqual(JSON.parse(call.options.body), { title: '更新后的合成群', pinned: true });
  context.state.currentId = 2;
  deliver(room(1, { title: '更新后的合成群', pinned: true }));
  await pending;
  assert.equal(context.state.currentId, 2);
  assert.equal(context.state.conversations.find(entry => entry.id === 1).title, '更新后的合成群');
  assert.equal(context.state.conversations.find(entry => entry.id === 2).title, '合成群 2');
});

test('conversation updates cannot mutate state after authentication expires', async () => {
  const context = harness();
  const deliver = deferredFetch(context);
  const pending = context.updateConversation({ archived: true });
  context.state.authEpoch++;
  context.state.authenticated = false;
  deliver(room(1, { archived: true }));
  await assert.rejects(pending, error => error.status === 401 && error.authEpoch === 1);
  assert.equal(context.state.conversations.find(entry => entry.id === 1).archived, false);
});

test('conversation management blocks overlapping mutations and releases controls after completion', async () => {
  const context = harness();
  const deliver = deferredFetch(context);
  const pending = context.updateConversation({ pinned: true });
  for (const action of ['pin', 'archive', 'rename']) assert.equal(context.elements[`${action}-conversation`].disabled, true);
  assert.equal(await context.updateConversation({ archived: true }), undefined);
  assert.equal(context.calls.length, 1);
  context.state.currentId = 2;
  context.renderHeader();
  for (const action of ['pin', 'archive', 'rename']) assert.equal(context.elements[`${action}-conversation`].disabled, true);
  deliver(room(1, { pinned: true }));
  await pending;
  for (const action of ['pin', 'archive', 'rename']) assert.equal(context.elements[`${action}-conversation`].disabled, false);
  assert.equal(context.state.conversations.find(entry => entry.id === 1).pinned, true);
  assert.equal(context.state.conversations.find(entry => entry.id === 1).archived, false);
});

test('failed conversation management releases controls for a retry', async () => {
  const context = harness();
  context.context.fetch = async () => { throw new Error('synthetic network failure'); };
  await assert.rejects(context.updateConversation({ archived: true }), /synthetic network failure/);
  for (const action of ['pin', 'archive', 'rename']) assert.equal(context.elements[`${action}-conversation`].disabled, false);
  assert.equal(context.state.conversations.find(entry => entry.id === 1).archived, false);
});

test('an earlier rename response cannot close a replacement rename dialog for another room', async () => {
  const context = harness({ bindEvents: true });
  context.listeners.get('rename-conversation:click')();
  context.elements['rename-name'].value = '第一群更新的合成名称';
  const deliver = deferredFetch(context);
  const pending = context.listeners.get('rename-form:submit')({ preventDefault() {} });
  context.elements['rename-dialog'].close();
  context.state.currentId = 2;
  context.listeners.get('rename-conversation:click')();
  deliver(room(1, { title: '第一群更新的合成名称' }));
  await pending;
  assert.equal(context.elements['rename-dialog'].open, true);
  assert.equal(context.elements['rename-name'].value, '合成群 2');
  assert.equal(context.state.conversations.find(entry => entry.id === 1).title, '第一群更新的合成名称');
});

test('connection chip reflects failed polls and recovers after a successful synchronization', async () => {
  const context = harness();
  const view = context.viewFor(1);
  view.loaded = true;
  context.context.fetch = async () => { throw new Error('synthetic offline fixture'); };
  await context.sync();
  assert.equal(context.elements.connection.dataset.state, 'retry');
  assert.ok(context.state.failures > 0);
  context.context.fetch = async url => ({ ok: true, status: 200, json: async () => String(url).includes('/agents') ? { agents: [] } : String(url).includes('/messages?') ? { messages: [] } : { conversations: [room(1), room(2)] } });
  await context.sync();
  assert.equal(context.elements.connection.dataset.state, 'ok');
  assert.equal(context.state.failures, 0);
});
