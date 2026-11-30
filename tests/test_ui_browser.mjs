import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const browserPath = process.env.CHROMIUM_PATH || '/opt/meta-chromium/chrome';
const delay = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));
const deadline = async (condition, label, timeout = 8000) => {
  const until = Date.now() + timeout;
  while (Date.now() < until) {
    if (await condition()) return;
    await delay(50);
  }
  throw new Error(`Timed out: ${label}`);
};
const roles = { pm: 'Muse', dev: '小怪兽', qa: '零', ops: '守岸人' };
const member = role => ({ member_type: role === 'human' ? 'human' : 'agent', role, display_name: roles[role] || 'tang' });
const breaker = (agents = 2) => ({ paused: false, consecutive_agent_messages: 2, limit: agents * 20, warning_at: Math.ceil(agents * 40 / 3), warning: false });
const makeMessage = (id, conversationId, body = `测试消息 ${id}：一起把想法变成现实。`) => ({ id, conversation_id: conversationId, sender_type: 'agent', sender_role: id % 2 ? 'pm' : 'dev', body, reply_to: null, mentions: [], created_at: new Date(Date.now() - (90 - id) * 60000).toISOString() });
const group = { id: 1, type: 'group', title: '产品讨论室', members: ['human', 'pm', 'dev'].map(member), unread_count: 3, breaker: breaker() };
const dm = { id: 2, type: 'dm', title: '零', members: ['human', 'qa'].map(member), unread_count: 1, breaker: breaker(1) };
const conversations = [group, dm];
const messages = new Map([[1, Array.from({ length: 75 }, (_, index) => makeMessage(index + 1, 1))], [2, [{ ...makeMessage(80, 2, '零的私聊消息'), sender_role: 'qa', read_by: [] }]]]);
messages.get(1)[73].body = '**重点** @dev <img src=x onerror="window.pwned=1">\n```js\nconst value = "<script>bad()</script>";\n```\n```<img onerror=bad()>\n原样展示\n```';
messages.get(1)[74].reply_to = 74;
for (const conversation of conversations) conversation.last_message = messages.get(conversation.id).at(-1);
const calls = [];
const dummySecret = randomBytes(24).toString('hex');
let authenticated = false;
let sendError = 0;
let legacy = false;
let nextMessageId = 100;
let invites = [{ id: 1, role: 'dev', redeemed: true, revoked: false, expires_at: new Date(Date.now() + 86400000).toISOString() }];
let browser;
let userData;
const browserErrors = [];

class CDP {
  constructor(process) {
    this.input = process.stdio[3];
    this.sequence = 0;
    this.pending = new Map();
    this.handlers = new Map();
    let diagnostic = '';
    process.stderr.on('data', chunk => { diagnostic = (diagnostic + chunk.toString()).slice(-1000); });
    const rejectPending = error => {
      for (const pending of this.pending.values()) pending.reject(error);
      this.pending.clear();
    };
    process.on('error', rejectPending);
    process.on('exit', code => rejectPending(new Error(`Chromium exited (${code}): ${diagnostic.trim()}`)));
    const transportFailure = error => setTimeout(() => rejectPending(new Error(diagnostic.trim() || `Chromium transport unavailable: ${error.code}`)), 25);
    this.input.on('error', transportFailure);
    process.stdio[4].on('error', transportFailure);
    let buffered = '';
    process.stdio[4].on('data', chunk => {
      buffered += chunk.toString();
      let boundary;
      while ((boundary = buffered.indexOf('\0')) >= 0) {
        const message = JSON.parse(buffered.slice(0, boundary));
        buffered = buffered.slice(boundary + 1);
        if (message.id) {
          const pending = this.pending.get(message.id);
          this.pending.delete(message.id);
          if (message.error) pending?.reject(new Error(message.error.message));
          else pending?.resolve(message.result);
        } else if (message.method === 'Runtime.exceptionThrown') browserErrors.push(message.params.exceptionDetails.text);
        else this.handlers.get(message.method)?.(message.params);
      }
    });
  }
  send(method, params = {}) {
    const id = ++this.sequence;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.input.write(JSON.stringify({ id, method, params, ...(!method.startsWith('Target.') && this.sessionId ? { sessionId: this.sessionId } : {}) }) + '\0');
    });
  }
  async evaluate(expression) {
    const response = await this.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (response.exceptionDetails) throw new Error(response.exceptionDetails.exception?.description || response.exceptionDetails.text);
    return response.result.value;
  }
}

try {
  const source = await readFile(path.join(root, 'server-rust/src/index.html'), 'utf8');
  const nonce = randomBytes(20).toString('hex');
  userData = await mkdtemp(path.join(tmpdir(), 'muse-browser-'));
  const browserArguments = ['--headless', '--disable-dev-shm-usage', '--no-first-run', '--disable-gpu', '--remote-debugging-pipe', `--user-data-dir=${userData}`, 'about:blank'];
  let executable = browserPath;
  if (browserPath === '/opt/meta-chromium/chrome') {
    executable = '/opt/hatch/bin/hatch-chromium-sandbox';
    const policyPath = '/var/lib/hatch-browser/rootfs-base/usr/share/hatch/chromium/webgl-allowed-domains.txt';
    browserArguments.push(`--hatch-webgl-allowed-domains-file=${policyPath}`, `--hatch-webgl-allowed-domains-sha256=${createHash('sha256').update(await readFile(policyPath)).digest('hex')}`);
  }
  browser = spawn(executable, browserArguments, { stdio: ['ignore', 'ignore', 'pipe', 'pipe', 'pipe'] });
  const cdp = new CDP(browser);
  const targets = await cdp.send('Target.getTargets');
  const targetId = targets.targetInfos.find(target => target.type === 'page')?.targetId || (await cdp.send('Target.createTarget', { url: 'about:blank' })).targetId;
  cdp.sessionId = (await cdp.send('Target.attachToTarget', { targetId, flatten: true })).sessionId;
  const origin = 'http://muse.test';
  cdp.handlers.set('Fetch.requestPaused', async ({ requestId, request }) => {
    const url = new URL(request.url);
    const reply = (status, body, extra = {}) => {
      return cdp.send('Fetch.fulfillRequest', { requestId, responseCode: status, responseHeaders: Object.entries({ 'Content-Type': 'application/json', 'Cache-Control': 'no-store', ...extra }).map(([name, value]) => ({ name, value })), body: Buffer.from(JSON.stringify(body)).toString('base64') });
    };
    if (url.pathname === '/muse/') {
      return cdp.send('Fetch.fulfillRequest', { requestId, responseCode: 200, responseHeaders: [{ name: 'Content-Type', value: 'text/html; charset=utf-8' }, { name: 'Content-Security-Policy', value: `default-src 'none'; script-src 'nonce-${nonce}'; style-src 'nonce-${nonce}'; connect-src 'self'; base-uri 'none'; form-action 'self'` }], body: Buffer.from(source.replaceAll('__CSP_NONCE__', nonce)).toString('base64') });
    }
    const payload = request.postData ? JSON.parse(request.postData) : undefined;
    const route = url.pathname.replace(/^\/muse\/api\//, '');
    calls.push({ route, query: Object.fromEntries(url.searchParams), method: request.method, payload });
    if (route === 'session') return legacy ? reply(404, { error: 'not_found' }) : reply(authenticated ? 200 : 401, { authenticated, sender_type: 'human', sender_role: 'human', weekly_admin_role: 'pm' });
    if (route === 'human/login') {
      assert.equal(payload.admin_token, dummySecret);
      authenticated = true;
      return reply(200, { ok: true }, { 'Set-Cookie': `test_session=${dummySecret}; HttpOnly; SameSite=Strict; Path=/muse/` });
    }
    if (!authenticated) return reply(401, { error: 'unauthorized' });
    if (legacy && !route.startsWith('admin/')) return reply(404, { error: 'not_found' });
    if (route === 'agents') return reply(200, { agents: Object.keys(roles).map(role => ({ role, display_name: roles[role], has_active_token: role !== 'ops', last_message_at: new Date().toISOString(), message_count: 12 })) });
    if (route === 'conversations' && request.method === 'GET') return reply(200, { conversations });
    if (route === 'conversations' && request.method === 'POST') {
      const created = { id: conversations.length + 1, type: payload.dm_role ? 'dm' : 'group', title: payload.title || roles[payload.dm_role], created_at: new Date().toISOString(), members: ['human', ...(payload.dm_role ? [payload.dm_role] : payload.members)].map(member), unread_count: 0, last_message: null, breaker: breaker(payload.dm_role ? 1 : payload.members.length) };
      conversations.push(created);
      messages.set(created.id, []);
      return reply(201, created);
    }
    const reset = route.match(/^conversations\/(\d+)\/breaker\/reset$/);
    if (reset) {
      const conversation = conversations.find(item => item.id === Number(reset[1]));
      if (!conversation) return reply(404, { error: 'not_found' });
      conversation.breaker = { ...conversation.breaker, paused: false, consecutive_agent_messages: 0, warning: false };
      return reply(200, conversation.breaker);
    }
    const match = route.match(/^conversations\/(\d+)\/(messages|read)$/);
    if (match) {
      const conversationId = Number(match[1]);
      const conversation = conversations.find(item => item.id === conversationId);
      if (match[2] === 'read') { conversation.unread_count = messages.get(conversationId).filter(message => message.sender_type === 'agent' && message.sender_role !== 'system' && message.id > payload.last_read_id).length; return reply(200, { ok: true, last_read_id: payload.last_read_id, unread_count: conversation.unread_count }); }
      if (request.method === 'POST') {
        if (sendError) return reply(sendError, { error: sendError === 403 ? 'breaker_paused' : 'rate_limited' });
        await delay(180);
        const sent = { ...makeMessage(nextMessageId++, conversationId, payload.body), sender_type: 'human', sender_role: 'human', reply_to: payload.reply_to, read_by: [] };
        messages.get(conversationId).push(sent);
        conversation.last_message = sent;
        return reply(201, { ...sent, breaker: conversation.breaker });
      }
      const since = Number(url.searchParams.get('since_id') || 0);
      const before = Number(url.searchParams.get('before_id') || Infinity);
      const limit = Number(url.searchParams.get('limit') || 50);
      const available = messages.get(conversationId).filter(message => message.id > since && message.id < before);
      return reply(200, { messages: url.searchParams.has('before_id') || !url.searchParams.has('since_id') ? available.slice(-limit) : available.slice(0, limit), breaker: conversation.breaker });
    }
    if (route === 'admin/invites' && request.method === 'GET') return reply(200, { invites });
    if (route === 'admin/invites' && request.method === 'POST') {
      const invite = { id: invites.length + 1, role: payload.role, redeemed: false, revoked: false, expires_at: new Date(Date.now() + 86400000).toISOString() };
      invites.push(invite);
      return reply(201, { ...invite, code: randomBytes(16).toString('hex') });
    }
    if (route === 'admin/invites/revoke') { invites = invites.filter(invite => invite.id !== payload.invite_id); return reply(200, { ok: true }); }
    if (route === 'admin/tokens/revoke') return reply(200, { revoked: 1 });
    reply(404, { error: 'not_found' });
  });
  await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*' }] });
  await cdp.send('Runtime.enable');
  await cdp.send('Page.enable');
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });
  const evaluate = expression => cdp.evaluate(expression);
  const waitFor = (expression, label) => deadline(() => evaluate(expression), label);
  const click = selector => evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
  const fill = (selector, value) => evaluate(`(() => { const element = document.querySelector(${JSON.stringify(selector)}); element.value = ${JSON.stringify(value)}; element.focus(); element.setSelectionRange?.(element.value.length, element.value.length); element.dispatchEvent(new Event('input', { bubbles:true })); })()`);
  const submit = selector => evaluate(`document.querySelector(${JSON.stringify(selector)}).requestSubmit()`);
  const screenshot = async filename => {
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
    await writeFile(filename, Buffer.from(shot.data, 'base64'));
  };
  const check = label => console.log(`PASS ${label}`);

  await cdp.send('Page.navigate', { url: `${origin}/muse/` });
  await waitFor(`document.querySelector('#session-status')?.textContent.includes('登录')`, 'login card');
  assert.equal(await evaluate(`document.querySelector('.theme-toggle').getAttribute('role')`), 'switch');
  assert.equal(await evaluate(`document.querySelector('.theme-toggle').getAttribute('aria-checked')`), 'false');
  await screenshot('/tmp/muse-ui-login.png');
  await fill('#admin-token', dummySecret);
  await submit('#login-form');
  await waitFor(`!document.querySelector('#app').hidden && document.querySelectorAll('#conversations [data-conversation]').length === 2`, 'authenticated conversations');
  await waitFor(`document.querySelectorAll('#message-list .message').length === 50`, 'initial history');
  assert.equal(await evaluate(`document.querySelectorAll('#contacts [data-dm]').length`), 4);
  assert.equal(await evaluate(`document.querySelector('#admin-token').value`), '');
  assert.ok((await cdp.send('Network.getCookies', { urls: [origin] })).cookies.some(cookie => cookie.name === 'test_session' && cookie.httpOnly));
  check('login with cookie and four contacts / two conversations under /muse/');

  assert.equal(await evaluate(`document.querySelectorAll('#message-list img, #message-list script').length`), 0);
  assert.equal(await evaluate(`window.pwned === undefined`), true);
  assert.equal(await evaluate(`document.querySelector('#message-74 strong').textContent`), '小怪兽');
  assert.equal(await evaluate(`document.querySelector('#message-74 .markdown strong').textContent`), '重点');
  assert.equal(await evaluate(`document.querySelectorAll('#message-74 .code-block').length`), 2);
  assert.equal(await evaluate(`document.querySelector('#message-74 .mention-chip').textContent`), '@小怪兽');
  check('markdown formatting, mention chips, code blocks and hostile HTML escaping');

  await fill('#message-body', '@');
  const mentions = await evaluate(`[...document.querySelectorAll('#mention-list .mention-option')].map(element => element.textContent)`);
  assert.deepEqual(mentions.sort(), ['@Muse', '@小怪兽', '@所有人'].sort());
  await click('#mention-option-0');
  assert.match(await evaluate(`document.querySelector('#message-body').value`), /^@Muse /);
  await click('[data-reply="74"]');
  messages.get(1).push(makeMessage(99, 1, '发信前尚未轮询到的代理消息'));
  await fill('#message-body', '测试回复 @dev');
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
  await waitFor(`document.querySelector('#message-list .pending') !== null`, 'optimistic send');
  await waitFor(`document.querySelector('#message-100') !== null`, 'confirmed send');
  await waitFor(`document.querySelector('#message-99') !== null`, 'GET cursor preserves unseen message before own POST');
  assert.equal(calls.find(call => call.method === 'POST' && call.route === 'conversations/1/messages').payload.reply_to, 74);
  assert.equal(await evaluate(`document.querySelector('#message-body').value`), '');
  check('member autocomplete, optimistic Enter reply and GET cursor keeps unseen earlier message');

  await click('#load-older');
  await waitFor(`document.querySelector('#message-1') !== null`, 'older messages');
  assert.ok(calls.some(call => call.query.before_id === '26'));
  await evaluate(`document.querySelector('#transcript').scrollTop = 100`);
  messages.get(1).push(makeMessage(101, 1, '轮询带来的新消息'));
  group.last_message = messages.get(1).at(-1);
  await waitFor(`document.querySelector('#message-101') !== null`, 'incremental poll');
  assert.ok(calls.some(call => call.route === 'conversations/1/messages' && call.query.since_id === '100'));
  assert.equal(await evaluate(`document.querySelector('#new-messages').hidden`), false);
  await click('#new-messages');
  await deadline(() => calls.some(call => call.route === 'conversations/1/read' && call.payload.last_read_id === 101), 'read marker');
  check('before_id pagination, since_id polling, scroll-preserving new pill and read marker');

  for (const status of [403, 429]) {
    sendError = status;
    await fill('#message-body', `保留失败消息 ${status}`);
    await submit('#message-form');
    await waitFor(`document.querySelector('.message.failed') !== null`, `failed send ${status}`);
    const failedText = await evaluate(`document.querySelector('.message.failed').textContent`);
    assert.ok(failedText.includes(String(status)));
    assert.ok(status === 403 ? failedText.includes('暂停') : failedText.includes('稍等'));
    await click('[data-edit-message]');
    assert.equal(await evaluate(`document.querySelector('#message-body').value`), `保留失败消息 ${status}`);
    await fill('#message-body', '');
  }
  sendError = 0;
  check('friendly 403 breaker / 429 errors preserve editable failed messages');

  await click('[data-dm="qa"]');
  await waitFor(`document.querySelector('#chat-title').textContent === '零'`, 'open existing DM');
  await fill('#message-body', '@');
  assert.deepEqual(await evaluate(`[...document.querySelectorAll('#mention-list .mention-option')].map(element => element.textContent).sort()`), ['@零']);
  await fill('#message-body', '');
  await click('[data-dm="ops"]');
  await waitFor(`document.querySelector('#chat-title').textContent === '守岸人'`, 'create missing DM');
  assert.ok(calls.some(call => call.route === 'conversations' && call.payload?.dm_role === 'ops'));
  await click('#new-group');
  await fill('#group-name', '联调小组');
  await click('#group-choices input[value="pm"]');
  await click('#group-choices input[value="qa"]');
  await submit('#group-form');
  await waitFor(`document.querySelector('#chat-title').textContent === '联调小组'`, 'new group');
  const createdGroup = calls.find(call => call.payload?.title === '联调小组');
  assert.deepEqual(createdGroup.payload.members, ['pm', 'qa']);
  await waitFor(`!document.querySelector('#chat-empty').hidden`, 'empty new conversation');
  await screenshot('/tmp/muse-ui-empty.png');
  check('open/create DMs, DM autocomplete restriction and native group modal');

  await submit('#invite-form');
  await waitFor(`!document.querySelector('#invite-result').hidden`, 'new invite');
  await click('#hide-invite');
  assert.equal(await evaluate(`document.querySelector('#invite-code').textContent`), '');
  await click('[data-revoke-invite]');
  await click('#confirm-accept');
  await deadline(() => calls.some(call => call.route === 'admin/invites/revoke'), 'revoke invite');
  await waitFor(`!document.querySelector('#confirm-dialog').open`, 'invite confirmation closes');
  await submit('#revoke-form');
  await click('#confirm-accept');
  await deadline(() => calls.some(call => call.route === 'admin/tokens/revoke' && call.payload.role), 'revoke token');
  await waitFor(`!document.querySelector('#confirm-dialog').open`, 'token confirmation closes');
  await click('#reset-breaker');
  await deadline(() => calls.some(call => call.route === 'conversations/4/breaker/reset'), 'reset current breaker');
  check('create/hide/revoke invites, revoke role token and scoped breaker reset');

  await click('[data-conversation="1"]');
  await fill('#message-body', '');
  assert.equal(await evaluate(`document.querySelector('#breaker-meter').tagName`), 'PROGRESS');
  assert.ok(await evaluate(`parseFloat(getComputedStyle(document.querySelector('#breaker-meter')).height) <= 8`));
  assert.equal(await evaluate(`getComputedStyle(document.querySelector('#transcript')).scrollbarWidth`), 'thin');
  await screenshot('/tmp/muse-ui-desktop.png');
  await click('#sidebar .theme-toggle');
  assert.equal(await evaluate(`document.documentElement.dataset.theme`), 'light');
  assert.ok(await evaluate(`[...document.querySelectorAll('.theme-toggle')].every(button => button.getAttribute('aria-checked') === 'true')`));
  assert.equal(await evaluate(`document.documentElement.scrollWidth <= innerWidth`), true);
  await screenshot('/tmp/muse-ui-desktop-light.png');
  await click('#sidebar .theme-toggle');
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 1 });
  const tap = async (selector, point = null) => {
    await waitFor(`document.querySelector('#app').getAnimations({ subtree: true }).every(animation => !Number.isFinite(animation.effect.getComputedTiming().endTime) || animation.playState !== 'running')`, 'settled drawer animations');
    const target = await evaluate(`(() => { const element = document.querySelector(${JSON.stringify(selector)}); const bounds = element.getBoundingClientRect(); const point = ${JSON.stringify(point)} || { x: bounds.left + bounds.width / 2, y: bounds.top + bounds.height / 2 }; const hit = document.elementFromPoint(point.x, point.y); return { ...point, reachable: element.contains(hit), actual: hit?.id || hit?.tagName }; })()`);
    assert.equal(target.reachable, true, `${selector} must receive touch input; hit ${target.actual}`);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: target.x, y: target.y }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  };
  await tap('#open-sidebar');
  await waitFor(`document.querySelector('#sidebar').classList.contains('open')`, 'sidebar opens from touch');
  assert.equal(await evaluate(`document.querySelector('#sidebar').classList.contains('open') && document.querySelector('#chat').inert`), true);
  await tap('#sidebar .theme-toggle');
  await waitFor(`document.documentElement.dataset.theme === 'light'`, 'sidebar theme toggle receives touch');
  assert.ok(await evaluate(`[...document.querySelectorAll('.theme-toggle')].every(button => button.getAttribute('aria-checked') === 'true')`));
  await tap('#conversation-search');
  await waitFor(`document.activeElement === document.querySelector('#conversation-search') && document.querySelector('#sidebar').classList.contains('open')`, 'sidebar input receives touch focus');
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  assert.equal(await evaluate(`document.querySelector('#sidebar').classList.contains('open')`), false);
  assert.equal(await evaluate(`document.activeElement.id`), 'open-sidebar');
  await tap('#open-sidebar');
  await waitFor(`document.querySelector('#sidebar').classList.contains('open')`, 'sidebar reopens from touch');
  await tap('#drawer-backdrop', await evaluate(`({ x: (document.querySelector('#sidebar').getBoundingClientRect().right + innerWidth) / 2, y: innerHeight / 2 })`));
  await waitFor(`!document.querySelector('#sidebar').classList.contains('open') && document.querySelector('#drawer-backdrop').hidden && !document.querySelector('#chat').inert && document.activeElement.id === 'open-sidebar'`, 'sidebar backdrop dismissal restores focus');
  await tap('#open-details');
  await waitFor(`document.querySelector('#details').classList.contains('open') && document.querySelector('#chat').inert`, 'details opens from touch');
  await evaluate(`document.querySelector('#invite-ttl').scrollIntoView({ block: 'center' })`);
  await tap('#invite-ttl');
  await waitFor(`document.activeElement === document.querySelector('#invite-ttl') && document.querySelector('#details').classList.contains('open')`, 'details input receives touch focus');
  await tap('#drawer-backdrop', await evaluate(`({ x: document.querySelector('#details').getBoundingClientRect().left / 2, y: innerHeight / 2 })`));
  await waitFor(`!document.querySelector('#details').classList.contains('open') && document.querySelector('#drawer-backdrop').hidden && !document.querySelector('#chat').inert && document.activeElement.id === 'open-details'`, 'details backdrop dismissal restores focus');
  await tap('#open-details');
  await waitFor(`document.querySelector('#details').classList.contains('open')`, 'details reopens from touch');
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  assert.equal(await evaluate(`!document.querySelector('#details').classList.contains('open') && document.activeElement.id === 'open-details'`), true);
  assert.equal(await evaluate(`document.documentElement.scrollWidth <= innerWidth`), true);
  await screenshot('/tmp/muse-ui-mobile.png');
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 320, height: 740, deviceScaleFactor: 1, mobile: true });
  assert.equal(await evaluate(`document.documentElement.scrollWidth <= innerWidth`), true);
  await screenshot('/tmp/muse-ui-small-mobile.png');
  await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
  assert.equal(await evaluate(`(() => { const message = document.querySelector('#message-list .message'); message.classList.add('entering'); const disabled = getComputedStyle(message).animationName === 'none' && getComputedStyle(document.querySelector('.theme-toggle'), '::before').transitionDuration.split(',').every(value => parseFloat(value) === 0); message.classList.remove('entering'); return disabled; })()`), true);
  check('mobile drawer touch hit-testing, input focus, backdrop dismissal, Escape, light theme and no horizontal overflow');
  check('sliding switch state, slim native progress, reduced motion and 320px layout');

  legacy = true;
  await click('#retry-connection');
  await waitFor(`document.querySelector('#notice-text').textContent.includes('后端尚未提供')`, '404 rollout notice');
  assert.equal(await evaluate(`document.querySelector('#app').hidden`), false);
  await cdp.send('Page.reload', { ignoreCache: true });
  await waitFor(`document.querySelector('#login-error')?.textContent.includes('后端尚未提供会话检查')`, 'legacy session notice');
  check('404 API degradation preserves UI and explains session rollout');
  assert.deepEqual(browserErrors, []);
  assert.ok(calls.every(call => !call.route.startsWith('/')));
  check('no uncaught browser exceptions; login, empty, theme and responsive screenshots saved under /tmp/muse-ui-*.png');
} catch (error) {
  console.error(`FAIL browser smoke: ${error.message}`);
  process.exitCode = 1;
} finally {
  if (browser) {
    if (browser.exitCode === null) browser.kill('SIGTERM');
    if (browser.exitCode === null) await Promise.race([new Promise(resolve => browser.once('exit', resolve)), delay(2000)]);
    if (browser.exitCode === null) browser.kill('SIGKILL');
  }
  if (userData) await rm(userData, { recursive: true, force: true, maxRetries: 3, retryDelay: 100 });
}
