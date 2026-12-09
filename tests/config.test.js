'use strict';

// Run with: node --test tests/config.test.js
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const script = fs.readFileSync(path.join(__dirname, '../web/config.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, '../web/config.html'), 'utf8');
const tick = () => new Promise(resolve => setImmediate(resolve));
const response = (status, body = {}) => ({ ok: status >= 200 && status < 300, status, json: async () => body });

function setup({ schedule = null, secret = null, canManageSecret = false, zone = 'Europe/Berlin', referrer = 'https://chaster.app/config', post, load, save } = {}) {
  const elements = {};
  function element() {
    return {
      children: [], value: '', textContent: '', hidden: false, listeners: {}, attributes: {},
      append(...children) { for (const child of children) { child.parent = this; this.children.push(child); } },
      setAttribute(name, value) { this.attributes[name] = value; },
      addEventListener(type, callback) { this.listeners[type] = callback; },
      reportValidity() { return this.valid !== false; },
      focus() { this.focused = true; },
      remove() { if (this.parent) this.parent.children.splice(this.parent.children.indexOf(this), 1); },
    };
  }
  for (const id of ['status', 'schedule', 'weekdays', 'overrides', 'add', 'timezone', 'secret-section', 'secret-unavailable', 'secret', 'generate-secret']) {
    const tag = html.match(new RegExp(`<[^>]+\\bid="${id}"[^>]*>`));
    assert.ok(tag, `Missing #${id} in config.html`);
    elements[id] = element();
    elements[id].hidden = /\bhidden\b/.test(tag[0]);
    elements[id].readOnly = /\breadonly\b/.test(tag[0]);
  }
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
    crypto: { getRandomValues(bytes) { bytes.forEach((_, i) => { bytes[i] = i; }); return bytes; } },
    Intl: { DateTimeFormat: () => ({ resolvedOptions: () => { if (zone instanceof Error) throw zone; return { timeZone: zone }; } }) },
    setTimeout(callback, ms) { const id = ++nextTimer; timers.set(id, { callback, ms }); return id; },
    clearTimeout(id) { timers.delete(id); },
    fetch(url, options) {
      calls.push({ url, options });
      if (url.endsWith('/load')) return load ? load(options) : Promise.resolve(response(200, { schedule, secret, canManageSecret }));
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

test('pre-session secret controls stay hidden and saves omit the secret', async () => {
  const section = html.match(/<section\b[^>]*\bid="secret-section"[^>]*>[\s\S]*?<\/section>/);
  assert.ok(section, 'Secret section is missing from config.html');
  assert.match(section[0], /<input\b[^>]*\bid="secret"/);
  assert.match(section[0], /<button\b[^>]*\bid="generate-secret"/);
  let resolveLoad;
  const env = setup({ load: () => new Promise(resolve => { resolveLoad = resolve; }) });
  assert.equal(env.elements.schedule.hidden, true);
  assert.equal(env.elements['secret-section'].hidden, true);
  assert.equal(env.elements['secret-unavailable'].hidden, true);
  await env.send(); // Saving is unavailable until loading completes.
  assert.equal(env.calls.length, 1);
  resolveLoad(response(200, { schedule: null, secret: null, canManageSecret: false }));
  await tick();
  assert.equal(env.elements.schedule.hidden, false);
  assert.equal(env.elements['secret-section'].hidden, true);
  assert.equal(env.elements['secret-unavailable'].hidden, false);
  assert.equal(env.elements.secret.value, '');
  await env.send();
  const body = JSON.parse(env.calls[1].options.body);
  assert.equal('secret' in body, false);
  assert.deepEqual(body.schedule.wakeups, Array(7).fill(null));
  assert.deepEqual(events(env), ['capabilities', 'save_loading', 'save_success']);
  assert.equal(env.elements.status.textContent, 'Saved.');
});

test('running-session keyholder can load and rotate a secret', async () => {
  const existingSecret = 'ab'.repeat(32);
  const env = setup({ canManageSecret: true, secret: existingSecret });
  await tick();
  assert.equal(env.elements['secret-section'].hidden, false);
  assert.equal(env.elements['secret-unavailable'].hidden, true);
  assert.equal(env.elements.secret.readOnly, true);
  assert.equal(env.elements.secret.value, existingSecret);
  env.elements['generate-secret'].listeners.click();
  const generated = Array.from({ length: 32 }, (_, i) => i.toString(16).padStart(2, '0')).join('');
  assert.equal(env.elements.secret.value, generated);
  await env.send();
  assert.equal(JSON.parse(env.calls[1].options.body).secret, generated);
  assert.deepEqual(events(env), ['capabilities', 'save_loading', 'save_success']);
  assert.equal(env.elements.status.textContent, 'Saved.');
  assert.equal(JSON.stringify(env.messages).includes(existingSecret), false);
  assert.equal(JSON.stringify(env.messages).includes(generated), false);
});

test('wake-ups and overrides load, serialize and permit correction after rejection', async () => {
  const schedule = {
    timezone: 'Europe/Berlin',
    weekdays: ['22:00', null, null, null, null, null, null],
    wakeups: ['07:00', null, null, null, null, null, null],
    overrides: [{ date: '2026-12-09', time: '23:00', wakeup: '08:00' }, { date: '2026-12-10', time: null }],
  };
  const env = setup({ schedule, save(options) {
    const { schedule: submitted } = JSON.parse(options.body);
    const validPair = (bed, wake) => (bed === null && wake === null) || (bed && wake);
    return Promise.resolve(response(submitted.weekdays.every((bed, i) => validPair(bed, submitted.wakeups[i])) ? 204 : 400));
  } });
  await tick();
  const monday = env.elements.weekdays.children[0].children;
  const [first, second] = env.elements.overrides.children;
  assert.equal(monday[0].value, '22:00');
  assert.equal(monday[2].value, '07:00');
  assert.equal(monday[2].attributes['aria-label'], 'Monday wake-up');
  assert.equal(first.overrideFields.wakeup.value, '08:00');
  assert.equal(second.overrideFields.disabled.checked, true);
  second.children.at(-1).listeners.click();
  env.elements.add.listeners.click();
  const added = env.elements.overrides.children[1].overrideFields;
  added.date.value = '2026-12-11';
  added.time.value = '21:30';
  monday[2].value = '';
  await env.send();
  assert.equal(events(env).at(-1), 'save_failed');
  assert.match(env.elements.status.textContent, /schedule was rejected/);
  const rejected = JSON.parse(env.calls[1].options.body);
  assert.equal(rejected.schedule.wakeups[0], null);
  assert.deepEqual(rejected.schedule.overrides[1], { date: '2026-12-11', mode: 'custom', time: '21:30', wakeup: null });
  monday[2].value = '06:30';
  added.wakeup.value = '06:00';
  await env.send();
  assert.equal(env.calls.length, 3);
  const saved = JSON.parse(env.calls[2].options.body);
  assert.deepEqual(saved, {
    configurationToken: 'test-token',
    schedule: {
      timezone: 'Europe/Berlin',
      weekdays: ['22:00', null, null, null, null, null, null],
      wakeups: ['06:30', null, null, null, null, null, null],
      overrides: [{ date: '2026-12-09', mode: 'custom', time: '23:00', wakeup: '08:00' }, { date: '2026-12-11', mode: 'custom', time: '21:30', wakeup: '06:00' }],
    },
  });
  assert.deepEqual(events(env), ['capabilities', 'save_loading', 'save_failed', 'save_loading', 'save_success']);
  assert.equal(env.elements.status.textContent, 'Saved.');
});

test('failed configuration load keeps the form hidden and cannot save', async () => {
  const env = setup({ load: () => Promise.resolve(response(403)) });
  await tick();
  assert.equal(env.elements.schedule.hidden, true);
  assert.equal(env.elements['secret-section'].hidden, true);
  assert.match(env.elements.status.textContent, /Unable to load/);
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.deepEqual(events(env), []);
});

test('legacy missing wake-up must be entered even when a weekly default exists', async () => {
  const env = setup({ schedule: {
    timezone: 'UTC', weekdays: [null, null, '22:00', null, null, null, null],
    wakeups: [null, null, '07:00', null, null, null, null],
    overrides: [{ date: '2026-12-09', time: '23:00' }],
  } });
  await tick();
  const fields = env.elements.overrides.children[0].overrideFields;
  assert.equal(fields.wakeup.value, '');
  assert.equal(fields.legacyWarning.hidden, false);
  assert.match(fields.legacyWarning.textContent, /will not automatically use the weekly default/);
  assert.equal(fields.description.textContent, 'Bedtime 9 Dec 2026 → wake-up 10 Dec 2026 (following local day).');
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.equal(fields.wakeup.focused, true);
  assert.match(env.elements.status.textContent, /older override is missing its wake-up/);
  assert.equal(events(env).at(-1), 'save_failed');
  fields.wakeup.value = '07:00';
  fields.wakeup.listeners.input();
  assert.equal(fields.legacyWarning.hidden, true);
  assert.equal(fields.description.textContent, 'Bedtime 9 Dec 2026 → wake-up 10 Dec 2026 (following local day).');
  await env.send();
  assert.deepEqual(JSON.parse(env.calls[1].options.body).schedule.overrides, [
    { date: '2026-12-09', mode: 'custom', time: '23:00', wakeup: '07:00' },
  ]);
});

test('overrides use independent defaults, legacy disabled mode and reversible disabling', async () => {
  const env = setup({ schedule: {
    timezone: 'UTC', weekdays: [null, null, null, null, '22:00', '22:00', null],
    wakeups: [null, null, null, null, '07:00', '07:00', null],
    overrides: [
      { date: '2026-11-20', mode: 'custom', time: '23:00', wakeup: null },
      { date: '2026-11-21', mode: 'custom', time: null, wakeup: '08:00' },
      { date: '2026-11-22', mode: 'custom', time: null, wakeup: null },
      { date: '2026-11-23', time: null, wakeup: null },
      { date: '2026-11-24', mode: 'disabled', time: null, wakeup: null },
      { date: '2026-11-27', mode: 'custom', time: null, wakeup: null },
    ],
  } });
  await tick();
  const [first, second, noop, legacyDisabled, explicitDisabled, weeklyNoop] = env.elements.overrides.children.map(row => row.overrideFields);
  assert.equal(first.description.textContent, 'Bedtime 20 Nov 2026 → wake-up 21 Nov 2026 (following local day).');
  assert.equal(second.description.textContent, 'Bedtime 21 Nov 2026 → wake-up 22 Nov 2026 (following local day).');
  assert.equal(noop.disabled.checked, false);
  assert.equal(noop.description.textContent, 'Bedtime 22 Nov 2026 → wake-up 23 Nov 2026 (following local day).');
  assert.equal(weeklyNoop.disabled.checked, false);
  assert.equal(weeklyNoop.description.textContent, 'Bedtime 27 Nov 2026 → wake-up 28 Nov 2026 (following local day).');
  assert.equal(legacyDisabled.disabled.checked, true);
  assert.equal(legacyDisabled.description.textContent, 'Bedtime 23 Nov 2026 → wake-up 24 Nov 2026 (following local day; disabled).');
  assert.equal(explicitDisabled.disabled.checked, true);
  assert.equal(explicitDisabled.description.textContent, 'Bedtime 24 Nov 2026 → wake-up 25 Nov 2026 (following local day; disabled).');
  first.disabled.checked = true;
  first.disabled.listeners.change();
  assert.equal(first.time.disabled, true);
  assert.equal(first.wakeup.disabled, true);
  assert.equal(first.description.textContent, 'Bedtime 20 Nov 2026 → wake-up 21 Nov 2026 (following local day; disabled).');
  await env.send();
  assert.deepEqual(JSON.parse(env.calls[1].options.body).schedule.overrides, [
    { date: '2026-11-20', mode: 'disabled', time: null, wakeup: null },
    { date: '2026-11-21', mode: 'custom', time: null, wakeup: '08:00' },
    { date: '2026-11-22', mode: 'custom', time: null, wakeup: null },
    { date: '2026-11-23', mode: 'disabled', time: null, wakeup: null },
    { date: '2026-11-24', mode: 'disabled', time: null, wakeup: null },
    { date: '2026-11-27', mode: 'custom', time: null, wakeup: null },
  ]);
  first.disabled.checked = false;
  first.disabled.listeners.change();
  assert.equal(first.time.disabled, false);
  assert.equal(first.time.value, '23:00');
  await env.send();
  assert.deepEqual(JSON.parse(env.calls[2].options.body).schedule.overrides[0],
    { date: '2026-11-20', mode: 'custom', time: '23:00', wakeup: null });
});

test('override dates always span to the following local day', async () => {
  const env = setup({ schedule: {
    timezone: 'America/New_York', weekdays: [null, null, null, null, '21:00', null, null],
    wakeups: [null, null, null, null, '23:00', null, null], overrides: [],
  } });
  await tick();
  env.elements.add.listeners.click();
  const row = env.elements.overrides.children[0];
  const fields = row.overrideFields;
  assert.equal(fields.disabled.checked, false);
  assert.equal(fields.description.className, 'override-dates');
  assert.equal(fields.description.attributes['aria-live'], 'polite');
  assert.match(row.children[3].textContent, /Wake-up \(following day/);
  assert.match(html, /Wake-up is always on the following local day/);
  assert.match(html, /Equal times mean a 24-hour night/);
  assert.match(fields.description.textContent, /Choose the local date/);

  // Both times inherited, including a PM wake-up later than bedtime.
  fields.date.value = '2026-11-20';
  fields.date.listeners.input();
  assert.equal(fields.description.textContent, 'Bedtime 20 Nov 2026 → wake-up 21 Nov 2026 (following local day).');
  fields.time.value = '21:00';
  fields.wakeup.value = '23:00';
  fields.wakeup.listeners.input();
  assert.equal(fields.description.textContent, 'Bedtime 20 Nov 2026 → wake-up 21 Nov 2026 (following local day).');

  // Neither value is set or inherited for this date, but the date span is still clear.
  fields.time.value = '';
  fields.wakeup.value = '';
  for (const [date, expected] of [
    ['2026-04-30', 'Bedtime 30 Apr 2026 → wake-up 1 May 2026 (following local day).'],
    ['2026-12-31', 'Bedtime 31 Dec 2026 → wake-up 1 Jan 2027 (following local day).'],
    ['2028-02-28', 'Bedtime 28 Feb 2028 → wake-up 29 Feb 2028 (following local day).'],
    ['2028-02-29', 'Bedtime 29 Feb 2028 → wake-up 1 Mar 2028 (following local day).'],
    ['2027-02-28', 'Bedtime 28 Feb 2027 → wake-up 1 Mar 2027 (following local day).'],
    ['2026-03-08', 'Bedtime 8 Mar 2026 → wake-up 9 Mar 2026 (following local day).'],
  ]) {
    fields.date.value = date;
    fields.date.listeners.input();
    assert.equal(fields.description.textContent, expected);
  }
  for (const invalid of ['', '2027-02-29', 'not-a-date']) {
    fields.date.value = invalid;
    fields.date.listeners.input();
    assert.equal(fields.description.textContent, 'Choose the local date on which this night begins.');
  }
});

test('equal bedtime and wake-up are shown and saved as a next-day night', async () => {
  const env = setup({ schedule: {
    timezone: 'UTC', weekdays: ['22:00', null, null, null, null, null, null],
    wakeups: ['22:00', null, null, null, null, null, null],
    overrides: [{ date: '2026-12-07', mode: 'custom', time: '21:00', wakeup: '21:00' }],
  } });
  await tick();
  const fields = env.elements.overrides.children[0].overrideFields;
  assert.equal(fields.description.textContent, 'Bedtime 7 Dec 2026 → wake-up 8 Dec 2026 (following local day).');
  await env.send();
  assert.equal(events(env).at(-1), 'save_success');
  const saved = JSON.parse(env.calls[1].options.body).schedule;
  assert.equal(saved.weekdays[0], '22:00');
  assert.equal(saved.wakeups[0], '22:00');
  assert.deepEqual(saved.overrides, [{ date: '2026-12-07', mode: 'custom', time: '21:00', wakeup: '21:00' }]);
});

test('legacy schedules without weekly wake-ups do not infer missing override wake-ups', async () => {
  const env = setup({ schedule: {
    timezone: 'UTC', weekdays: ['22:00', null, null, null, null, null, null],
    overrides: [{ date: '2026-12-07', time: '23:00' }],
  } });
  await tick();
  assert.equal(env.elements.weekdays.children[0].children[2].value, '');
  assert.equal(env.elements.overrides.children[0].overrideFields.wakeup.value, '');
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.match(env.elements.status.textContent, /missing its wake-up/);
});

test('legacy partial overrides can be deliberately disabled or removed', async () => {
  const env = setup({ schedule: {
    timezone: 'UTC', weekdays: Array(7).fill(null), wakeups: Array(7).fill(null),
    overrides: [{ date: '2026-12-09', time: '23:00' }, { date: '2026-12-10', wakeup: '07:00' }],
  } });
  await tick();
  const [first, second] = env.elements.overrides.children;
  first.overrideFields.disabled.checked = true;
  first.overrideFields.disabled.listeners.change();
  assert.equal(first.overrideFields.legacyWarning.hidden, true);
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.match(env.elements.status.textContent, /missing its bedtime/);
  second.children.at(-1).listeners.click();
  await env.send();
  assert.deepEqual(JSON.parse(env.calls[1].options.body).schedule.overrides,
    [{ date: '2026-12-09', mode: 'disabled', time: null, wakeup: null }]);
  first.overrideFields.disabled.checked = false;
  first.overrideFields.disabled.listeners.change();
  assert.equal(first.overrideFields.time.value, '23:00');
  assert.equal(first.overrideFields.legacyWarning.hidden, false);
  await env.send();
  assert.equal(env.calls.length, 2);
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
  assert.equal(timer.ms, 25000);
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
