import { readFileSync } from 'node:fs';

const source = readFileSync(new URL('../web/app.js', import.meta.url), 'utf8');

export function uiSource() {
  return source;
}

const stateNames = {
  authenticated: 'ok', authEpoch: 'ae', agents: 'ag', conversations: 'cv', conversationRevision: 'cr',
  currentId: 'ci', views: 'vw', unsupported: 'us', timer: 'tm', failures: 'fl', syncing: 'sy', again: 'an',
  drawer: 'dr', drawerFocus: 'df', mention: 'mn', mentionIndex: 'mi', toastTimer: 'tt', confirmation: 'cf',
  showArchived: 'sa', searchSerial: 'ss', panels: 'pn', renameId: 'ri', renameSerial: 'rs', updating: 'up', menuId: 'cm',
};

export function exposeState(state) {
  for (const [name, key] of Object.entries(stateNames)) {
    const descriptor = Object.getOwnPropertyDescriptor(state, name);
    if (descriptor && 'value' in descriptor && !Object.hasOwn(state, key)) state[key] = descriptor.value;
    Object.defineProperty(state, name, {
      configurable: true,
      get() { return this[key]; },
      set(value) { this[key] = value; },
    });
  }
  return state;
}

export function snippetSupport(source, sandbox) {
  exposeState(sandbox.state ||= {});
  sandbox.elements ||= {};
  const helpers = source.split('\n').filter(line => /^\s*function (?:on|text|hide)\(/.test(line)).join('\n');
  return `const ui = elements, st = state;\n${helpers}`;
}
