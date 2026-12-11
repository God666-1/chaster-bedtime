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

function setup({ schedule = null, secret = null, canManageSecret = false, canManagePunishments = false, punishmentPolicy = null, zone = 'Europe/Berlin', referrer = 'https://chaster.app/config', post, load, save } = {}) {
  const elements = {};
  function element() {
    let value = '';
    return {
      children: [], textContent: '', hidden: false, listeners: {}, attributes: {},
      get value() { return value; },
      set value(next) { value = String(next); },
      append(...children) { for (const child of children) { child.parent = this; this.children.push(child); } },
      setAttribute(name, value) { this.attributes[name] = value; },
      addEventListener(type, callback) { this.listeners[type] = callback; },
      reportValidity() { return this.valid !== false; },
      focus() { this.focused = true; },
      remove() { if (this.parent) this.parent.children.splice(this.parent.children.indexOf(this), 1); },
    };
  }
  for (const id of [
    'status', 'schedule', 'weekdays', 'overrides', 'add', 'timezone',
    'secret-section', 'secret-unavailable', 'secret', 'generate-secret',
    'punishments', 'punishment-enabled', 'punishment-settings',
    'punishment-grace', 'punishment-max-time-punishments', 'punishment-interval', 'punishment-wakeup-window',
    ...['once', 'repeat', 'wakeup'].flatMap(cadence => ['', '-settings'].map(suffix => `punishment-${cadence}${suffix}`)),
  ]) {
    const tag = html.match(new RegExp(`<([\\w-]+)\\b[^>]*\\bid="${id}"[^>]*>`));
    assert.ok(tag, `Missing #${id} in config.html`);
    const node = elements[id] = element();
    for (const attr of ['hidden', 'disabled', 'checked']) node[attr] = new RegExp(`\\s${attr}(?=\\s|>)`).test(tag[0]);
    node.readOnly = /\breadonly\b/.test(tag[0]);
    const valueTag = tag[1] === 'select' ? html.slice(tag.index + tag[0].length).match(/^\s*<option\b[^>]*>/)?.[0] : tag[0];
    node.value = node.defaultValue = valueTag?.match(/\bvalue="([^"]*)"/)?.[1] ?? '';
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
      if (url.endsWith('/load')) return load ? load(options) : Promise.resolve(response(200, { schedule, secret, canManageSecret, canManagePunishments, punishmentPolicy }));
      return save ? save(options) : Promise.resolve(response(204));
    },
  };
  vm.runInNewContext(script, context, { filename: 'config.js' });
  const send = (changes = {}) => listener({ source: parent, origin: 'https://chaster.app', data: JSON.stringify({ type: 'chaster', event: 'partner_configuration_save' }), ...changes });
  return { elements, messages, calls, timers, parent, send };
}

const events = env => env.messages.map(item => item.message.event);
const weeklyInput = (env, day, label) => env.elements.weekdays.children[day].children.find(child => child.textContent === label).children[0];
const actionControls = (env, cadence) => env.elements[`punishment-${cadence}-settings`].children.slice(-3);
const punishmentInput = (env, name) => {
  const match = /^(once|repeat|wakeup)-(action|amount|minutes)$/.exec(name);
  if (!match) return env.elements[`punishment-${name}`];
  const [, rows] = actionControls(env, match[1]);
  return rows.children[0].actionFields[match[2] === 'action' ? 'select' : match[2]];
};
function changePunishment(env, name, property, value) {
  const input = punishmentInput(env, name);
  input[property] = value;
  input.listeners.change();
}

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

test('a previously enabled legacy policy is ignored and does not become live on save', async () => {
  const punishmentDryRun = {
    enabled: true, entities: ['light.bedroom'], graceMinutes: 3,
    once: { type: 'addTime', minutes: 20 }, repeat: null,
  };
  const env = setup({ load: async () => response(200, { schedule: null, canManagePunishments: true, punishmentDryRun }) });
  await tick();
  assert.equal(env.elements.punishments.hidden, false);
  assert.equal(punishmentInput(env, 'enabled').checked, false);
  assert.equal(punishmentInput(env, 'settings').hidden, true);
  assert.equal(punishmentInput(env, 'settings').disabled, true);
  assert.equal(punishmentInput(env, 'once').checked, false);
  await env.send();
  const body = JSON.parse(env.calls[1].options.body);
  assert.equal('punishmentDryRun' in body, false);
  assert.deepEqual(body.punishmentPolicy, { enabled: false, entities: [], graceMinutes: 5, maxTimePunishments: 5, once: null, repeat: null });
  assert.equal(events(env).at(-1), 'save_success');
});

test('punishment settings stay hidden and are omitted without permission', async () => {
  const env = setup({ load: async () => response(200, { schedule: null, canManageDryRun: true }) });
  await tick();
  assert.equal(env.elements.punishments.hidden, true);
  assert.equal(env.elements.punishments.disabled, true);
  await env.send();
  assert.equal('punishmentPolicy' in JSON.parse(env.calls[1].options.body), false);
});

test('explicitly enabling real actions requires at least one cadence and removes entity selection and warning text', async () => {
  const env = setup({ canManagePunishments: true });
  await tick();
  const enabledTag = html.match(/<input\b[^>]*\bid="punishment-enabled"[^>]*>/)?.[0];
  assert.match(enabledTag, /type="checkbox"/);
  assert.doesNotMatch(html, /punishment-entities/);
  assert.doesNotMatch(html, /punishment-warning/);
  assert.doesNotMatch(html, /Lock changes are never reversed automatically/);
  assert.doesNotMatch(html, /Every listed light must send fresh state/);
  changePunishment(env, 'enabled', 'checked', true);
  assert.equal(punishmentInput(env, 'settings').hidden, false);
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.match(env.elements.status.textContent, /at least one punishment rule/);
  assert.equal(punishmentInput(env, 'once').focused, true);
  changePunishment(env, 'once', 'checked', true);
  assert.equal(punishmentInput(env, 'once-minutes').disabled, false);
  changePunishment(env, 'once-action', 'value', 'freeze');
  assert.equal(punishmentInput(env, 'once-amount').hidden, true);
  assert.equal(punishmentInput(env, 'once-minutes').disabled, true);
  assert.equal(punishmentInput(env, 'interval').disabled, true);
  await env.send();
  assert.deepEqual(JSON.parse(env.calls[1].options.body).punishmentPolicy, {
    enabled: true, entities: [], graceMinutes: 5, maxTimePunishments: 5,
    once: { type: 'freeze' }, repeat: null,
  });
  assert.equal(events(env).at(-1), 'save_success');
});

test('each punishment action round-trips independently for both cadences', async () => {
  const actions = [{ type: 'addTime', minutes: 90 }, { type: 'freeze' }, { type: 'hideTimer' }];
  for (const [index, once] of actions.entries()) {
    const repeat = actions[(index + 1) % actions.length];
    const punishmentPolicy = {
      enabled: true, entities: [], graceMinutes: 0, maxTimePunishments: 7,
      once, repeat: { intervalMinutes: 5, action: repeat },
    };
    const env = setup({ canManagePunishments: true, punishmentPolicy });
    await tick();
    assert.equal(punishmentInput(env, 'enabled').checked, true);
    assert.equal(punishmentInput(env, 'max-time-punishments').value, '7');
    assert.equal(punishmentInput(env, 'interval').value, '5');
    assert.equal(punishmentInput(env, 'interval').disabled, false);
    for (const [cadence, action] of [['once', once], ['repeat', repeat]]) {
      assert.equal(punishmentInput(env, cadence).checked, true);
      assert.equal(punishmentInput(env, `${cadence}-action`).value, action.type);
      assert.equal(punishmentInput(env, `${cadence}-settings`).hidden, false);
      assert.equal(punishmentInput(env, `${cadence}-amount`).hidden, action.type !== 'addTime');
      assert.equal(punishmentInput(env, `${cadence}-minutes`).disabled, action.type !== 'addTime');
    }
    await env.send();
    assert.deepEqual(JSON.parse(env.calls[1].options.body).punishmentPolicy, punishmentPolicy);
    assert.equal(events(env).at(-1), 'save_success');
  }
});

test('turning actions off saves the disabled policy without saving unvalidated edits', async () => {
  const punishmentPolicy = {
    enabled: true, entities: [], graceMinutes: 3,
    once: null, repeat: { intervalMinutes: 15, action: { type: 'hideTimer' } },
  };
  const env = setup({ canManagePunishments: true, punishmentPolicy });
  await tick();
  punishmentInput(env, 'interval').value = '';
  changePunishment(env, 'enabled', 'checked', false);
  assert.equal(punishmentInput(env, 'settings').hidden, true);
  assert.equal(punishmentInput(env, 'interval').disabled, true);
  await env.send();
  const saved = JSON.parse(env.calls[1].options.body).punishmentPolicy;
  assert.deepEqual(saved, { ...punishmentPolicy, enabled: false, maxTimePunishments: 5 });
  const reopened = setup({ canManagePunishments: true, punishmentPolicy: saved });
  await tick();
  assert.equal(punishmentInput(reopened, 'enabled').checked, false);
  assert.equal(punishmentInput(reopened, 'settings').hidden, true);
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
  const bedtime = weeklyInput(env, 0, 'Bedtime');
  const wakeup = weeklyInput(env, 0, 'Wake-up');
  const [first, second] = env.elements.overrides.children;
  assert.equal(bedtime.value, '22:00');
  assert.equal(bedtime.attributes['aria-label'], 'Monday bedtime');
  assert.equal(wakeup.value, '07:00');
  assert.equal(wakeup.attributes['aria-label'], 'Monday wake-up');
  assert.equal(first.overrideFields.wakeup.value, '08:00');
  assert.equal(second.overrideFields.disabled.checked, true);
  second.children.at(-1).listeners.click();
  env.elements.add.listeners.click();
  const added = env.elements.overrides.children[1].overrideFields;
  added.date.value = '2026-12-11';
  added.time.value = '21:30';
  wakeup.value = '';
  await env.send();
  assert.equal(events(env).at(-1), 'save_failed');
  assert.match(env.elements.status.textContent, /schedule was rejected/);
  const rejected = JSON.parse(env.calls[1].options.body);
  assert.equal(rejected.schedule.wakeups[0], null);
  assert.deepEqual(rejected.schedule.overrides[1], { date: '2026-12-11', mode: 'custom', time: '21:30', wakeup: null });
  wakeup.value = '06:30';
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
  assert.match(fields.wakeup.parent.textContent, /Wake-up \(following day/);
  assert.equal(fields.date.focused, true);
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
  assert.equal(weeklyInput(env, 0, 'Wake-up').value, '');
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

test('custom logs load and save independently, preserve text, and enforce row and field limits', async () => {
  const log = { title: ' title & text ', description: 'description & "text" ' };
  const action = { type: 'customLogs', logs: [log] };
  const env = setup({ canManagePunishments: true, punishmentPolicy: {
    enabled: true, entities: ['light.bedroom'], graceMinutes: 5,
    once: action, repeat: { intervalMinutes: 15, action },
  } });
  await tick();
  const [, actions] = actionControls(env, 'once');
  const { editor } = actions.children[0].actionFields.logs;
  const [, , rows, add] = editor.children;
  const original = rows.children[0].logFields;
  assert.equal(original.title.value, log.title);
  assert.equal(original.remove.disabled, true);
  for (let i = 0; i < 5; i++) add.listeners.click();
  assert.equal(rows.children.length, 5);
  assert.equal(add.disabled, true);
  while (rows.children.length > 2) rows.children.at(-1).logFields.remove.listeners.click();
  const extra = rows.children[1].logFields;
  extra.title.value = '  ';
  extra.description.value = 'description';
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.equal(extra.title.focused, true);
  extra.title.value = 't'.repeat(81);
  await env.send();
  assert.equal(env.calls.length, 1);
  extra.title.value = 't'.repeat(80);
  extra.description.value = 'd'.repeat(201);
  await env.send();
  assert.equal(env.calls.length, 1);
  extra.description.value = 'd'.repeat(200);
  changePunishment(env, 'once-action', 'value', 'freeze');
  assert.equal(editor.disabled, true);
  changePunishment(env, 'once-action', 'value', 'customLogs');
  await env.send();
  const policy = JSON.parse(env.calls[1].options.body).punishmentPolicy;
  assert.deepEqual(policy.once, { type: 'customLogs', logs: [log, { title: extra.title.value, description: extra.description.value }] });
  assert.deepEqual(policy.repeat.action, action);
});

test('action combinations round-trip in order, prevent duplicates, and enforce shared log limits', async () => {
  const log = (title) => ({ title, description: 'Description' });
  const sequence = { type: 'sequence', actions: [
    { type: 'customLogs', logs: [log('first'), log('second')] },
    { type: 'freeze' },
    { type: 'customLogs', logs: [log('third'), log('fourth'), log('fifth')] },
  ] };
  const policy = { enabled: true, entities: [], graceMinutes: 5, maxTimePunishments: 5,
    once: sequence, repeat: { intervalMinutes: 15, action: { type: 'sequence', actions: [{ type: 'hideTimer' }] } } };
  const env = setup({ canManagePunishments: true, punishmentPolicy: policy });
  await tick();
  const [, actions, add] = actionControls(env, 'once');
  assert.equal(add.disabled, true);
  const first = actions.children[0].actionFields;
  const third = actions.children[2].actionFields;
  assert.equal(first.logs.editor.children[3].disabled, true);
  assert.equal(third.logs.editor.children[3].disabled, true);
  const freezeOption = third.select.children.find(option => option.value === 'freeze');
  assert.equal(freezeOption.disabled, true);
  await env.send();
  assert.deepEqual(JSON.parse(env.calls[1].options.body).punishmentPolicy, policy);
  third.remove.listeners.click();
  assert.equal(add.disabled, false);
  assert.equal(first.logs.editor.children[3].disabled, false);
  add.listeners.click();
  assert.equal(actions.children.length, 3);
  assert.equal(add.disabled, true);
  assert.equal(actions.children[2].actionFields.select.value, 'addTime');
  assert.equal(actions.children[2].actionFields.select.focused, true);
  await env.send();
  assert.deepEqual(JSON.parse(env.calls[2].options.body).punishmentPolicy.once.actions.map(action => action.type), ['customLogs', 'freeze', 'addTime']);
  actions.children[2].actionFields.remove.listeners.click();
  actions.children[1].actionFields.remove.listeners.click();
  assert.equal(actions.children[0].actionFields.remove.hidden, true);
  await env.send();
  assert.deepEqual(JSON.parse(env.calls[3].options.body).punishmentPolicy.once, sequence.actions[0]);
});

test('custom log validation rejects unsafe placeholders, controls and overlong UTF-16 text', async () => {
  const env = setup({ canManagePunishments: true, punishmentPolicy: {
    enabled: true, entities: ['light.bedroom'], graceMinutes: 5,
    once: { type: 'customLogs', logs: [{ title: 'ok', description: 'ok' }] }, repeat: null,
  } });
  await tick();
  const [, actions] = actionControls(env, 'once');
  const { title, description } = actions.children[0].actionFields.logs.editor.children[2].children[0].logFields;
  for (const value of ['%USER%', 'a\nb', '[link](https://example.com)', '<tag>', '😀'.repeat(41)]) {
    title.value = value;
    await env.send();
    assert.equal(env.calls.length, 1);
  }
  title.value = '😀'.repeat(40);
  description.value = '\u007f';
  await env.send();
  assert.equal(env.calls.length, 1);
  description.value = 'valid';
  await env.send();
  assert.equal(env.calls.length, 2);
});

test('wake-up check enforces window greater than grace and round-trips independently', async () => {
  const env = setup({ canManagePunishments: true });
  await tick();
  changePunishment(env, 'enabled', 'checked', true);
  changePunishment(env, 'wakeup', 'checked', true);
  assert.equal(punishmentInput(env, 'wakeup-settings').hidden, false);
  assert.equal(punishmentInput(env, 'wakeup-window').disabled, false);
  punishmentInput(env, 'grace').value = '10';
  punishmentInput(env, 'wakeup-window').value = '10';
  await env.send();
  assert.equal(env.calls.length, 1);
  assert.match(env.elements.status.textContent, /greater than the grace period/);
  assert.equal(punishmentInput(env, 'wakeup-window').focused, true);

  punishmentInput(env, 'wakeup-window').value = '30';
  changePunishment(env, 'wakeup-action', 'value', 'freeze');
  await env.send();
  assert.equal(env.calls.length, 2);
  const saved = JSON.parse(env.calls[1].options.body).punishmentPolicy;
  assert.deepEqual(saved, {
    enabled: true, entities: [], graceMinutes: 10, maxTimePunishments: 5, once: null, repeat: null,
    wakeup: { windowMinutes: 30, action: { type: 'freeze' } },
  });

  const legacyEnv = setup({ canManagePunishments: true, punishmentPolicy: {
    enabled: true, entities: [], graceMinutes: 5, maxAddedMinutesPerNight: 60, once: { type: 'freeze' }, repeat: null,
  } });
  await tick();
  assert.equal(punishmentInput(legacyEnv, 'max-time-punishments').value, '5');
  await legacyEnv.send();
  const migrated = JSON.parse(legacyEnv.calls[1].options.body).punishmentPolicy;
  assert.equal(migrated.maxTimePunishments, 5);
  assert.equal('maxAddedMinutesPerNight' in migrated, false);

  const reopened = setup({ canManagePunishments: true, punishmentPolicy: saved });
  await tick();
  assert.equal(punishmentInput(reopened, 'wakeup').checked, true);
  assert.equal(punishmentInput(reopened, 'wakeup-window').value, '30');
  assert.equal(punishmentInput(reopened, 'wakeup-action').value, 'freeze');
});

test('form submission does not navigate away', async () => {
  const env = setup();
  await tick();
  let prevented = false;
  env.elements.schedule.listeners.submit({ preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
});
