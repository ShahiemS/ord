import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const wasm = await WebAssembly.compile(
  await readFile(new URL('../plugins/ord-consent/plugin.wasm', import.meta.url)),
);
const scripts = new Map([
  ['/plugins/ord-consent/assets/consent.js', await readFile(
    new URL('../plugins/ord-consent/assets/consent.js', import.meta.url), 'utf8',
  )],
]);

function decodeAttribute(value) {
  return value.replaceAll('&quot;', '"').replaceAll('&lt;', '<')
    .replaceAll('&gt;', '>').replaceAll('&amp;', '&');
}

async function render(settings = {}) {
  const { exports: plugin } = await WebAssembly.instantiate(wasm, {
    env: { ord_log() {} },
  });
  const input = Buffer.from(JSON.stringify({ settings, data: {} }));
  const pointer = plugin.alloc(input.length);
  new Uint8Array(plugin.memory.buffer, pointer, input.length).set(input);
  const packed = plugin.theme_footer(pointer, input.length);
  if (packed === 0n) return '';
  return JSON.parse(Buffer.from(
    plugin.memory.buffer, Number(packed >> 32n), Number(packed & 0xffffffffn),
  ).toString()).html;
}

function visit(html, initialCookies = '') {
  const cookies = new Map(initialCookies.split('; ').filter(Boolean).map(cookie => {
    const index = cookie.indexOf('=');
    return [cookie.slice(0, index), cookie.slice(index + 1)];
  }));
  const elements = new Map();
  for (const tag of html.matchAll(/<[^>]+\bid="([^"]+)"[^>]*>/g)) {
    const attributes = new Map([...tag[0].matchAll(/([\w-]+)="([^"]*)"/g)]
      .map(([, name, value]) => [name, decodeAttribute(value)]));
    elements.set(tag[1], {
      hidden: /\bhidden\b/.test(tag[0]),
      checked: /\bchecked\b/.test(tag[0]),
      listeners: {},
      style: { setProperty(name, value) { this[name] = value; } },
      addEventListener(name, listener) { this.listeners[name] = listener; },
      getAttribute(name) { return attributes.get(name) ?? null; },
      setAttribute(name, value) { attributes.set(name, value); },
      click() { this.listeners.click?.(); },
    });
  }
  const document = {
    getElementById(id) { return elements.get(id) ?? null; },
    get cookie() { return [...cookies].map(([key, value]) => `${key}=${value}`).join('; '); },
    set cookie(value) {
      const pair = value.split(';')[0];
      const index = pair.indexOf('=');
      cookies.set(pair.slice(0, index), pair.slice(index + 1));
    },
  };
  const events = [];
  const window = { dispatchEvent(event) { events.push(event); } };
  const context = vm.createContext({
    document, window,
    CustomEvent: class {
      constructor(type, { detail }) { this.type = type; this.detail = detail; }
    },
  });
  for (const script of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/g)) {
    const source = script[1].match(/\bsrc="([^"]+)"/)?.[1];
    assert.ok(source, 'inline scripts are forbidden by the public CSP');
    assert.equal(script[2], '', 'configuration must not use inline script content');
    const code = scripts.get(new URL(source, 'https://example.test').pathname);
    assert.ok(code, `packaged script exists: ${source}`);
    vm.runInContext(code, context);
  }
  return { elements, cookies, events, window };
}

test('new visitors see the banner without granting optional consent', async () => {
  const page = visit(await render());
  assert.equal(page.elements.get('ordc-banner').hidden, false);
  assert.equal(page.elements.get('ordc-reopen').hidden, true);
  assert.equal(page.elements.get('ordc-analytics').checked, false);
  assert.equal(page.elements.get('ordc-marketing').checked, false);
  assert.equal(page.cookies.size, 0);
});

test('saved consent keeps the reopen button visible after a reload', async () => {
  const html = await render();
  const first = visit(html);
  first.elements.get('ordc-analytics').checked = true;
  first.elements.get('ordc-save').click();
  assert.equal(first.cookies.get('ord_analytics_consent'), '1');
  assert.equal(first.cookies.get('ord_marketing_consent'), '0');
  assert.equal(first.elements.get('ordc-banner').hidden, true);
  const reloaded = visit(html, [...first.cookies].map(([k, v]) => `${k}=${v}`).join('; '));
  assert.equal(reloaded.elements.get('ordc-banner').hidden, true);
  assert.equal(reloaded.elements.get('ordc-reopen').hidden, false);
  assert.equal(reloaded.events.at(-1).detail.analytics, true);
  assert.equal(reloaded.events.at(-1).detail.marketing, false);
  reloaded.elements.get('ordc-reopen').click();
  assert.equal(reloaded.elements.get('ordc-banner').hidden, false);
  assert.equal(reloaded.elements.get('ordc-analytics').checked, true);
  assert.equal(reloaded.elements.get('ordc-marketing').checked, false);
});

test('invalid saved markers do not hide the banner', async () => {
  const html = await render();
  for (const cookie of ['ord_consent=0', 'ord_consent=', 'ord_consent=%ZZ']) {
    assert.equal(visit(html, cookie).elements.get('ordc-banner').hidden, false);
  }
});

test('cookie names containing dots match literally', async () => {
  const html = await render({ analytics_cookie: 'stats.consent' });
  const page = visit(html, 'ord_consent=1; statsXconsent=1; stats.consent=0');
  assert.equal(page.events.at(-1).detail.analytics, false);
});

test('explicit banner and reopen settings are respected', async () => {
  assert.equal(await render({ banner_enabled: 'false' }), '');
  const page = visit(await render({ reopen_enabled: 'false' }), 'ord_consent=1');
  assert.equal(page.elements.has('ordc-reopen'), false);
  page.window.ordConsent.open();
  assert.equal(page.elements.get('ordc-banner').hidden, false);
});

test('banner uses only packaged same-origin assets under the public CSP', async () => {
  const html = await render({ accent_color: '#c27132' });
  assert.doesNotMatch(html, /<style\b|\bstyle=|\bonclick=/i);
  const script = html.match(/<script src="([^"]+)" defer><\/script>/)?.[1];
  const stylesheet = html.match(/<link rel="stylesheet" href="([^"]+)">/)?.[1];
  assert.ok(script?.startsWith('/plugins/ord-consent/assets/consent.js?v='));
  assert.ok(stylesheet?.startsWith('/plugins/ord-consent/assets/consent.css?v='));
  assert.equal([...html.matchAll(/<script\b/g)].length, 1);
  const css = await readFile(new URL(`../${stylesheet.split('?')[0].slice(1)}`, import.meta.url), 'utf8');
  assert.match(css, /position: fixed/);
  const page = visit(html);
  assert.equal(page.elements.get('ordc-banner').style['--ordc-accent'], '#c27132');
  assert.equal(page.elements.get('ordc-reopen').style['--ordc-accent'], '#c27132');
});
