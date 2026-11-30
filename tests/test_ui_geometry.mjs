import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { createServer } from 'node:http';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const output = path.join(root, 'docs/dev-team/visual-audit-2026-11-29');
const viewports = [[360, 740], [390, 844], [430, 932], [768, 1024], [1280, 800], [1440, 900]];
const states = ['login', 'chat', 'sidebar', 'details', 'group', 'rename', 'search', 'shortcuts', 'mentions', 'context', 'focused', 'midway', 'code-focus', 'transcript-focus', 'archived', 'empty'];
const smoke = process.argv.includes('--smoke');
const transport = process.argv.includes('--intercept') ? 'intercept' : 'http';
if (process.argv.includes('--help')) {
  console.log('Usage: node tests/test_ui_geometry.mjs [--smoke] [--intercept]\n' +
    'Runs Chromium headlessly against local offline API fixtures. CHROMIUM_PATH selects the executable.\n' +
    '--smoke runs 390x844 dark only. --intercept fulfills the same HTTP fixture responses over CDP\n' +
    'when the environment cannot bind localhost. Default uses an actual 127.0.0.1 HTTP server.\n' +
    'Saves PNG screenshots, DOM geometry, and summary.json under docs/dev-team/visual-audit-2026-11-29.\n' +
    'Nonzero exit means startup failure, page error, or geometry findings; screenshots need human review.');
  process.exit(0);
}

const roles = { human: 'tang', pm: 'Muse', dev: '小怪兽', qa: '零', ops: '守岸人' };
const member = role => ({ role, member_type: role === 'human' ? 'human' : 'agent', display_name: roles[role] });
const currentTime = new Date().toISOString();
const longChinese = '这是一段用于验证消息正确换行、行框边界与气泡留白的中文长消息。'.repeat(14);
const longUrl = 'https://example.invalid/visual-audit/' + 'unbroken-path-segment'.repeat(22) + '?query=' + 'verylongvalue'.repeat(15);
const bodies = [
  '大家早上好，我们来核对本轮布局。 @所有人',
  longChinese,
  longUrl,
  '```typescript\nconst longValue = "' + 'unbroken'.repeat(65) + '";\nconsole.log(longValue);\n```',
  '**阶段结果**：消息与图标应各自保留空间。`inline_code_' + 'long'.repeat(25) + '`',
  '收到，引用上一条详细说明后继续讨论。',
  '```abcdefghijklmnopqrstuvwxy\n' + 'code'.repeat(80) + '\n```',
  '短消息',
];
const messages = Array.from({ length: 40 }, (_, index) => {
  const senderRole = ['pm', 'pm', 'dev', 'dev', 'human', 'qa', 'ops', 'human'][index % 8];
  return { id: index + 1, conversation_id: 1, sender_type: senderRole === 'human' ? 'human' : 'agent', sender_role: senderRole,
    body: bodies[index % bodies.length], reply_to: index % 8 === 5 ? index : null, mentions: [],
    created_at: new Date(Date.now() - (40 - index) * 60000).toISOString(), read_by: senderRole === 'human' ? ['pm', 'dev'] : ['human'] };
});
messages[35] = { ...messages[35], sender_role: 'system', body: '系统通知：代理接近本轮发言上限，请收敛并总结阶段结论与下一步。' };
const breaker = { paused: false, consecutive_agent_messages: 60, limit: 80, warning_at: 54, warning: true };
const conversations = [
  { id: 1, type: 'group', title: '产品讨论室 · 超长群名也应保持头部与按钮各自对齐'.repeat(2), pinned: true, archived: false, unread_count: 9, members: Object.keys(roles).map(member), breaker, last_message: messages.at(-1) },
  { id: 2, type: 'dm', title: '零', pinned: false, archived: false, unread_count: 127, members: ['human', 'qa'].map(member), breaker: { ...breaker, limit: 20, consecutive_agent_messages: 14 }, last_message: { ...messages[2], id: 51, conversation_id: 2, sender_role: 'qa' } },
  { id: 3, type: 'group', title: '空白讨论室', pinned: false, archived: false, unread_count: 0, members: ['human', 'dev'].map(member), breaker: { ...breaker, consecutive_agent_messages: 0, warning: false }, last_message: null, created_at: currentTime },
  { id: 4, type: 'group', title: '已归档 · 历史决策记录'.repeat(4), pinned: false, archived: true, unread_count: 3, members: Object.keys(roles).map(member), breaker, last_message: messages[30] },
];
let authenticated = false;
let source;
const nonce = randomBytes(24).toString('hex');
const csp = `default-src 'none'; script-src 'nonce-${nonce}'; style-src 'nonce-${nonce}'; connect-src 'self'; base-uri 'none'; form-action 'self'`;
function fixture(url, method, payload) {
  if (url.pathname === '/muse/') return { status: 200, type: 'text/html; charset=utf-8', body: source.replaceAll('__CSP_NONCE__', nonce), headers: { 'Content-Security-Policy': csp } };
  const route = url.pathname.replace(/^\/muse\/api\//, '');
  const json = (body, status = 200) => ({ status, type: 'application/json', body: JSON.stringify(body) });
  if (route === 'session') return json({ authenticated, sender_type: 'human', sender_role: 'human' }, authenticated ? 200 : 401);
  if (route === 'human/login') { authenticated = true; return json({ ok: true }); }
  if (!authenticated) return json({ error: 'unauthorized' }, 401);
  if (route === 'agents') return json({ agents: Object.keys(roles).filter(role => role !== 'human').map(role => ({ role, display_name: roles[role], has_active_token: true, last_seen: new Date().toISOString() })) });
  if (route === 'conversations') return json({ conversations });
  if (route === 'admin/invites') return json({ invites: [
    { id: 1, role: 'pm', redeemed: true, revoked: false, expires_at: '2030-01-01T00:00:00Z' },
    { id: 2, role: 'dev', redeemed: false, revoked: false, expires_at: '2030-01-01T00:00:00Z' },
  ] });
  const match = route.match(/^conversations\/(\d+)\/(messages|read|search)$/);
  if (match) {
    const conversationId = Number(match[1]);
    const conversation = conversations.find(item => item.id === conversationId);
    if (match[2] === 'read') return json({ ok: true, last_read_id: payload.last_read_id, unread_count: 0 });
    const selected = conversationId === 3 ? [] : conversationId === 2 ? [conversations[1].last_message] : messages;
    if (match[2] === 'search') return json({ messages: selected.slice(-7), truncated: false });
    const since = Number(url.searchParams.get('since_id') || 0);
    const before = Number(url.searchParams.get('before_id') || Infinity);
    return json({ messages: selected.filter(message => message.id > since && message.id < before).slice(-50), breaker: conversation.breaker });
  }
  return json({ error: 'not_found' }, 404);
}

class CDP {
  constructor(browser) {
    this.browser = browser;
    this.sequence = 0;
    this.pending = new Map();
    this.stderr = '';
    this.pageErrors = [];
    browser.stderr.on('data', chunk => { this.stderr = (this.stderr + chunk).slice(-16000); });
    const reject = error => {
      this.failure = error;
      for (const pending of this.pending.values()) { clearTimeout(pending.timer); pending.reject(error); }
      this.pending.clear();
    };
    browser.on('error', reject);
    browser.on('exit', (code, signal) => reject(Error(`Chromium exited code=${code} signal=${signal}\n${this.stderr}`)));
    browser.stdio[3].on('error', error => reject(Error(`Chromium input pipe: ${error.message}\n${this.stderr}`)));
    browser.stdio[4].on('error', reject);
    let buffer = '';
    browser.stdio[4].on('data', chunk => {
      buffer += chunk;
      let boundary;
      while ((boundary = buffer.indexOf('\0')) >= 0) {
        const event = JSON.parse(buffer.slice(0, boundary));
        buffer = buffer.slice(boundary + 1);
        if (event.id) {
          const pending = this.pending.get(event.id);
          if (!pending) continue;
          this.pending.delete(event.id);
          clearTimeout(pending.timer);
          if (event.error) pending.reject(Error(event.error.message));
          else pending.resolve(event.result);
        } else if (event.method === 'Runtime.exceptionThrown') this.pageErrors.push(event.params.exceptionDetails);
        else if (event.method === 'Fetch.requestPaused') this.fulfill(event.params).catch(reject);
      }
    });
  }
  send(method, params = {}) {
    if (this.failure) return Promise.reject(this.failure);
    const id = ++this.sequence;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending.delete(id); reject(Error(`CDP timeout: ${method}\n${this.stderr}`)); }, 15000);
      this.pending.set(id, { resolve, reject, timer });
      this.browser.stdio[3].write(JSON.stringify({ id, method, params, ...(!method.startsWith('Target.') && this.sessionId ? { sessionId: this.sessionId } : {}) }) + '\0');
    });
  }
  async evaluate(expression) {
    const response = await this.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (response.exceptionDetails) throw Error(response.exceptionDetails.exception?.description || response.exceptionDetails.text);
    return response.result.value;
  }
  async fulfill({ requestId, request }) {
    const response = fixture(new URL(request.url), request.method, request.postData ? JSON.parse(request.postData) : {});
    await this.send('Fetch.fulfillRequest', { requestId, responseCode: response.status,
      responseHeaders: Object.entries({ 'Content-Type': response.type, 'Cache-Control': 'no-store', ...response.headers }).map(([name, value]) => ({ name, value })),
      body: Buffer.from(response.body).toString('base64') });
  }
}

function inspectGeometry() {
  const tolerance = 1.1;
  const findings = [];
  if (document.documentElement.scrollWidth > innerWidth + tolerance) findings.push({ type: 'document-horizontal-overflow', scrollWidth: document.documentElement.scrollWidth, viewportWidth: innerWidth });
  const rect = element => { const box = element.getBoundingClientRect(); return { left: box.left, top: box.top, right: box.right, bottom: box.bottom, width: box.width, height: box.height }; };
  const identify = element => element.id ? '#' + element.id : element.tagName.toLowerCase() + (element.className?.baseVal ?? element.className ?? '').toString().split(/\s+/).filter(Boolean).map(value => '.' + value).join('');
  const rendered = element => element.getClientRects().length && getComputedStyle(element).visibility === 'visible' && !element.closest('[hidden]');
  const inView = element => { const box = rect(element); return rendered(element) && box.bottom > 0 && box.top < innerHeight && box.right > 0 && box.left < innerWidth; };
  const clipped = element => {
    let box = rect(element);
    for (let parent = element.parentElement; parent; parent = parent.parentElement) {
      const style = getComputedStyle(parent);
      const parentBox = rect(parent);
      if (/(auto|scroll|hidden|clip)/.test(style.overflowY)) {
        box = { ...box, top: Math.max(box.top, parentBox.top), bottom: Math.min(box.bottom, parentBox.bottom) };
      }
      if (/(auto|scroll|hidden|clip)/.test(style.overflowX)) {
        box = { ...box, left: Math.max(box.left, parentBox.left), right: Math.min(box.right, parentBox.right) };
      }
    }
    return box.right <= box.left || box.bottom <= box.top;
  };
  const visible = [...document.body.querySelectorAll('*')].filter(element => inView(element) && !clipped(element) && !element.closest('.sr-only'));
  for (const element of document.body.querySelectorAll('*')) {
    if (!rendered(element) || element.closest('pre,.sr-only')) continue;
    const box = rect(element);
    if (box.width > 0 && box.height > 0 && box.bottom > 0 && box.top < innerHeight && (box.right < -tolerance || box.left > innerWidth + tolerance)) {
      findings.push({ type: 'element-entirely-outside-viewport-horizontally', element: identify(element), position: getComputedStyle(element).position, box });
    }
  }
  for (const element of visible) {
    const box = rect(element);
    if (!element.closest('pre') && (box.left < -tolerance || box.right > innerWidth + tolerance)) findings.push({ type: 'viewport-horizontal-overflow', element: identify(element), box });
    const style = getComputedStyle(element);
    if (element.children.length === 0 && element.textContent.trim() && !element.matches('input,textarea,select,svg,path') && !element.closest('pre,.sr-only')) {
      if (element.scrollWidth > element.clientWidth + tolerance && element.clientWidth > 0 && style.textOverflow !== 'ellipsis' && style.overflowX !== 'visible') {
        findings.push({ type: 'clipped-text', element: identify(element), scrollWidth: element.scrollWidth, clientWidth: element.clientWidth });
      }
      if (element.scrollHeight > element.clientHeight + tolerance && element.clientHeight > 0 && ['hidden', 'clip'].includes(style.overflowY)) findings.push({ type: 'clipped-text-height', element: identify(element), scrollHeight: element.scrollHeight, clientHeight: element.clientHeight });
    }
  }
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  let textNode;
  while ((textNode = walker.nextNode())) {
    const element = textNode.parentElement;
    if (!textNode.textContent.trim() || !inView(element) || clipped(element) || element.closest('pre,.sr-only,script,style,textarea')) continue;
    let intentionallyEllipsized = false;
    for (let ancestor = element; ancestor; ancestor = ancestor.parentElement) {
      if (getComputedStyle(ancestor).textOverflow === 'ellipsis') intentionallyEllipsized = true;
    }
    if (intentionallyEllipsized) continue;
    const range = document.createRange();
    range.selectNodeContents(textNode);
    for (const line of range.getClientRects()) {
      if (line.bottom <= 0 || line.top >= innerHeight) continue;
      for (let ancestor = element; ancestor; ancestor = ancestor.parentElement) {
        const style = getComputedStyle(ancestor);
        const box = rect(ancestor);
        if (/(auto|scroll|hidden|clip)/.test(style.overflowX) && (line.left < box.left + ancestor.clientLeft - tolerance || line.right > box.left + ancestor.clientLeft + ancestor.clientWidth + tolerance)) {
          findings.push({ type: 'text-crosses-scrollport-or-border', element: identify(element), ancestor: identify(ancestor), text: textNode.textContent.slice(0, 80), line: { left: line.left, right: line.right, top: line.top, bottom: line.bottom }, box });
          break;
        }
      }
    }
  }
  const overlap = (first, second) => Math.min(first.right, second.right) - Math.max(first.left, second.left) > tolerance && Math.min(first.bottom, second.bottom) - Math.max(first.top, second.top) > tolerance;
  const activeDialog = document.querySelector('dialog[open]');
  const activeDrawer = document.querySelector('.sidebar.open,.details.open');
  const activeRoot = activeDialog || activeDrawer || document.querySelector('#app:not([hidden])') || document.querySelector('#login-view');
  const activeScope = element => activeRoot.contains(element) || !activeDialog && element.closest('.conversation-menu');
  const controls = visible.filter(element => element.matches('button,input,textarea,select,a[href],[role="option"],[tabindex="0"]') && !element.closest('[inert]') && activeScope(element));
  for (let index = 0; index < controls.length; index++) for (const other of controls.slice(index + 1)) {
    const control = controls[index];
    if (control.contains(other) || other.contains(control)) continue;
    const sameConversationRow = control.closest('.conversation-row') && control.closest('.conversation-row') === other.closest('.conversation-row');
    if (sameConversationRow && (control.matches('.conversation') && other.closest('.conversation-actions') || other.matches('.conversation') && control.closest('.conversation-actions'))) continue;
    if (control.closest('.autocomplete,.conversation-menu,.new-messages') !== other.closest('.autocomplete,.conversation-menu,.new-messages') && (control.closest('.autocomplete,.conversation-menu,.new-messages') || other.closest('.autocomplete,.conversation-menu,.new-messages'))) continue;
    if (overlap(rect(control), rect(other))) findings.push({ type: 'interactive-overlap', first: identify(control), second: identify(other), firstBox: rect(control), secondBox: rect(other) });
  }
  for (const bubble of visible.filter(element => element.matches('.bubble'))) {
    const outer = rect(bubble);
    for (const element of bubble.querySelectorAll('*')) {
      if (element.closest('pre')) continue;
      const inner = rect(element);
      if (inner.left < outer.left - tolerance || inner.right > outer.right + tolerance) findings.push({ type: 'bubble-content-overflow', element: identify(element), outer, inner });
    }
  }
  for (const content of visible.filter(element => element.matches('.message-content'))) {
    const outer = rect(content);
    for (const tick of content.querySelectorAll('.receipt-icon,.message-state')) {
      const inner = rect(tick);
      if (inner.left < outer.left - tolerance || inner.right > outer.right + tolerance) findings.push({ type: 'receipt-overflow', element: identify(tick), outer, inner });
    }
  }
  const regions = ['.chat-header', '#notice:not([hidden])', '.transcript-shell', '.composer-wrap'].map(selector => document.querySelector(selector)).filter(element => element && rendered(element));
  for (let index = 0; index < regions.length - 1; index++) if (rect(regions[index]).bottom > rect(regions[index + 1]).top + tolerance) findings.push({ type: 'chat-region-overlap', first: identify(regions[index]), second: identify(regions[index + 1]) });
  const dockedRegions = ['#sidebar', '#chat', '#details'].map(selector => document.querySelector(selector)).filter(element => element && rendered(element) && getComputedStyle(element).position === 'static');
  for (let index = 0; index < dockedRegions.length; index++) for (const other of dockedRegions.slice(index + 1)) {
    const region = dockedRegions[index];
    if (overlap(rect(region), rect(other))) findings.push({ type: 'docked-panel-overlap', first: identify(region), second: identify(other), firstBox: rect(region), secondBox: rect(other) });
  }
  for (const dialog of visible.filter(element => element.matches('dialog[open]'))) {
    const box = rect(dialog);
    if (box.top < -tolerance || box.bottom > innerHeight + tolerance) findings.push({ type: 'dialog-viewport-overflow', element: identify(dialog), box });
  }
  for (const drawer of visible.filter(element => element.matches('.sidebar.open,.details.open'))) {
    const box = rect(drawer);
    const hit = document.elementFromPoint((box.left + box.right) / 2, (box.top + box.bottom) / 2);
    if (!hit || !drawer.contains(hit)) findings.push({ type: 'drawer-hit-test', element: identify(drawer), hit: hit ? identify(hit) : null });
  }
  const focused = document.activeElement;
  if (focused && focused !== document.body && inView(focused) && focused.matches(':focus-visible')) {
    const style = getComputedStyle(focused);
    const extent = style.outlineStyle === 'none' ? 0 : Math.max(0, parseFloat(style.outlineWidth) + parseFloat(style.outlineOffset));
    const box = rect(focused);
    if (extent) for (let ancestor = focused.parentElement; ancestor; ancestor = ancestor.parentElement) {
      const ancestorStyle = getComputedStyle(ancestor);
      const ancestorBox = rect(ancestor);
      const scrollport = { left: ancestorBox.left + ancestor.clientLeft, top: ancestorBox.top + ancestor.clientTop };
      scrollport.right = scrollport.left + ancestor.clientWidth;
      scrollport.bottom = scrollport.top + ancestor.clientHeight;
      const focusTolerance = .25;
      if (/(auto|scroll|hidden|clip)/.test(ancestorStyle.overflowX) && (box.left - extent < scrollport.left - focusTolerance || box.right + extent > scrollport.right + focusTolerance) || /(auto|scroll|hidden|clip)/.test(ancestorStyle.overflowY) && (box.top - extent < scrollport.top - focusTolerance || box.bottom + extent > scrollport.bottom + focusTolerance)) findings.push({ type: 'focus-outline-clipped', element: identify(focused), ancestor: identify(ancestor), box, ancestorBox, scrollport, extent });
    }
  }
  const rowGeometry = [...document.querySelectorAll('#contacts .contact')].filter(inView).map(element => ({ avatar: rect(element.querySelector('.avatar')), status: rect(element.querySelector('.status-dot')) }));
  if (rowGeometry.length > 1 && rowGeometry.some(row => Math.abs(row.avatar.left - rowGeometry[0].avatar.left) > tolerance || Math.abs(row.status.right - rowGeometry[0].status.right) > tolerance)) findings.push({ type: 'contact-row-misalignment', rows: rowGeometry });
  return { viewport: { width: innerWidth, height: innerHeight }, theme: document.documentElement.dataset.theme,
    documentWidth: document.documentElement.scrollWidth, findings,
    elements: visible.map(element => ({ selector: identify(element), box: rect(element), clientWidth: element.clientWidth, scrollWidth: element.scrollWidth, clientHeight: element.clientHeight, scrollHeight: element.scrollHeight })),
    allowances: ['Intentional ellipsis: chat/conversation titles, previews, member subtitle, reply banner.', 'Code pre blocks intentionally scroll locally.', 'Conversation action buttons occupy reserved padding inside their conversation row.', 'Receipt icons intentionally sit in message-actions below their bubble.'] };
}

let server;
let browser;
let userData;
let cdp;
const results = [];
const plannedMatrix = (smoke ? [[390, 844]] : viewports).flatMap(([width, height]) => (smoke ? ['dark'] : ['dark', 'light']).flatMap(theme => states.filter(state => !(state === 'sidebar' && width >= 900 || state === 'details' && width >= 1200)).map(state => ({ width, height, theme, state }))));
try {
  await mkdir(output, { recursive: true });
  source = await readFile(path.join(root, 'server-rust/src/index.html'), 'utf8');
  assert.equal(source, await readFile(path.join(root, 'web/index.html'), 'utf8'), 'HTML mirrors differ');
  assert.ok(Buffer.byteLength(source) < 80000, 'HTML exceeds strict size limit');
  let origin = 'http://127.0.0.1:18765';
  if (transport === 'http') {
    server = createServer(async (request, response) => {
      try {
        const chunks = [];
        for await (const chunk of request) chunks.push(chunk);
        const body = Buffer.concat(chunks).toString();
        const result = fixture(new URL(request.url, origin), request.method, body ? JSON.parse(body) : {});
        response.writeHead(result.status, { 'Content-Type': result.type, 'Cache-Control': 'no-store', ...result.headers });
        response.end(result.body);
      } catch (error) { response.writeHead(500); response.end(JSON.stringify({ error: error.message })); }
    });
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    origin = `http://127.0.0.1:${server.address().port}`;
  }
  userData = await mkdtemp(path.join(tmpdir(), 'muse-geometry-'));
  const executable = process.env.CHROMIUM_PATH || '/opt/meta-chromium/chrome';
  const args = ['--headless', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-first-run', '--remote-debugging-pipe', `--user-data-dir=${userData}`];
  if (executable === '/opt/meta-chromium/chrome') {
    const policy = '/var/lib/hatch-browser/rootfs-base/usr/share/hatch/chromium/webgl-allowed-domains.txt';
    args.push(`--hatch-webgl-allowed-domains-file=${policy}`, `--hatch-webgl-allowed-domains-sha256=${createHash('sha256').update(await readFile(policy)).digest('hex')}`);
  }
  args.push('about:blank');
  browser = spawn(executable, args, { stdio: ['ignore', 'ignore', 'pipe', 'pipe', 'pipe'] });
  cdp = new CDP(browser);
  const targets = await cdp.send('Target.getTargets');
  const target = targets.targetInfos.find(item => item.type === 'page');
  cdp.sessionId = (await cdp.send('Target.attachToTarget', { targetId: target.targetId, flatten: true })).sessionId;
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: 'localStorage.clear();' });
  if (transport === 'intercept') await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*' }] });
  await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
  const wait = async expression => {
    for (let attempt = 0; attempt < 100; attempt++) {
      if (await cdp.evaluate(expression)) return;
      await new Promise(resolve => setTimeout(resolve, 50));
    }
    throw Error(`Page readiness timeout: ${expression}`);
  };
  const click = selector => cdp.evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
  const fill = (selector, value) => cdp.evaluate(`(() => { const element = document.querySelector(${JSON.stringify(selector)}); element.value = ${JSON.stringify(value)}; element.focus(); element.setSelectionRange?.(element.value.length,element.value.length); element.dispatchEvent(new Event('input',{bubbles:true})); })()`);
  const sidebar = async width => { if (width < 900) await click('#open-sidebar'); };
  const details = async width => { if (width < 1200) await click('#open-details'); };
  for (const [width, height] of smoke ? [[390, 844]] : viewports) for (const theme of smoke ? ['dark'] : ['dark', 'light']) {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: width < 900 });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: width < 900 });
    for (const state of states) {
      if (state === 'sidebar' && width >= 900 || state === 'details' && width >= 1200) continue;
      authenticated = state !== 'login';
      await cdp.send('Page.navigate', { url: `${origin}/muse/` });
      await wait(state === 'login' ? `document.querySelector('#session-status')?.textContent.includes('登录')` : `document.querySelectorAll('#contacts .online').length===4 && document.querySelectorAll('#message-list .message').length===40`);
      await cdp.evaluate(`localStorage.setItem('muse-theme',${JSON.stringify(theme)}); document.querySelector('.theme-toggle').click();`);
      if (await cdp.evaluate('document.documentElement.dataset.theme') !== theme) await click('.theme-toggle');
      if (state === 'sidebar') await sidebar(width);
      if (state === 'details') await details(width);
      if (state === 'group') { await sidebar(width); await click('#new-group'); }
      if (state === 'rename') { await details(width); await click('#rename-conversation'); }
      if (state === 'shortcuts') { await details(width); await click('#keyboard-help'); }
      if (state === 'search') {
        await click('#message-search-button');
        await fill('#message-search', '布局');
        await cdp.evaluate(`document.querySelector('#message-search-form').requestSubmit()`);
        await wait(`document.querySelectorAll('.search-result').length===7`);
      }
      if (state === 'mentions') { await fill('#message-body', '@'); await wait(`!document.querySelector('#mention-list').hidden`); }
      if (state === 'focused') {
        await click('[data-reply="38"]');
        await fill('#message-body', longChinese.slice(0, 170) + '\n' + longUrl);
      }
      if (state === 'context') {
        await sidebar(width);
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
        await cdp.evaluate(`document.querySelector('[data-conversation="1"]').dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true,clientX:innerWidth-2,clientY:innerHeight-2})); document.querySelector('#conversation-menu button').focus();`);
      }
      if (state === 'midway') await cdp.evaluate(`const transcript=document.querySelector('#transcript'); transcript.scrollTop=(transcript.scrollHeight-transcript.clientHeight)*.5;`);
      if (state === 'code-focus') {
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
        await cdp.evaluate(`const control=[...document.querySelectorAll('[data-copy-code]')].at(-1); control.scrollIntoView({block:'center'}); control.focus();`);
      }
      if (state === 'transcript-focus') {
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
        await cdp.evaluate(`document.querySelector('#transcript').focus()`);
      }
      if (state === 'archived') { await sidebar(width); await click('#archived-toggle'); }
      if (state === 'empty') { await sidebar(width); await click('[data-conversation="3"]'); await wait(`document.querySelector('#empty-title').textContent==='第一句话，留给你'`); }
      await cdp.evaluate(`new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))`);
      const geometry = await cdp.evaluate(`(${inspectGeometry.toString()})()`);
      const filename = `${width}x${height}-${theme}-${state}`;
      const screenshot = await cdp.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
      await writeFile(path.join(output, filename + '.png'), Buffer.from(screenshot.data, 'base64'));
      await writeFile(path.join(output, filename + '.json'), JSON.stringify(geometry, null, 2) + '\n');
      results.push({ viewport: `${width}x${height}`, theme, state, findings: geometry.findings, screenshot: filename + '.png' });
      console.log(`${geometry.findings.length ? 'FINDINGS' : 'PASS'} ${filename}: ${geometry.findings.length}`);
    }
  }
  const summary = { status: results.some(item => item.findings.length) || cdp.pageErrors.length ? 'findings' : 'geometry-clean-needs-human-review', transport, sourceSha256: createHash('sha256').update(source).digest('hex'), plannedCaseCount: plannedMatrix.length, plannedMatrix, cases: results.length, pageErrors: cdp.pageErrors, results };
  await writeFile(path.join(output, 'summary.json'), JSON.stringify(summary, null, 2) + '\n');
  if (summary.status === 'findings') process.exitCode = 1;
} catch (error) {
  const failure = { status: 'blocked', transport, sourceSha256: source ? createHash('sha256').update(source).digest('hex') : null, plannedCaseCount: plannedMatrix.length, plannedMatrix, renderedCases: results.length, error: error.stack, browserStderr: cdp?.stderr || '',
    unrenderedViewports: smoke ? [[390, 844]] : viewports, requestedThemes: smoke ? ['dark'] : ['dark', 'light'], requestedStates: states, results };
  await mkdir(output, { recursive: true });
  await writeFile(path.join(output, `startup-${transport}-failure.json`), JSON.stringify(failure, null, 2) + '\n');
  console.error(error.stack);
  process.exitCode = 1;
} finally {
  browser?.kill('SIGKILL');
  if (server?.listening) await new Promise(resolve => server.close(resolve));
  if (userData) await rm(userData, { recursive: true, force: true });
}
