import { readFile, writeFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const webPath = path.join(root, 'web/index.html');
const rustPath = path.join(root, 'server-rust/src/index.html');
const appPath = path.join(root, 'web/app.js');
const namesPath = path.join(root, 'tests/ui_source_names.json');
const recover = process.argv.includes('--recover');
const check = process.argv.includes('--check');

function scriptOf(html) {
  const match = html.match(/<script nonce="__CSP_NONCE__">([\s\S]*?)<\/script>/);
  if (!match) throw new Error('Expected one nonce-bearing inline script');
  return match[1];
}

function replaceScript(html, script) {
  const replacement = `<script nonce="__CSP_NONCE__">${script}</script>`;
  const next = html.replace(/<script nonce="__CSP_NONCE__">[\s\S]*?<\/script>/, replacement);
  if (next === html && !html.includes(replacement)) throw new Error('Could not replace inline script');
  return next;
}

function minifyMarkup(html) {
  return html.split(/(<(?:script|style)\b[\s\S]*?<\/(?:script|style)>)/gi)
    .map(part => /^<(?:script|style)\b/i.test(part) ? part : part.replace(/<[^>]+>/g, tag =>
      tag.replace(/="([^\s"'`=<>]+)"/g, '=$1')
        .replace(/(\s)id=([^\s"'`=<>]+)/g, '$1id="$2"')))
    .join('');
}

function compactSource(source) {
  const reference = /\b(?:ui|elements)(?:\["([\w-]+)"\]|\.([\w]+))/g;
  const counts = new Map();
  for (const match of source.matchAll(reference)) {
    const id = match[1] || match[2];
    counts.set(id, (counts.get(id) || 0) + 1);
  }
  const repeated = [...counts].filter(([, count]) => count > 1);
  const bindings = new Map(repeated.map(([id], index) => [id, `__cachedUi${index}`]));
  const declaration = 'const ui = elements, st = state;';
  if (source.split(declaration).length !== 2 || /\b__cachedUi\d+\b/.test(source)) {
    throw new Error('Expected one UI declaration and no generated element bindings');
  }
  const cached = source.replace(reference, (match, bracket, dot) => bindings.get(bracket || dot) || match)
    .replace(declaration, `${declaration}const ${repeated.map(([id]) => `${bindings.get(id)}=ui[${JSON.stringify(id)}]`).join(',')};`);
  const globals = 'document,window,String,Number,Math,encodeURIComponent';
  return `((${globals})=>{${cached}})(${globals});`;
}

if (recover) {
  const html = await readFile(webPath, 'utf8');
  const names = JSON.parse(await readFile(namesPath, 'utf8'));
  const identifiers = new RegExp(`\\b(?:${Object.keys(names).join('|')})\\b`, 'g');
  let source = scriptOf(html).replace(identifiers, identifier => names[identifier]);
  source = source.replace('saveHumanAvatar:new Map,titleOf:new Set', 'avatarRetries:new Map,activeAvatarRetries:new Set')
    .replace(/st\.saveHumanAvatar\b/g, 'st.avatarRetries')
    .replace(/st\.titleOf\b/g, 'st.activeAvatarRetries');
  await writeFile(appPath, source);
  console.log(`Recovered ${path.relative(root, appPath)} (${Buffer.byteLength(source)} bytes)`);
  process.exit(0);
}

const source = await readFile(appPath, 'utf8');
const build = await Bun.build({
  entrypoints: [appPath], target: 'browser', minify: true, write: false,
  plugins: [{
    name: 'compact-ui',
    setup(build) {
      build.onLoad({ filter: /\/web\/app\.js$/ }, () => ({ contents: compactSource(source), loader: 'js' }));
    },
  }],
});
if (!build.success) throw new Error(build.logs.map(log => log.message).join('\n'));
const bundled = await build.outputs[0].text();
const original = await readFile(webPath, 'utf8');
const generated = minifyMarkup(replaceScript(original, bundled));
const synchronized = await readFile(rustPath, 'utf8').catch(() => '');

if (check) {
  if (generated !== original || generated !== synchronized) {
    console.error('UI bundle or HTML copies are stale; run `bun scripts/build_ui.mjs`.');
    process.exit(1);
  }
  if (Buffer.byteLength(generated) >= 80_000) {
    console.error(`Generated UI is ${Buffer.byteLength(generated)} bytes; expected less than 80000.`);
    process.exit(1);
  }
  console.log(`UI source and embedded bundle match (${Buffer.byteLength(generated)} bytes).`);
  process.exit(0);
}

if (Buffer.byteLength(generated) >= 80_000) {
  console.error(`Generated UI is ${Buffer.byteLength(generated)} bytes; expected less than 80000.`);
  process.exit(1);
}
await writeFile(webPath, generated);
await writeFile(rustPath, generated);
console.log(`Built and synchronized HTML copies (${Buffer.byteLength(generated)} bytes from ${Buffer.byteLength(source)} source bytes).`);
