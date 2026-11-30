import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import { exposeState, uiSource } from './ui_test_helpers.mjs';

const html = readFileSync(new URL('../server-rust/src/index.html', import.meta.url), 'utf8');
const source = uiSource(html);
const eventStart = source.indexOf("  elements['login-form'].addEventListener(");
assert.ok(eventStart > 0, 'The production script must expose its initialization boundary');
const prefix = source.slice(0, eventStart);
const eventSource = source.slice(eventStart, source.lastIndexOf('  applyTheme(theme);'));
const functions = [...prefix.matchAll(/^  (?:async )?function (\w+)\(/gm)].map(match => match[1]);
const avatarRoles = ['pm', 'dev', 'qa', 'ops', 'human'];
const metadata = (role, version = 17) => ({ role, avatar_url: `/api/avatars/${role}`, avatar_version: version });
const rasterFixtures = {
  'image/png': 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYGAAAAAEAAH2FzhVAAAAAElFTkSuQmCC',
  'image/jpeg': '/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAABAAEDASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwD5/ooooA//2Q==',
  'image/webp': 'UklGRiQAAABXRUJQVlA4IBgAAAAwAQCdASoBAAEAAUAmJaQAA3AA/v02aAA=',
};
function imageFile(type = 'image/png', size) {
  const content = Buffer.from(rasterFixtures[type] || '', 'base64');
  const bytes = new Uint8Array(size ?? content.length);
  bytes.set(content.subarray(0, bytes.length));
  return new Blob([bytes], { type });
}

function harness(options = {}) {
  const listeners = new Map();
  const objectUrls = new Map();
  const revokedUrls = [];
  const calls = [];
  const avatarChildren = new Map();
  const imageChildren = new Map();
  const timers = [];
  let nextObjectUrl = 0;
  class AvatarURL extends URL {
    static createObjectURL(blob) {
      const url = `blob:https://muse.invalid/avatar-${++nextObjectUrl}`;
      objectUrls.set(url, blob);
      return url;
    }
    static revokeObjectURL(url) { revokedUrls.push(url); objectUrls.delete(url); }
  }
  const document = {
    hidden: false, activeElement: null, documentElement: { dataset: {}, style: { setProperty() {} } },
    querySelector: () => null,
    querySelectorAll: selector => selector === '[id]' ? Object.values(elements) : selector === '.avatar[data-role]' ? [...Object.values(elements).filter(element => Object.hasOwn(element.dataset, 'role')), ...[...avatarChildren.values()].flat()] : [],
    getElementById: id => elements[id] || null,
    addEventListener: (event, handler) => listeners.set(`document:${event}`, handler),
  };
  const makeElement = id => {
    const classes = new Set();
    const attributes = new Map();
    let markup = '';
    return {
      id, value: '', files: [], textContent: '', hidden: false, disabled: false,
      get innerHTML() { return markup; },
      set innerHTML(value) {
        markup = value;
        for (const image of imageChildren.get(id) || []) image.isConnected = false;
        const images = [...value.matchAll(/<img\b([^>]*)>/g)].map(match => {
          const imageAttributes = new Map([...match[1].matchAll(/([\w-]+)="([^"]*)"/g)].map(attribute => [attribute[1], attribute[2].replaceAll('&amp;', '&')]));
          const dataset = Object.fromEntries([...imageAttributes].filter(([name]) => name.startsWith('data-')).map(([name, value]) => [name.slice(5).replace(/-([a-z])/g, (_match, letter) => letter.toUpperCase()), value]));
          const image = { dataset, hidden: false, isConnected: true, removed: false,
            get src() { return imageAttributes.get('src') || ''; },
            set src(value) { imageAttributes.set('src', String(value)); },
            get parentElement() { return elements[id] || [...avatarChildren.values()].flat().find(child => child.id === id); },
            getAttribute: name => imageAttributes.get(name) ?? null,
            setAttribute: (name, value) => imageAttributes.set(name, String(value)),
            matches: selector => selector === '.avatar img',
            remove() { this.removed = true; this.isConnected = false; },
          };
          return image;
        });
        imageChildren.set(id, images);
        const children = [...value.matchAll(/<span\b[^>]*\bclass="avatar"[^>]*\bdata-role="([^"]*)"[^>]*>([\s\S]*?)<\/span>/g)].map((match, index) => {
          const child = makeElement(`${id}-avatar-${index}`);
          child.dataset.role = match[1];
          child.innerHTML = match[2];
          return child;
        });
        avatarChildren.set(id, children);
      },
      open: false, inert: false, dataset: {}, scrollTop: 0, scrollHeight: 1000, clientHeight: 300,
      classList: {
        add: (...names) => names.forEach(name => classes.add(name)),
        remove: (...names) => names.forEach(name => classes.delete(name)),
        contains: name => classes.has(name),
        toggle(name, force) { const enabled = force ?? !classes.has(name); if (enabled) classes.add(name); else classes.delete(name); return enabled; },
      },
      setAttribute: (name, value) => attributes.set(name, String(value)),
      getAttribute: name => attributes.get(name) ?? null,
      removeAttribute: name => attributes.delete(name),
      addEventListener: (event, handler) => listeners.set(`${id}:${event}`, handler),
      contains: () => false, querySelector: selector => selector === 'img' ? imageChildren.get(id)?.find(image => !image.removed) || null : null,
      querySelectorAll: selector => selector === '.avatar[data-role]' ? avatarChildren.get(id) || [] : [],
      focus() { document.activeElement = this; },
      showModal() { this.open = true; }, close() { this.open = false; },
      getClientRects: () => [1], scrollIntoView() {},
    };
  };
  const elements = Object.fromEntries([...html.matchAll(/\bid="([^"]+)"/g)].map(match => [match[1], makeElement(match[1])]));
  document.body = makeElement('body');
  const context = {
    document, URL: AvatarURL, Blob, AbortController,
    Image: class {
      width = 160; height = 160; naturalWidth = 160; naturalHeight = 160;
      set src(value) { this.source = value; queueMicrotask(() => this.onload?.()); }
      decode = async () => options.decode?.(this.source);
    },
    createImageBitmap: async blob => {
      await options.decode?.(blob);
      return { width: 160, height: 160, close() {} };
    },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    window: { location: { href: options.href || 'https://muse.invalid/chat/' }, matchMedia: () => ({ matches: false, addEventListener() {} }), addEventListener() {} },
    setTimeout(handler, delay) { const timer = { handler, delay, cancelled: false }; timers.push(timer); return timer; },
    clearTimeout(timer) { if (timer) timer.cancelled = true; },
    fetch: async (url, request) => {
      const call = { url: String(url), options: request };
      calls.push(call);
      const response = options.respond ? await options.respond(call) : { status: 200, body: metadata('human', 18) };
      return { ok: response.status >= 200 && response.status < 300, status: response.status, json: async () => response.body };
    },
  };
  vm.createContext(context);
  vm.runInContext(`${prefix}\n${options.bindEvents ? eventSource : ''}\nglobalThis.operations = { state, elements, ${functions.join(', ')} };\n})();`, context);
  const operations = context.operations;
  exposeState(operations.state);
  operations.state.authenticated = true;
  operations.state.authEpoch = 1;
  operations.state.conversations = [{
    id: 1, type: 'dm', members: [{ member_type: 'human', role: 'human' }, { member_type: 'agent', role: 'dev' }],
  }];
  operations.state.currentId = 1;
  const view = operations.viewFor(1);
  view.loaded = true;
  return { ...operations, context, calls, listeners, objectUrls, revokedUrls, view, timers };
}

const imageSources = markup => [...markup.matchAll(/<img\b[^>]*\bsrc="([^"]*)"/g)].map(match => match[1].replaceAll('&amp;', '&'));
const css = html.match(/<style nonce="__CSP_NONCE__">([\s\S]*?)<\/style>/)[1];
const properties = (...selectors) => Object.fromEntries([...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
  .filter(match => match[1].split(',').some(part => selectors.includes(part.trim().replace(/\s*>\s*/g, '>'))))
  .flatMap(match => match[2].split(';').filter(Boolean).map(property => {
    const separator = property.indexOf(':');
    return [property.slice(0, separator).trim(), property.slice(separator + 1).trim()];
  })));

test('missing and legacy avatar metadata retain an escaped letter fallback', () => {
  const context = harness();
  for (const role of avatarRoles) {
    assert.deepEqual(imageSources(context.avatar(role)), []);
    context.state.agents.set(role, { role, avatar_url: null, avatar_version: 0 });
    assert.deepEqual(imageSources(context.avatar(role)), []);
    assert.match(context.avatar(role), /class="avatar"/);
    assert.match(context.avatar(role), new RegExp(`data-role="${role}"`));
  }
  const maliciousRole = '<img src=x onerror=alert(1)>';
  assert.doesNotMatch(context.avatar(maliciousRole), /<img\b|onerror="/);
});

test('avatar sources use only allowlisted roles and numeric versions under the current URL prefix', () => {
  for (const href of ['https://muse.invalid/', 'https://muse.invalid/nested/chat/']) {
    const context = harness({ href });
    for (const role of avatarRoles) {
      for (const version of [1, 1700000000000]) {
        context.state.agents.set(role, { ...metadata(role, version), avatar_url: 'https://assets.invalid/untrusted.svg?token=fixture' });
        const sources = imageSources(context.avatar(role));
        assert.equal(sources.length, 1);
        const actual = new URL(sources[0]);
        const expected = new URL(`api/avatars/${role}?v=${version}`, new URL('.', href));
        assert.equal(actual.href, expected.href);
      }
    }
    for (const role of ['system', 'unknown', '../dev', '//assets.invalid/dev', 'constructor', '__proto__']) {
      context.state.agents.set(role, metadata(role));
      assert.deepEqual(imageSources(context.avatar(role)), [], `Invalid role ${role} must retain the fallback`);
    }
    for (const version of [undefined, null, '17', 0, -1, 0.5, NaN, Infinity, '1&redirect=https://assets.invalid', Number.MAX_SAFE_INTEGER + 1]) {
      context.state.agents.set('dev', { ...metadata('dev'), avatar_version: version });
      assert.deepEqual(imageSources(context.avatar('dev')), [], `Invalid version ${String(version)} must not create an image request`);
    }
  }
});

test('contacts, DM header, member rows and human messages share the uploaded avatars and preserve presence dots', () => {
  const context = harness();
  for (const role of avatarRoles) context.state.agents.set(role, { ...metadata(role), has_active_token: true, last_seen: new Date().toISOString() });
  context.view.messages.set('1', { id: 1, sender_type: 'agent', sender_role: 'dev', body: '合成消息', created_at: '2026-01-01T12:00:00Z' });
  context.view.messages.set('2', { id: 2, sender_type: 'human', sender_role: 'human', body: '合成回复', created_at: '2026-01-01T12:01:00Z' });
  context.renderContacts();
  context.renderHeader();
  context.renderMessages();
  assert.equal(imageSources(context.elements.contacts.innerHTML).length, 4);
  assert.equal((context.elements.contacts.innerHTML.match(/class="status-dot\b/g) || []).length, 4);
  assert.match(imageSources(context.elements['header-avatar'].innerHTML)[0], /\/api\/avatars\/dev\?v=17$/);
  assert.equal(imageSources(context.elements.members.innerHTML).length, 2);
  assert.equal((context.elements.members.innerHTML.match(/class="status-dot\b/g) || []).length, 2);
  assert.equal(imageSources(context.elements['message-list'].innerHTML).length, 2);
  assert.match(context.elements['message-list'].innerHTML, /\/api\/avatars\/human\?v=17/);
  const avatarStyle = properties('.avatar');
  assert.equal(avatarStyle.width, '36px');
  assert.equal(avatarStyle.height, '36px');
  assert.equal(avatarStyle['flex-shrink'], '0');
  assert.equal(avatarStyle['border-radius'], '50%');
  assert.equal(avatarStyle.overflow, 'hidden');
  const imageStyle = properties('.avatar img', '.avatar>img');
  assert.equal(imageStyle.width, '100%');
  assert.equal(imageStyle.height, '100%');
  assert.equal(imageStyle['object-fit'], 'cover');
});

test('five-member and two-member lists preserve individual avatars, the 零 fallback and the uploaded footer avatar', async () => {
  const context = harness();
  context.elements['avatar-file'].files = [imageFile()];
  await context.selectAvatarFile();
  await context.saveHumanAvatar();
  const uploadedSource = imageSources(context.elements['human-avatar'].innerHTML)[0];
  assert.match(uploadedSource, /\/api\/avatars\/human\?v=18$/);
  for (const theme of ['dark', 'light']) {
    context.applyTheme(theme);
    assert.equal(context.context.document.documentElement.dataset.theme, theme);
    for (const roles of [['human', 'pm', 'dev', 'qa', 'ops'], ['human', 'qa']]) {
      context.state.conversations[0] = {
        id: 1, type: roles.length === 2 ? 'dm' : 'group', title: '成员头像回归',
        members: roles.map(role => ({ member_type: role === 'human' ? 'human' : 'agent', role })),
      };
      context.renderHeader();
      context.renderAvatars();
      const markup = context.elements.members.innerHTML;
      const avatars = context.elements.members.querySelectorAll('.avatar[data-role]');
      assert.equal((markup.match(/class="member"/g) || []).length, roles.length);
      assert.deepEqual(avatars.map(avatar => avatar.dataset.role), roles);
      assert.equal((markup.match(/class="status-dot\b/g) || []).length, roles.length);
      assert.equal(avatars.find(avatar => avatar.dataset.role === 'qa').innerHTML, '零');
      assert.deepEqual(imageSources(avatars.find(avatar => avatar.dataset.role === 'human').innerHTML), [uploadedSource]);
      assert.deepEqual(imageSources(context.elements['human-avatar'].innerHTML), [uploadedSource]);
      assert.match(context.elements['human-avatar'].innerHTML, /^t<img\b/);
      assert.equal(context.elements['member-count'].textContent, `（${roles.length}）`);
      if (roles.length === 2) assert.equal(context.elements['header-avatar'].innerHTML, '零');
    }
  }
});

test('presence dots overlap the avatar corner above the cropped image without being clipped', () => {
  const context = harness();
  context.state.agents.set('dev', { ...metadata('dev'), has_active_token: true, last_seen: new Date().toISOString() });
  context.renderContacts();
  context.renderHeader();
  for (const markup of [context.elements.contacts.innerHTML, context.elements.members.innerHTML]) {
    assert.match(markup, /class="avatar"[^>]*>[\s\S]*?<\/span>[\s\S]*?<span class="status-dot/);
    for (const avatarMarkup of markup.matchAll(/<span class="avatar"[^>]*>([\s\S]*?)<\/span>/g)) {
      assert.doesNotMatch(avatarMarkup[1], /class="status-dot/, 'The status overlay must stay outside the clipped avatar');
    }
  }
  const avatarStyle = properties('.avatar');
  const dotStyle = properties('.status-dot');
  const avatarWidth = Number.parseFloat(avatarStyle.width);
  const avatarHeight = Number.parseFloat(avatarStyle.height);
  const dotWidth = Number.parseFloat(dotStyle.width);
  const dotHeight = Number.parseFloat(dotStyle.height);
  for (const row of ['contact', 'member']) {
    const rowStyle = properties(`.${row}`);
    const overlayStyle = properties(`.${row}>.status-dot`);
    const padding = (rowStyle.padding || '0').split(/\s+/).map(Number.parseFloat);
    const avatarTop = padding[0];
    const avatarLeft = padding[3] ?? padding[1] ?? padding[0];
    const overlayCenterX = Number.parseFloat(overlayStyle.left) + dotWidth / 2;
    const overlayCenterY = Number.parseFloat(overlayStyle.top) + dotHeight / 2;
    const avatarCenterX = avatarLeft + avatarWidth / 2;
    const avatarCenterY = avatarTop + avatarHeight / 2;
    assert.equal(rowStyle.position, 'relative');
    assert.equal(overlayStyle.position, 'absolute');
    assert.ok(Number(overlayStyle['z-index']) > 0, 'The separate dot must paint above the avatar image');
    assert.ok(overlayCenterX > avatarCenterX && overlayCenterY > avatarCenterY, 'The dot belongs on the lower-right avatar corner');
    assert.ok(Math.hypot(overlayCenterX - avatarCenterX, overlayCenterY - avatarCenterY) <= avatarWidth / 2 + dotWidth / 2, 'The status dot must overlap the circular avatar edge');
  }
});

test('agent metadata refresh adopts the separate human avatar and remains compatible with older servers', async () => {
  const context = harness({ respond: () => ({ status: 200, body: { agents: avatarRoles.filter(role => role !== 'human').map(role => metadata(role)), human: metadata('human', 21) } }) });
  await context.refreshAgents();
  assert.equal(context.calls[0].url, 'https://muse.invalid/chat/api/agents');
  assert.equal(imageSources(context.elements.contacts.innerHTML).length, 4);
  assert.match(imageSources(context.avatar('human'))[0], /\/api\/avatars\/human\?v=21$/);
  assert.match(imageSources(context.elements['human-avatar'].innerHTML)[0], /\/api\/avatars\/human\?v=21$/);
  const legacy = harness({ respond: () => ({ status: 200, body: { agents: [{ role: 'dev', online: false }] } }) });
  await legacy.refreshAgents();
  assert.deepEqual(imageSources(legacy.elements.contacts.innerHTML), []);
  assert.deepEqual(imageSources(legacy.avatar('human')), []);
});

test('an agents refresh updates mounted message and group-choice avatars without rerendering messages', async () => {
  const context = harness({ bindEvents: true, respond: () => ({ status: 200, body: { agents: [metadata('dev', 18)], human: metadata('human', 19) } }) });
  context.state.agents.set('dev', metadata('dev', 17));
  context.state.agents.set('human', metadata('human', 17));
  context.view.messages.set('1', { id: 1, sender_type: 'agent', sender_role: 'dev', body: '已发送的合成消息', created_at: '2026-01-01T12:00:00Z' });
  context.renderMessages();
  context.renderAvatars();
  const previousMessages = [...context.view.messages.values()];
  const messageAvatar = context.elements['message-list'].querySelectorAll('.avatar[data-role]')[0];
  const groupChoiceAvatar = context.elements['group-choices'].querySelectorAll('.avatar[data-role]').find(element => element.dataset.role === 'dev');
  assert.match(imageSources(messageAvatar.innerHTML)[0], /\?v=17$/);
  assert.match(imageSources(groupChoiceAvatar.innerHTML)[0], /\?v=17$/);
  await context.refreshAgents();
  assert.equal(context.elements['message-list'].querySelectorAll('.avatar[data-role]')[0], messageAvatar, 'Metadata refresh need not replace message rows');
  assert.deepEqual([...context.view.messages.values()], previousMessages);
  assert.match(imageSources(messageAvatar.innerHTML)[0], /\?v=18$/);
  assert.match(imageSources(groupChoiceAvatar.innerHTML)[0], /\?v=18$/);
});

test('failed avatar images retry with bounded delayed cache-busted requests before falling back', () => {
  const context = harness({ bindEvents: true });
  context.state.agents.set('dev', metadata('dev', 17));
  context.view.messages.set('1', { id: 1, sender_type: 'agent', sender_role: 'dev', body: '头像重试', created_at: '2026-01-01T12:00:00Z' });
  context.renderMessages();
  context.renderAvatars();
  const parent = context.elements['message-list'].querySelectorAll('.avatar[data-role]')[0];
  const image = parent.querySelector('img');
  assert.ok(image);
  const onError = context.listeners.get('document:error');
  assert.equal(typeof onError, 'function');
  const original = image.src;
  const retried = new Set([original]);
  for (let attempt = 0; attempt < 3; attempt++) {
    const before = context.timers.length;
    onError({ target: image });
    assert.equal(image.removed, false, 'A transient error must keep the image available for retry');
    assert.equal(context.timers.length, before + 1);
    const timer = context.timers.at(-1);
    assert.ok(timer.delay > 0 && timer.delay <= 1500, 'Retries need a small bounded delay');
    onError({ target: image });
    assert.equal(context.timers.length, before + 1, 'Repeated error events must not queue overlapping retries');
    timer.handler();
    const url = new URL(image.src);
    assert.equal(url.pathname, '/chat/api/avatars/dev');
    assert.equal(url.searchParams.get('v'), '17');
    assert.equal(url.origin, 'https://muse.invalid');
    assert.equal(retried.has(url.href), false, 'Each attempt must bypass the failed cached response');
    retried.add(url.href);
    assert.equal(image.hidden, false);
  }
  const before = context.timers.length;
  onError({ target: image });
  assert.equal(context.timers.length, before, 'Retry attempts must stop at three');
  assert.equal(image.removed, true);
  assert.match(parent.innerHTML, /^怪/);
});

test('refreshing unchanged avatar metadata does not renew an exhausted retry budget', async () => {
  const context = harness({ bindEvents: true, respond: () => ({ status: 200, body: { agents: [metadata('dev', 17)], human: metadata('human', 17) } }) });
  context.state.agents.set('dev', metadata('dev', 17));
  context.view.messages.set('1', { id: 1, sender_type: 'agent', sender_role: 'dev', body: '头像重试预算', created_at: '2026-01-01T12:00:00Z' });
  context.renderMessages();
  context.renderAvatars();
  const onError = context.listeners.get('document:error');
  let image = context.elements['message-list'].querySelectorAll('.avatar[data-role]')[0].querySelector('img');

  for (let attempt = 0; attempt < 3; attempt++) {
    onError({ target: image });
    context.timers.at(-1).handler();
  }
  onError({ target: image });
  assert.equal(image.removed, true, 'The fourth failure should exhaust the original avatar version');

  await context.refreshAgents();
  context.renderMessages();
  context.renderAvatars();
  image = context.elements['message-list'].querySelectorAll('.avatar[data-role]')[0].querySelector('img');
  assert.ok(image, 'A redraw can create a new image element for unchanged metadata');
  const timerCount = context.timers.length;
  onError({ target: image });
  assert.equal(context.timers.length, timerCount, 'The same role and version must not receive a fresh retry budget');
  assert.equal(image.removed, true);
});

test('avatar version changes replace a failed image, reset its retry budget and invalidate older timers', () => {
  const context = harness({ bindEvents: true });
  context.state.agents.set('dev', metadata('dev', 17));
  context.view.messages.set('1', { id: 1, sender_type: 'agent', sender_role: 'dev', body: '新版头像', created_at: '2026-01-01T12:00:00Z' });
  context.renderMessages();
  context.renderAvatars();
  const parent = context.elements['message-list'].querySelectorAll('.avatar[data-role]')[0];
  const previous = parent.querySelector('img');
  const onError = context.listeners.get('document:error');
  onError({ target: previous });
  const olderTimer = context.timers.at(-1);
  context.state.agents.set('dev', metadata('dev', 18));
  context.renderAvatars();
  const next = parent.querySelector('img');
  assert.notEqual(next, previous);
  assert.equal(new URL(next.src).searchParams.get('v'), '18');
  const canonical = next.src;
  olderTimer.handler();
  assert.equal(next.src, canonical, 'An old failure cannot change the updated image');
  assert.equal(previous.isConnected, false);
  onError({ target: next });
  context.timers.at(-1).handler();
  assert.equal(new URL(next.src).searchParams.get('v'), '18');
  assert.equal(next.removed, false);
  const sourceAfterRetry = next.src;
  context.renderAvatars();
  assert.equal(parent.querySelector('img'), next, 'Refreshing unchanged metadata must preserve the retry budget');
  assert.equal(next.src, sourceAfterRetry);
});

test('footer avatar refresh preserves a pending retry until a new version arrives', () => {
  const context = harness({ bindEvents: true });
  context.elements['human-avatar'].dataset.role = 'human';
  context.state.agents.set('human', metadata('human', 17));
  context.renderAvatars();
  const image = context.elements['human-avatar'].querySelector('img');
  context.listeners.get('document:error')({ target: image });
  context.renderAvatars();
  assert.equal(context.elements['human-avatar'].querySelector('img'), image);
  context.timers.at(-1).handler();
  assert.equal(new URL(image.src).searchParams.get('v'), '17');
  context.state.agents.set('human', metadata('human', 18));
  context.renderAvatars();
  assert.notEqual(context.elements['human-avatar'].querySelector('img'), image);
  assert.equal(new URL(context.elements['human-avatar'].querySelector('img').src).searchParams.get('v'), '18');
});

test('group and empty headers keep their own fallback content during avatar metadata refresh', async () => {
  const context = harness({ respond: () => ({ status: 200, body: { agents: [metadata('dev')], human: metadata('human') } }) });
  context.state.conversations[0] = {
    id: 1, type: 'group', title: '头像合成群', members: [{ member_type: 'human', role: 'human' }, { member_type: 'agent', role: 'dev' }],
  };
  for (const [conversationId, expected] of [[1, '群'], [null, 'm']]) {
    context.state.currentId = conversationId;
    context.renderHeader();
    assert.equal(context.elements['header-avatar'].innerHTML, expected);
    context.renderAvatars();
    assert.equal(context.elements['header-avatar'].innerHTML, expected, 'A nonrole header must survive direct avatar refresh');
    await context.refreshAgents();
    assert.equal(context.elements['header-avatar'].innerHTML, expected);
    assert.deepEqual(imageSources(context.elements['header-avatar'].innerHTML), []);
  }
});

test('human avatar controls offer raster file selection with a visible preview and accessible errors', () => {
  const context = harness();
  for (const id of ['avatar-file', 'avatar-preview', 'avatar-upload', 'avatar-remove', 'avatar-error', 'human-avatar']) {
    assert.ok(context.elements[id], `Missing human avatar control ${id}`);
  }
  const input = html.match(/<input\b[^>]*\bid="avatar-file"[^>]*>/)?.[0] || '';
  assert.match(input, /\btype=(?:"file"|file)(?:\s|>)/);
  for (const type of ['image/png', 'image/jpeg', 'image/webp']) assert.ok(input.includes(type));
  const error = html.match(/<[^>]*\bid="avatar-error"[^>]*>/)?.[0] || '';
  assert.match(error, /\brole=(?:"status"|status)(?:\s|>)/);
});

test('raster selection creates a local preview, raw upload updates the saved human avatar, and removal restores fallback', async () => {
  const context = harness({ bindEvents: true });
  const file = imageFile();
  context.elements['avatar-file'].files = [file];
  assert.equal(typeof context.listeners.get('avatar-file:change'), 'function');
  await context.selectAvatarFile();
  assert.equal(context.calls.length, 0, 'Choosing a file must not upload before confirmation');
  assert.equal(context.elements['avatar-error'].textContent, '');
  assert.equal(context.elements['avatar-upload'].disabled, false);
  const preview = imageSources(context.elements['avatar-preview'].innerHTML)[0];
  assert.ok(context.objectUrls.has(preview), 'The selected file must use a local blob preview');
  await context.saveHumanAvatar();
  assert.equal(context.calls.length, 1);
  assert.equal(context.calls[0].url, 'https://muse.invalid/chat/api/human/avatar');
  assert.equal(context.calls[0].options.method, 'POST');
  assert.equal(context.calls[0].options.headers['Content-Type'], 'image/png');
  assert.equal(context.calls[0].options.body, file, 'The API accepts the original raw file');
  assert.equal(context.calls[0].options.credentials, 'same-origin');
  assert.match(imageSources(context.avatar('human'))[0], /\/api\/avatars\/human\?v=18$/);
  assert.match(imageSources(context.elements['human-avatar'].innerHTML)[0], /\/api\/avatars\/human\?v=18$/);
  assert.ok(context.revokedUrls.includes(preview), 'A saved preview must release its blob URL');
  assert.equal(context.elements['avatar-file'].value, '');
  context.context.fetch = async (url, request) => {
    context.calls.push({ url: String(url), options: request });
    return { ok: true, status: 200, json: async () => ({ role: 'human', avatar_url: null, avatar_version: 19 }) };
  };
  await context.saveHumanAvatar(true);
  assert.equal(context.calls.length, 2);
  assert.equal(context.calls[1].url, 'https://muse.invalid/chat/api/human/avatar');
  assert.equal(context.calls[1].options.method, 'DELETE');
  assert.equal(context.calls[1].options.body, undefined);
  assert.deepEqual(imageSources(context.avatar('human')), []);
  assert.deepEqual(imageSources(context.elements['human-avatar'].innerHTML), []);
  assert.deepEqual(imageSources(context.elements['avatar-preview'].innerHTML), []);
});

test('unsupported types, empty files and oversized files show an error without creating an upload', async () => {
  const invalidSignature = new Blob(['not an image'], { type: 'image/png' });
  const mislabeled = new Blob([await imageFile().arrayBuffer()], { type: 'image/jpeg' });
  for (const file of [imageFile('image/svg+xml'), imageFile('image/gif'), imageFile('text/plain'), imageFile('', 32), imageFile('image/png', 0), imageFile('image/png', 524289), invalidSignature, mislabeled]) {
    const context = harness();
    context.elements['avatar-file'].files = [file];
    await context.selectAvatarFile();
    assert.ok(context.elements['avatar-error'].textContent.trim(), `Invalid ${file.type}/${file.size} must explain the rejection`);
    assert.equal(context.elements['avatar-upload'].disabled, true);
    await context.saveHumanAvatar();
    assert.equal(context.calls.length, 0, 'An invalid file must never reach fetch');
    assert.equal(context.objectUrls.size, 0);
  }
  const maximum = harness();
  maximum.elements['avatar-file'].files = [imageFile('image/webp', 524288)];
  await maximum.selectAvatarFile();
  assert.equal(maximum.elements['avatar-error'].textContent, '');
  assert.equal(maximum.elements['avatar-upload'].disabled, false, 'The exact 512 KiB limit is allowed');
});

test('reselecting a file revokes the previous preview and invalid selection cannot upload the old file', async () => {
  const context = harness();
  context.elements['avatar-file'].files = [imageFile()];
  await context.selectAvatarFile();
  const firstPreview = imageSources(context.elements['avatar-preview'].innerHTML)[0];
  context.elements['avatar-file'].files = [imageFile('image/jpeg')];
  await context.selectAvatarFile();
  const secondPreview = imageSources(context.elements['avatar-preview'].innerHTML)[0];
  assert.notEqual(firstPreview, secondPreview);
  assert.ok(context.revokedUrls.includes(firstPreview));
  context.elements['avatar-file'].files = [imageFile('image/svg+xml')];
  await context.selectAvatarFile();
  assert.ok(context.revokedUrls.includes(secondPreview));
  await context.saveHumanAvatar();
  assert.equal(context.calls.length, 0);
  assert.equal(context.objectUrls.size, 0);
});

test('a browser decoding failure releases the preview and cannot enable upload', async () => {
  const context = harness({ decode: async () => { throw new Error('invalid fixture image'); } });
  context.elements['avatar-file'].files = [imageFile()];
  await context.selectAvatarFile();
  assert.ok(context.elements['avatar-error'].textContent.trim());
  assert.equal(context.elements['avatar-upload'].disabled, true);
  assert.equal(context.objectUrls.size, 0);
  await context.saveHumanAvatar();
  assert.equal(context.calls.length, 0);
});

test('a slower earlier file selection cannot replace a newer decoded preview', async () => {
  let finishFirstDecode;
  let signalFirstDecode;
  let decodeCount = 0;
  const firstDecodeStarted = new Promise(resolve => { signalFirstDecode = resolve; });
  const firstDecode = new Promise(resolve => { finishFirstDecode = resolve; });
  const context = harness({ decode: async () => {
    if (++decodeCount === 1) { signalFirstDecode(); await firstDecode; }
  } });
  context.elements['avatar-file'].files = [imageFile()];
  const earlier = context.selectAvatarFile();
  await firstDecodeStarted;
  context.elements['avatar-file'].files = [imageFile('image/jpeg')];
  await context.selectAvatarFile();
  const latestPreview = imageSources(context.elements['avatar-preview'].innerHTML)[0];
  finishFirstDecode();
  await earlier;
  assert.equal(imageSources(context.elements['avatar-preview'].innerHTML)[0], latestPreview);
  assert.equal(context.objectUrls.size, 1, 'The superseded async selection must release its object URL');
  assert.equal(context.elements['avatar-upload'].disabled, false);
});

test('an avatar upload from an older login cannot replace the current saved avatar', async () => {
  let deliver;
  const context = harness({ respond: () => new Promise(resolve => { deliver = resolve; }) });
  context.state.agents.set('human', metadata('human', 7));
  context.elements['avatar-file'].files = [imageFile()];
  await context.selectAvatarFile();
  const pending = context.saveHumanAvatar();
  assert.equal(context.calls.length, 1);
  context.state.authEpoch++;
  context.state.agents.set('human', metadata('human', 23));
  deliver({ status: 200, body: metadata('human', 18) });
  await pending;
  assert.match(imageSources(context.avatar('human'))[0], /\?v=23$/);
  assert.equal(context.elements['avatar-error'].textContent, '');
});

test('session expiry clears and revokes the selected file, then unlocks controls after login', async () => {
  const context = harness();
  const file = imageFile();
  context.elements['avatar-file'].files = [file];
  await context.selectAvatarFile();
  const preview = imageSources(context.elements['avatar-preview'].innerHTML)[0];
  assert.ok(context.objectUrls.has(preview));
  context.setAuthenticated(false);
  assert.ok(context.revokedUrls.includes(preview));
  assert.equal(context.objectUrls.size, 0);
  assert.deepEqual(imageSources(context.elements['avatar-preview'].innerHTML), []);
  await context.saveHumanAvatar();
  assert.equal(context.calls.length, 0, 'An expired session cannot submit the old selection');
  context.setAuthenticated(true);
  assert.equal(context.elements['avatar-file'].disabled, false);
  assert.equal(context.elements['avatar-upload'].disabled, true, 'Logging in must not restore the old selection');
  context.elements['avatar-file'].files = [imageFile('image/jpeg')];
  await context.selectAvatarFile();
  assert.equal(context.elements['avatar-upload'].disabled, false);
  await context.saveHumanAvatar();
  assert.equal(context.calls.length, 1);
  assert.equal(context.calls[0].options.headers['Content-Type'], 'image/jpeg');
});

test('session expiry during upload cannot leave the next login stuck in the busy state', async () => {
  let deliverOldUpload;
  const context = harness({ respond: () => new Promise(resolve => { deliverOldUpload = resolve; }) });
  context.elements['avatar-file'].files = [imageFile()];
  await context.selectAvatarFile();
  const preview = imageSources(context.elements['avatar-preview'].innerHTML)[0];
  const oldUpload = context.saveHumanAvatar();
  assert.equal(context.elements['avatar-file'].disabled, true);
  context.setAuthenticated(false);
  context.setAuthenticated(true);
  assert.ok(context.revokedUrls.includes(preview));
  assert.equal(context.elements['avatar-file'].disabled, false);
  assert.equal(context.elements['avatar-upload'].disabled, true);
  context.elements['avatar-file'].files = [imageFile('image/webp')];
  await context.selectAvatarFile();
  const newPreview = imageSources(context.elements['avatar-preview'].innerHTML)[0];
  deliverOldUpload({ status: 200, body: metadata('human', 18) });
  await oldUpload;
  assert.equal(context.elements['avatar-file'].disabled, false);
  assert.equal(context.elements['avatar-upload'].disabled, false);
  assert.equal(imageSources(context.elements['avatar-preview'].innerHTML)[0], newPreview);
  assert.ok(context.objectUrls.has(newPreview));
});

test('an older in-flight agent snapshot cannot revert a newer avatar upload or removal', async () => {
  for (const remove of [false, true]) {
    let deliverAgents;
    let deliverMutation;
    const context = harness({ respond: call => new Promise(resolve => {
      if (call.url.endsWith('/api/agents')) deliverAgents = resolve;
      else deliverMutation = resolve;
    }) });
    context.state.agents.set('human', metadata('human', 7));
    const refresh = context.refreshAgents();
    assert.equal(context.calls[0].url, 'https://muse.invalid/chat/api/agents');
    if (!remove) {
      context.elements['avatar-file'].files = [imageFile()];
      await context.selectAvatarFile();
    }
    const mutation = context.saveHumanAvatar(remove);
    const saved = { ...metadata('human', 18), avatar_url: remove ? null : '/api/avatars/human' };
    deliverMutation({ status: 200, body: saved });
    await mutation;
    deliverAgents({ status: 200, body: { agents: [metadata('dev')], human: metadata('human', 17) } });
    await refresh;
    assert.equal(context.state.agents.get('human').avatar_version, 18);
    if (remove) assert.deepEqual(imageSources(context.avatar('human')), []);
    else assert.match(imageSources(context.avatar('human'))[0], /\?v=18$/);
  }
});

test('server errors remain visible and keep a saved avatar intact for retry', async () => {
  for (const status of [413, 415, 500]) {
    const context = harness({ respond: () => ({ status, body: { error: 'invalid_avatar' } }) });
    context.state.agents.set('human', metadata('human', 7));
    context.elements['avatar-file'].files = [imageFile()];
    await context.selectAvatarFile();
    await context.saveHumanAvatar();
    assert.ok(context.elements['avatar-error'].textContent.trim());
    assert.equal(context.elements['avatar-upload'].disabled, false, 'A failed request must leave retry available');
    assert.equal(context.elements['avatar-remove'].disabled, false, 'A failed request must restore the remove control');
    assert.match(imageSources(context.avatar('human'))[0], /\?v=7$/);
  }
});
