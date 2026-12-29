import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const script = await readFile(new URL('../src/assets/js/content.js', import.meta.url), 'utf8');

function entryList(buttonCount = 3) {
  const all = { checked: false, indeterminate: false };
  const boxes = Array.from({ length: 3 }, () => ({
    checked: false,
    matches: selector => selector === '[data-entry-check]',
  }));
  const buttons = Array.from({ length: buttonCount }, () => ({ disabled: true }));
  const count = { textContent: '' };
  const listeners = {};
  all.addEventListener = (name, listener) => { listeners[`all:${name}`] = listener; };
  const form = {
    querySelectorAll: () => boxes,
    addEventListener(name, listener) { listeners[`form:${name}`] = listener; },
  };
  const toolbar = {
    closest: () => form,
    querySelector: selector => selector === '[data-entry-select-all]' ? all : count,
    querySelectorAll: () => buttons,
  };
  vm.runInNewContext(script, {
    document: {
      querySelector: () => toolbar,
      querySelectorAll: () => [],
      addEventListener() {},
    },
    window: { addEventListener(name, listener) { listeners[`window:${name}`] = listener; } },
  });
  return { all, boxes, buttons, count, listeners };
}

test('select all enables every bulk action and clearing it disables them', () => {
  const page = entryList();
  assert.ok(page.buttons.every(button => button.disabled));
  page.all.checked = true;
  page.listeners['all:change']();
  assert.ok(page.boxes.every(box => box.checked));
  assert.ok(page.buttons.every(button => !button.disabled));
  assert.equal(page.count.textContent, '3 selected');
  page.all.checked = false;
  page.listeners['all:change']();
  assert.ok(page.boxes.every(box => !box.checked));
  assert.ok(page.buttons.every(button => button.disabled));
  assert.equal(page.count.textContent, '');
});

test('partial selection gives Select all an indeterminate state', () => {
  const page = entryList();
  page.boxes[0].checked = true;
  page.listeners['form:change']({ target: page.boxes[0] });
  assert.equal(page.all.checked, false);
  assert.equal(page.all.indeterminate, true);
  assert.equal(page.count.textContent, '1 selected');
  page.boxes.forEach(box => { box.checked = true; });
  page.listeners['form:change']({ target: page.boxes[1] });
  assert.equal(page.all.checked, true);
  assert.equal(page.all.indeterminate, false);
});

test('Trash selection enables restoration and resyncs after browser back navigation', () => {
  const page = entryList(1);
  page.boxes[1].checked = true;
  page.listeners['window:pageshow']();
  assert.equal(page.buttons[0].disabled, false);
  assert.equal(page.count.textContent, '1 selected');
  assert.equal(page.all.indeterminate, true);
});
