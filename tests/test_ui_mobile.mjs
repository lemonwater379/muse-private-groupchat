import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import { exposeState, uiSource } from './ui_test_helpers.mjs';

const html = readFileSync(process.env.MUSE_UI_SOURCE || new URL('../server-rust/src/index.html', import.meta.url), 'utf8');
const source = uiSource(html);
const room = id => ({ id, type: 'group', title: `移动端会话 ${id}`, members: [{ member_type: 'human', role: 'human' }, { member_type: 'agent', role: 'dev' }], unread_count: 0 });

function eventTarget() {
  const listeners = new Map();
  return {
    addEventListener(type, handler) { if (!listeners.has(type)) listeners.set(type, []); listeners.get(type).push(handler); },
    dispatchEvent(event) { for (const handler of listeners.get(event.type) || []) handler(event); return !event.defaultPrevented; },
  };
}

function harness(options = {}) {
  const nodes = [];
  const elements = {};
  const frames = [];
  const focusLog = [];
  const media = new Map();
  const requests = [];
  let document;
  let appHeight = options.height || 844;
  function makeElement(tagName, attributes = {}, parentElement = null) {
    const classes = new Set((attributes.class || '').split(/\s+/).filter(Boolean));
    const values = new Map(Object.entries(attributes));
    let rows = Number(attributes.rows || 1);
    const element = {
      ...eventTarget(), tagName: tagName.toUpperCase(), id: attributes.id || '', parentElement,
      value: '', textContent: '', innerHTML: '', hidden: 'hidden' in attributes, disabled: 'disabled' in attributes,
      inert: false, open: false, modal: false, dataset: {}, isConnected: true, selectionStart: 0, selectionEnd: 0,
      scrollTop: 0, scrollHeight: 1000, clientHeight: 600,
      get rows() { return rows; },
      set rows(value) {
        if (options.modelComposer && this.id === 'message-body' && elements.transcript) elements.transcript.clientHeight -= (Number(value) - rows) * 24;
        rows = Number(value);
      },
      style: new Proxy({ setProperty(name, value) { this[name] = value; } }, { set(target, name, value) {
        target[name] = value;
        if (((element.id === 'app' && name === 'height') || (tagName === 'html' && name === '--vh')) && Number.isFinite(parseFloat(value))) {
          const height = parseFloat(value);
          if (elements.transcript) elements.transcript.clientHeight += height - appHeight;
          appHeight = height;
        }
        return true;
      } }),
      classList: {
        add: (...names) => names.forEach(name => classes.add(name)),
        remove: (...names) => names.forEach(name => classes.delete(name)),
        contains: name => classes.has(name),
        toggle(name, force) { const enabled = force ?? !classes.has(name); if (enabled) classes.add(name); else classes.delete(name); return enabled; },
      },
      getAttribute: name => values.get(name) ?? null,
      setAttribute(name, value) { values.set(name, String(value)); },
      removeAttribute(name) { values.delete(name); },
      hasAttribute: name => values.has(name),
      contains(other) { for (; other; other = other.parentElement) if (other === this) return true; return false; },
      matches(selector) {
        if (selector === '[id]') return Boolean(this.id);
        if (selector === 'dialog[open]') return tagName === 'dialog' && this.open;
        if (selector.startsWith('.')) return classes.has(selector.slice(1));
        if (selector.startsWith('#')) return this.id === selector.slice(1);
        const attribute = selector.match(/^\[([^=\]]+)(?:=["']?([^"'\]]+)["']?)?\]$/);
        if (attribute) return values.has(attribute[1]) && (attribute[2] === undefined || values.get(attribute[1]) === attribute[2]);
        if (selector.includes(':not(:disabled)')) return tagName === selector.split(':')[0] && !this.disabled;
        return tagName === selector;
      },
      querySelectorAll(selector) { return nodes.filter(node => node !== this && this.contains(node) && selector.split(',').some(part => node.matches(part.trim()))); },
      querySelector(selector) { return this.querySelectorAll(selector)[0] || null; },
      closest(selector) { for (let node = this; node; node = node.parentElement) if (node.matches(selector)) return node; return null; },
      focus() { document.activeElement = this; focusLog.push(this); },
      blur() { if (document.activeElement === this) document.activeElement = document.body; },
      getClientRects() { for (let node = this; node; node = node.parentElement) if (node.hidden) return []; return [1]; },
      getBoundingClientRect() {
        const width = this.id === 'conversation-menu' ? 180 : 44;
        const height = this.id === 'conversation-menu' ? 190 : 44;
        const left = parseFloat(this.style.left) || 0;
        const top = parseFloat(this.style.top) || 0;
        return { x: left, y: top, left, top, right: left + width, bottom: top + height, width, height };
      },
      showModal() { this.dialogFocus = document.activeElement; this.open = true; this.modal = true; },
      show() { this.dialogFocus = document.activeElement; this.open = true; this.modal = false; },
      close() { if (this.open) { this.open = false; this.modal = false; this.dialogFocus?.focus(); this.dispatchEvent({ type: 'close' }); } },
      scrollIntoView() {},
      setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; },
      setRangeText(value, start, end) { this.value = this.value.slice(0, start) + value + this.value.slice(end); },
    };
    for (const [name, value] of values) if (name.startsWith('data-')) element.dataset[name.slice(5).replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())] = value;
    nodes.push(element);
    if (element.id) elements[element.id] = element;
    return element;
  }
  const stack = [];
  const markup = html.slice(0, html.indexOf('<script')).replace(/<style\b[^>]*>[\s\S]*?<\/style>/g, '');
  for (const match of markup.matchAll(/<(\/?)([a-z][\w-]*)([^<>]*?)>/gi)) {
    const [, closing, tagName, text] = match;
    if (closing) {
      const index = stack.findLastIndex(node => node.tagName.toLowerCase() === tagName);
      if (index >= 0) stack.length = index;
      continue;
    }
    const attributes = {};
    for (const attribute of text.matchAll(/([^\s=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)) attributes[attribute[1]] = attribute[2] ?? attribute[3] ?? attribute[4] ?? '';
    const element = makeElement(tagName, attributes, stack.at(-1));
    if (!['meta', 'input', 'br', 'hr', 'link', 'img'].includes(tagName)) stack.push(element);
  }
  document = {
    ...eventTarget(), hidden: false, activeElement: null,
    body: nodes.find(node => node.tagName === 'BODY'),
    documentElement: nodes.find(node => node.tagName === 'HTML'),
    querySelectorAll: selector => nodes.filter(node => selector.split(',').some(part => node.matches(part.trim()))),
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; },
    getElementById: id => elements[id] || null,
  };
  const viewport = { ...eventTarget(), height: appHeight, width: options.width || 390, offsetTop: 0, offsetLeft: 0, scale: 1 };
  const window = {
    ...eventTarget(), location: { href: 'https://muse.invalid/chat/' }, innerWidth: viewport.width, innerHeight: appHeight,
    visualViewport: options.noVisualViewport ? undefined : viewport,
    matchMedia(query) {
      if (!media.has(query)) media.set(query, { ...eventTarget(), matches: viewport.width <= Number(query.match(/max-width:\s*(\d+)/)?.[1] || 0) });
      return media.get(query);
    },
  };
  const storage = new Map();
  const context = {
    window, document, URL, AbortController, navigator: {},
    localStorage: { getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value), removeItem: key => storage.delete(key) },
    setTimeout: () => 1, clearTimeout() {},
    requestAnimationFrame: callback => frames.push(callback), cancelAnimationFrame() {},
    fetch: (url, request) => { requests.push({ url: String(url), ...request }); return new Promise(() => {}); },
  };
  window.requestAnimationFrame = context.requestAnimationFrame;
  Object.defineProperties(context, { innerHeight: { get: () => window.innerHeight }, innerWidth: { get: () => window.innerWidth } });
  vm.createContext(context);
  const end = source.lastIndexOf('})();');
  vm.runInContext(`${source.slice(0, end)}\nglobalThis.ui = { state, elements, renderConversations, viewFor };\n${source.slice(end)}`, context);
  while (frames.length) frames.shift()();
  const ui = context.ui;
  exposeState(ui.state);
  ui.state.authenticated = true;
  ui.state.authEpoch = 1;
  ui.state.conversations = [room(1), room(2)];
  ui.state.currentId = 1;
  elements.app.hidden = false;
  elements['login-view'].hidden = true;
  elements['message-body'].disabled = false;
  document.activeElement = elements['open-sidebar'];
  focusLog.length = 0;
  requests.length = 0;
  const fire = (target, type, extra = {}) => target.dispatchEvent({ type, target, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, stopPropagation() {}, ...extra });
  const flush = () => { while (frames.length) frames.shift()(); };
  return { ...ui, document, window, viewport, media, requests, focusLog, fire, flush, makeElement };
}

test('conversation actions remain sibling controls rather than invalid nested buttons', () => {
  const context = harness();
  context.state.conversations[0].title = '<img src=x onerror=bad()> ' + '很长的会话标题'.repeat(20);
  context.renderConversations();
  const markup = context.elements.conversations.innerHTML;
  assert.doesNotMatch(markup, /<img\b/);
  let depth = 0;
  for (const tag of markup.matchAll(/<\/?button\b[^>]*>/g)) {
    if (tag[0].startsWith('</')) depth--;
    else { assert.equal(depth, 0, 'conversation buttons must not contain action buttons'); depth++; }
  }
  assert.equal(depth, 0);
  assert.match(markup, /data-conversation="1"/);
  assert.match(markup, /data-conversation-action="pin"/);
  assert.match(markup, /data-conversation-action="archive"/);
});

test('mobile drawers lock the background and restore their actual opener without focusing the keyboard', () => {
  for (const panel of ['sidebar', 'details']) {
    const context = harness();
    const trigger = context.elements[`open-${panel}`];
    trigger.focus();
    context.fire(trigger, 'click');
    assert.equal(context.state.drawer, panel);
    assert.equal(context.elements.chat.inert, true);
    assert.equal(context.elements[panel].inert, false);
    assert.equal(context.elements[panel].getAttribute('role'), 'dialog');
    assert.equal(context.elements[panel].getAttribute('aria-modal'), 'true');
    assert.equal(context.elements[panel].contains(context.document.activeElement), true);
    assert.ok(context.elements[panel].querySelector('.drawer-close'), `${panel} needs its own close button`);
    assert.equal(context.document.body.classList.contains('drawer-open'), true);
    context.fire(context.elements['drawer-backdrop'], 'click');
    assert.equal(context.state.drawer, null);
    assert.equal(context.document.activeElement?.id, trigger.id);
    assert.equal(context.document.body.classList.contains('drawer-open'), false);
    assert.equal(context.elements.chat.inert, false);
    assert.equal(context.elements[panel].getAttribute('aria-modal'), null);
    assert.equal(context.focusLog.includes(context.elements['message-body']), false);
  }
});

test('viewport breakpoint changes leave the focused mobile control alone when no drawer was open', () => {
  const context = harness();
  const trigger = context.elements['open-details'];
  trigger.focus();
  for (const query of ['(max-width: 899px)', '(max-width: 1199px)']) context.fire(context.media.get(query), 'change');
  assert.equal(context.document.activeElement?.id, trigger.id);
  assert.equal(context.focusLog.includes(context.elements['message-body']), false);
});

test('Escape closes a mobile drawer and returns focus to its opener', () => {
  const context = harness();
  const trigger = context.elements['open-sidebar'];
  trigger.focus();
  context.fire(trigger, 'click');
  context.fire(context.document, 'keydown', { key: 'Escape' });
  assert.equal(context.state.drawer, null);
  assert.equal(context.document.activeElement?.id, trigger.id);
  assert.equal(context.elements.sidebar.inert, true);
});

test('drawer Tab and Shift+Tab stay within its visible interactive controls', () => {
  for (const panel of ['sidebar', 'details']) {
    const context = harness();
    context.fire(context.elements[`open-${panel}`], 'click');
    const controls = context.elements[panel].querySelectorAll('button:not(:disabled),input:not(:disabled),select:not(:disabled),[tabindex="0"]').filter(element => element.getClientRects().length);
    controls.at(-1).focus();
    context.fire(context.document, 'keydown', { key: 'Tab' });
    assert.equal(context.document.activeElement, controls[0]);
    context.fire(context.document, 'keydown', { key: 'Tab', shiftKey: true });
    assert.equal(context.document.activeElement, controls.at(-1));
  }
});

test('visual viewport keyboard resizing keeps the latest messages anchored without stealing focus', () => {
  const context = harness();
  const transcript = context.elements.transcript;
  transcript.scrollTop = transcript.scrollHeight - transcript.clientHeight;
  context.fire(transcript, 'scroll');
  context.viewport.height = 480;
  context.fire(context.viewport, 'resize');
  context.flush();
  assert.equal(parseFloat(context.document.documentElement.style['--vh']), 480);
  assert.ok(transcript.scrollTop >= transcript.scrollHeight - transcript.clientHeight - 1);
  assert.equal(context.focusLog.length, 0);
});

test('visual viewport changes preserve scrolled history and ignore pinch zoom', () => {
  const context = harness();
  context.elements.transcript.scrollTop = 120;
  context.fire(context.elements.transcript, 'scroll');
  context.viewport.height = 480;
  context.fire(context.viewport, 'resize');
  context.flush();
  assert.equal(parseFloat(context.document.documentElement.style['--vh']), 480);
  assert.equal(context.elements.transcript.scrollTop, 120);
  context.viewport.scale = 2;
  context.viewport.height = 240;
  context.fire(context.viewport, 'resize');
  context.flush();
  assert.equal(parseFloat(context.document.documentElement.style['--vh']), 480);
  assert.equal(context.elements.transcript.scrollTop, 120);
});

test('scrolling back through history after a keyboard resize disables bottom anchoring', () => {
  const context = harness();
  const transcript = context.elements.transcript;
  transcript.scrollTop = transcript.scrollHeight - transcript.clientHeight;
  context.fire(transcript, 'scroll');
  context.viewport.height = 480;
  context.fire(context.viewport, 'resize');
  context.flush();
  transcript.scrollTop = 120;
  context.fire(transcript, 'scroll');
  context.viewport.height = 844;
  context.fire(context.viewport, 'resize');
  context.flush();
  assert.equal(parseFloat(context.document.documentElement.style['--vh']), 844);
  assert.equal(transcript.scrollTop, 120);
});

test('visual viewport scroll events and browsers without the API remain supported', () => {
  const context = harness();
  context.viewport.height = 450;
  context.viewport.offsetTop = 24;
  context.fire(context.viewport, 'scroll');
  context.flush();
  assert.equal(parseFloat(context.document.documentElement.style['--vh']), 450);
  assert.equal(parseFloat(context.document.documentElement.style['--vt']), 24);
  const fallback = harness({ noVisualViewport: true });
  fallback.window.innerHeight = 400;
  assert.doesNotThrow(() => fallback.fire(fallback.window, 'resize'));
  fallback.flush();
  assert.equal(parseFloat(fallback.document.documentElement.style['--vh']), 400);
});

test('tiny viewport mode follows keyboard height boundaries and ignores pinch zoom', () => {
  const context = harness();
  const root = context.document.documentElement;
  assert.equal(root.classList.contains('tiny'), false);
  for (const [height, tiny] of [[259, true], [260, false], [180, true], [844, false]]) {
    context.viewport.height = height;
    context.fire(context.viewport, 'resize');
    context.flush();
    assert.equal(root.classList.contains('tiny'), tiny, `height ${height}`);
    assert.equal(parseFloat(root.style['--vh']), height);
  }
  context.viewport.scale = 2;
  context.viewport.height = 180;
  context.fire(context.viewport, 'resize');
  context.flush();
  assert.equal(root.classList.contains('tiny'), false);
  assert.equal(parseFloat(root.style['--vh']), 844);
  context.viewport.scale = 1;
  context.fire(context.viewport, 'resize');
  context.flush();
  assert.equal(root.classList.contains('tiny'), true);
  assert.equal(parseFloat(root.style['--vh']), 180);
  context.viewport.scale = 2;
  context.viewport.height = 400;
  context.fire(context.viewport, 'resize');
  context.flush();
  assert.equal(root.classList.contains('tiny'), true);
  assert.equal(parseFloat(root.style['--vh']), 180);
  assert.equal(context.focusLog.length, 0);
});

test('tiny viewport mode initializes and recovers through the innerHeight fallback', () => {
  const context = harness({ height: 180, noVisualViewport: true });
  const root = context.document.documentElement;
  assert.equal(root.classList.contains('tiny'), true);
  assert.equal(parseFloat(root.style['--vh']), 180);
  for (const [height, tiny] of [[400, false], [259, true], [260, false]]) {
    context.window.innerHeight = height;
    context.fire(context.window, 'resize');
    context.flush();
    assert.equal(root.classList.contains('tiny'), tiny, `fallback height ${height}`);
    assert.equal(parseFloat(root.style['--vh']), height);
  }
  assert.equal(context.focusLog.length, 0);
});

test('long-press conversation menus stay within visual viewport edges near the bottom-right corner', () => {
  for (const [width, height, offsetTop] of [[320, 390, 0], [390, 480, 30], [768, 600, 20], [844, 250, 0]]) {
    const context = harness({ width, height });
    context.viewport.offsetTop = offsetTop;
    const target = context.makeElement('button', { 'data-conversation': '2' }, context.elements.conversations);
    context.fire(context.elements.conversations, 'contextmenu', { target, clientX: width - 2, clientY: offsetTop + height - 2 });
    const menu = context.elements['conversation-menu'];
    assert.equal(menu.hidden, false);
    assert.equal(context.state.menuId, '2');
    const bounds = menu.getBoundingClientRect();
    assert.ok(bounds.left >= 0 && bounds.right <= width);
    assert.ok(bounds.top >= offsetTop && bounds.bottom <= offsetTop + height);
  }
});

test('closing the drawer scrim also dismisses an open conversation menu', () => {
  const context = harness();
  context.fire(context.elements['open-sidebar'], 'click');
  const target = context.makeElement('button', { 'data-conversation': '1' }, context.elements.conversations);
  context.fire(context.elements.conversations, 'contextmenu', { target, clientX: 385, clientY: 830 });
  assert.equal(context.elements['conversation-menu'].hidden, false);
  context.fire(context.elements['drawer-backdrop'], 'click');
  assert.equal(context.elements['conversation-menu'].hidden, true);
  assert.equal(context.state.drawer, null);
});

test('all conversation menu actions operate on the pressed conversation without navigating away', () => {
  for (const action of ['pin', 'archive', 'rename', 'unread']) {
    const context = harness();
    context.fire(context.elements['open-sidebar'], 'click');
    const target = context.makeElement('button', { 'data-conversation': '2' }, context.elements.conversations);
    context.fire(context.elements.conversations, 'contextmenu', { target, clientX: 385, clientY: 830 });
    const menu = context.elements['conversation-menu'];
    const button = menu.querySelector(`[data-menu-action="${action}"]`);
    assert.ok(button, `${action} remains a native menu control`);
    context.fire(menu, 'click', { target: button });
    assert.equal(menu.hidden, true);
    assert.equal(context.state.currentId, 1);
    if (action === 'pin' || action === 'archive') {
      const request = context.requests.find(item => item.method === 'PATCH');
      assert.ok(request);
      assert.equal(new URL(request.url).pathname, '/chat/api/conversations/2');
      assert.deepEqual(JSON.parse(request.body), action === 'pin' ? { pinned: true } : { archived: true });
    } else if (action === 'rename') {
      assert.equal(context.elements['rename-dialog'].open, true);
      assert.equal(context.elements['rename-name'].value, context.state.conversations[1].title);
      assert.equal(String(context.state.renameId), '2');
      assert.equal(context.state.drawer, null);
    } else assert.equal(context.state.conversations[1].unread_count, 1);
  }
});

test('dialog close controls preserve native opener focus without forcing the composer keyboard', () => {
  const context = harness();
  for (const button of context.document.querySelectorAll('[data-close]')) {
    const dialog = context.elements[button.dataset.close];
    const opener = context.elements['message-search-button'];
    opener.focus();
    dialog.showModal();
    button.focus();
    context.focusLog.length = 0;
    context.fire(button, 'click');
    assert.equal(dialog.open, false);
    assert.equal(context.document.activeElement?.id, opener.id);
    assert.equal(context.focusLog.includes(context.elements['message-body']), false);
  }
});

test('shortcuts, group and search dialogs open modally after drawer dismissal in both themes', () => {
  for (const width of [390, 1280]) {
    const context = harness({ width });
    const themeToggle = context.elements.sidebar.querySelector('.theme-toggle');
    for (const theme of ['light', 'dark']) {
      if (width < 900) context.fire(context.elements['open-sidebar'], 'click');
      context.fire(themeToggle, 'click');
      assert.equal(context.document.documentElement.dataset.theme, theme);
      assert.equal(themeToggle.getAttribute('aria-checked'), String(theme === 'light'));
      if (width < 900) context.fire(context.elements['drawer-backdrop'], 'click');
      for (const [dialogId, triggerId, panel] of [
        ['shortcuts-dialog', 'keyboard-help', 'details'],
        ['group-dialog', 'new-group', 'sidebar'],
        ['search-dialog', 'message-search-button', null],
      ]) {
        if (panel && width < (panel === 'details' ? 1200 : 900)) {
          context.fire(context.elements[`open-${panel}`], 'click');
          assert.equal(context.state.drawer, panel);
        }
        const trigger = context.elements[triggerId];
        if (panel) assert.equal(context.elements[panel].contains(trigger), true);
        trigger.focus();
        context.fire(trigger, 'click');
        const dialog = context.elements[dialogId];
        assert.equal(dialog.open, true, `${dialogId} at ${width}px in ${theme}`);
        assert.equal(dialog.modal, true, `${dialogId} must use the shared native modal backdrop`);
        assert.equal(context.state.drawer, null);
        assert.equal(context.elements['drawer-backdrop'].hidden, true);
        assert.equal(context.document.body.classList.contains('drawer-open'), false);
        assert.equal(context.elements.chat.inert, false);
        for (const drawer of ['sidebar', 'details']) assert.equal(context.elements[drawer].classList.contains('open'), false);
        context.fire(dialog.querySelector(`[data-close="${dialogId}"]`), 'click');
        assert.equal(dialog.open, false);
        assert.equal(dialog.modal, false);
      }
    }
  }
});

test('growing the composer anchors latest messages while preserving scrolled history', () => {
  for (const pinned of [true, false]) {
    const context = harness({ modelComposer: true });
    const transcript = context.elements.transcript;
    transcript.scrollTop = pinned ? transcript.scrollHeight - transcript.clientHeight : 120;
    const input = context.elements['message-body'];
    input.value = '第一行\n第二行\n第三行\n第四行';
    input.scrollHeight = 103;
    context.fire(input, 'input');
    assert.equal(input.rows, 4);
    assert.equal(transcript.clientHeight, 528);
    if (pinned) assert.ok(transcript.scrollTop >= transcript.scrollHeight - transcript.clientHeight - 1);
    else assert.equal(transcript.scrollTop, 120);
  }
});

test('switching from the details drawer through Ctrl/Cmd+B restores the visible sidebar trigger', () => {
  for (const modifier of ['ctrlKey', 'metaKey']) {
    const context = harness();
    context.elements['open-details'].focus();
    context.fire(context.elements['open-details'], 'click');
    assert.equal(context.state.drawer, 'details');
    context.fire(context.document, 'keydown', { key: 'b', [modifier]: true });
    assert.equal(context.state.drawer, 'sidebar');
    assert.equal(context.elements.details.inert, true);
    context.fire(context.document, 'keydown', { key: 'Escape' });
    assert.equal(context.document.activeElement?.id, 'open-sidebar');
    assert.equal(context.elements.chat.inert, false);
    assert.equal(context.focusLog.includes(context.elements['message-body']), false);
  }
});

test('touch drawer triggers return focus to their named button when tapping did not focus it', () => {
  for (const panel of ['sidebar', 'details']) {
    for (const closeWith of ['scrim', 'Escape']) {
      const context = harness();
      context.elements['message-body'].focus();
      context.focusLog.length = 0;
      const trigger = context.elements[`open-${panel}`];
      context.fire(trigger, 'click');
      assert.equal(context.state.drawer, panel);
      assert.equal(context.elements[panel].contains(context.document.activeElement), true);
      if (closeWith === 'scrim') context.fire(context.elements['drawer-backdrop'], 'click');
      else context.fire(context.document, 'keydown', { key: 'Escape' });
      assert.equal(context.state.drawer, null);
      assert.equal(context.document.activeElement?.id, trigger.id);
      assert.equal(context.focusLog.includes(context.elements['message-body']), false);
    }
  }
});
