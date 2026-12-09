'use strict';

// Run with: node --test tests/config.test.js
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const script = fs.readFileSync(path.join(__dirname, '../web/config.js'), 'utf8');
const tick = () => new Promise(resolve => setImmediate(resolve));
const response = (status, body = {}) => ({ ok: status >= 200 && status < 300, status, json: async () => body });

function setup({ schedule = null, zone = 'Europe/Berlin', referrer = 'https://chaster.app/config', post, save } = {}) {
  const elements = {};
  function element() {
    return {
      children: [], value: '', textContent: '', hidden: true, listeners: {},
      append(...children) { this.children.push(...children); },
      setAttribute() {},
      addEventListener(type, callback) { this.listeners[type] = callback; },
      reportValidity() { return this.valid !== false; },
      remove() {},
    };
  }
  for (const id of ['status', 'schedule', 'weekdays', 'overrides', 'add', 'timezone', 'secret', 'generate-secret']) elements[id] = element();
  const messages = [];
  const calls = [];
  const timers = new Map();
  let nextTimer = 0;
  let listener;
  const parent = { postMessage(data, origin) {
    const message = JSON.parse(data);
    if (post) post(message);
    messages.push({ message, origin });
  } };
  const window = { parent, addEventListener(type, callback) { if (type === 'message') listener = callback; } };
  const context = {
    document: { referrer, querySelector: selector => elements[selector.slice(1)], createElement: element, createTextNode: text => ({ textContent: text }) },
    window, location: { hash: '#' + encodeURIComponent(JSON.stringify({ partnerConfigurationToken: 'test-token' })), pathname: '/config' },
    history: { replaceState() {} }, URL, AbortController,
    Intl: { DateTimeFormat: () => ({ resolvedOptions: () => { if (zone instanceof Error) throw zone; return { timeZone: zone }; } }) },
    setTimeout(callback, ms) { const id = ++nextTimer; timers.set(id, { callback, ms }); return id; },
    clearTimeout(id) { timers.delete(id); },
    fetch(url, options) {
      calls.push({ url, options });
      if (url.endsWith('/load')) return Promise.resolve(response(200, { schedule }));
      return save ? save(options) : Promise.resolve(response(204));
    },
  };
  vm.runInNewContext(script, context, { filename: 'config.js' });
  const send = (changes = {}) => listener({ source: parent, origin: 'https://chaster.app', data: JSON.stringify({ type: 'chaster', event: 'partner_configuration_save' }), ...changes });
  return { elements, messages, calls, timers, parent, send };
}

const events = env => env.messages.map(item => item.message.event);

test('suggests an editable browser zone only for a new schedule', async () => {
  const env = setup();
  await tick();
  assert.equal(env.elements.timezone.value, 'Europe/Berlin');
  env.elements.timezone.value = 'Asia/Tokyo';
  await env.send();
  const body = JSON.parse(env.calls[1].options.body);
  assert.equal(body.schedule.timezone, 'Asia/Tokyo');
  assert.deepEqual(events(env), ['capabilities', 'save_loading', 'save_success']);
  assert.ok(env.messages.every(item => item.origin === 'https://chaster.app'));

  const existing = setup({ schedule: { timezone: 'America/New_York', weekdays: [null, null, null, null, null, null, null], overrides: [] } });
  await tick();
  assert.equal(existing.elements.timezone.value, 'America/New_York');
  const noZone = setup({ zone: new Error('unavailable') });
  await tick();
  assert.equal(noZone.elements.timezone.value, '');
  assert.equal(noZone.elements.schedule.hidden, false);
});

test('rejects untrusted messages and fails closed for untrusted referrers', async () => {
  const env = setup();
  await tick();
  await env.send({ origin: 'https://evil.chaster.app.evil.test' });
  await env.send({ source: {} });
  await env.send({ data: '{' });
  await env.send({ data: { type: 'chaster', event: 'partner_configuration_save' } });
  await env.send({ data: JSON.stringify({ type: 'other', event: 'partner_configuration_save' }) });
  assert.equal(env.calls.length, 1);
  assert.deepEqual(events(env), ['capabilities']);
  const invalid = setup({ referrer: 'https://chaster.app.evil.test/' });
  await tick();
  assert.equal(invalid.calls.length, 0);
  assert.equal(invalid.elements.schedule.hidden, true);
  assert.match(invalid.elements.status.textContent, /Unable to load/);
});

test('validation and server rejection report failure and allow correction', async () => {
  const env = setup({ save: () => Promise.resolve(response(400)) });
  await tick();
  env.elements.schedule.valid = false;
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.match(env.elements.status.textContent, /required fields/);
  env.elements.schedule.valid = true;
  await env.send();
  assert.equal(env.calls.length, 2);
  assert.match(env.elements.status.textContent, /schedule was rejected/);
  assert.deepEqual(events(env), ['capabilities', 'save_loading', 'save_failed', 'save_loading', 'save_failed']);
});

test('times out a hung save even if fetch ignores abort, and blocks another until reopened', async () => {
  let resolveSave;
  const env = setup({ save: () => new Promise(resolve => { resolveSave = resolve; }) });
  await tick();
  const pending = env.send();
  assert.equal(env.elements.status.textContent, 'Saving…');
  assert.equal(env.timers.size, 1);
  const timer = [...env.timers.values()][0];
  assert.equal(timer.ms, 15000);
  await env.send(); // Duplicate while pending is ignored.
  assert.equal(env.calls.length, 2);
  timer.callback();
  await pending;
  assert.equal(env.calls[1].options.signal.aborted, true);
  assert.equal(env.timers.size, 0);
  assert.match(env.elements.status.textContent, /may have succeeded/);
  assert.deepEqual(events(env), ['capabilities', 'save_loading', 'save_failed']);
  resolveSave(response(204));
  await tick();
  assert.deepEqual(events(env), ['capabilities', 'save_loading', 'save_failed']);
  await env.send();
  assert.equal(env.calls.length, 2);
  assert.equal(events(env).at(-1), 'save_failed');
});

test('network and upstream failures have uncertain outcomes', async () => {
  for (const save of [() => Promise.reject(new Error('offline')), () => Promise.resolve(response(502))]) {
    const env = setup({ save });
    await tick();
    await env.send();
    assert.match(env.elements.status.textContent, /may have succeeded/);
    assert.equal(events(env).at(-1), 'save_failed');
    await env.send();
    assert.equal(env.calls.length, 2);
  }
});

test('notification failures are visible and do not leave saving stuck', async () => {
  let failLoading = true;
  const env = setup({ post(message) { if (message.event === 'save_loading' && failLoading) { failLoading = false; throw new Error('postMessage failed'); } } });
  await tick();
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.match(env.elements.status.textContent, /Could not notify Chaster/);
  assert.equal(events(env).at(-1), 'save_failed');
  await env.send();
  assert.equal(env.calls.length, 2);
  assert.equal(events(env).at(-1), 'save_success');

  const failedSuccess = setup({ post(message) { if (message.event === 'save_success') throw new Error('postMessage failed'); } });
  await tick();
  await failedSuccess.send();
  assert.match(failedSuccess.elements.status.textContent, /Saved.*Could not notify Chaster/);
  assert.equal(events(failedSuccess).includes('save_failed'), false);

  const failedCapabilities = setup({ post(message) { if (message.event === 'capabilities') throw new Error('postMessage failed'); } });
  await tick();
  assert.match(failedCapabilities.elements.status.textContent, /Could not notify Chaster/);
});

test('form submission does not navigate away', async () => {
  const env = setup();
  await tick();
  let prevented = false;
  env.elements.schedule.listeners.submit({ preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
});
