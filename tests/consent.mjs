import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const wasm = await WebAssembly.compile(
  await readFile(new URL('../plugins/ord-consent/plugin.wasm', import.meta.url)),
);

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
    elements.set(tag[1], {
      hidden: /\bhidden\b/.test(tag[0]),
      checked: /\bchecked\b/.test(tag[0]),
      listeners: {},
      addEventListener(name, listener) { this.listeners[name] = listener; },
      setAttribute() {},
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
  for (const script of html.matchAll(/<script>([\s\S]*?)<\/script>/g)) {
    vm.runInContext(script[1], context);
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
