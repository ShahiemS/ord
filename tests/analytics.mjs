import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const loader = await readFile(new URL('../src/assets/js/analytics.js', import.meta.url), 'utf8');
const measurement = 'G-TEST123456';

function visit(cookie = '', consent = 'ord_marketing_consent') {
  const scripts = [];
  let listener;
  const window = {
    addEventListener(name, fn) {
      assert.equal(name, 'ord:consent');
      listener = fn;
    },
  };
  const document = {
    cookie,
    currentScript: { nonce: 'response-nonce', dataset: { measurement, consent } },
    createElement(tag) { assert.equal(tag, 'script'); return {}; },
    head: { appendChild(tag) { scripts.push(tag); } },
  };
  vm.runInNewContext(loader, { document, window });
  document.currentScript = null;
  return { scripts, window, change: detail => listener({ detail }) };
}

test('marketing consent loads a single nonced script and withdrawal stops tracking', () => {
  const { scripts, window, change } = visit('ord_analytics_consent=1');
  change({ analytics: true, marketing: false });
  change({ cookies: { ord_marketing_consent: 'false' } });
  assert.equal(scripts.length, 0);
  assert.equal(window.gtag, undefined);
  change({ cookies: { ord_marketing_consent: true } });
  change({ marketing: true });
  assert.deepEqual(scripts, [{
    async: true, nonce: 'response-nonce',
    src: 'https://www.googletagmanager.com/gtag/js?id=' + measurement,
  }]);
  assert.equal(window.dataLayer.length, 2);
  assert.deepEqual(Array.from(window.dataLayer[1]), ['config', measurement]);
  change({ marketing: false });
  assert.equal(window['ga-disable-' + measurement], true);
  change({ marketing: true });
  assert.equal(scripts.length, 1);
  assert.equal(window['ga-disable-' + measurement], false);
});

test('saved consent, custom cookies and explicit ungated settings', () => {
  for (const value of ['1', 'true', 'YES', '%67ranted']) {
    assert.equal(visit('a=0; ord_marketing_consent=' + value).scripts.length, 1);
  }
  for (const value of ['0', 'false', '%', 'denied', '']) {
    assert.equal(visit('ord_marketing_consent=' + value).scripts.length, 0);
  }
  const custom = visit('ord_marketing_consent=1', 'custom');
  custom.change({ cookies: { ord_marketing_consent: true }, marketing: true });
  assert.equal(custom.scripts.length, 0);
  custom.change({ cookies: { custom: true } });
  assert.equal(custom.scripts.length, 1);
  assert.equal(visit('', '').scripts.length, 1);
});
