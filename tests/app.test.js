const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');

const script = readFileSync(require.resolve('../web/app.js'), 'utf8');

async function render(body, status = 200) {
  const elements = new Map();
  const element = () => ({ hidden: true, replaceChildren(...items) { this.items = items; } });
  await runInNewContext(script, {
    document: {
      querySelector(id) {
        if (!elements.has(id)) elements.set(id, element());
        return elements.get(id);
      },
      createElement: element,
    },
    window: { location: { origin: 'https://bedtime.example.com', hash: `#${encodeURIComponent('{"mainToken":"test"}')}` } },
    fetch: async () => ({ status, ok: status === 200, json: async () => body }),
    URL,
  });
  return (id) => elements.get(id);
}

const schedule = {
  timezone: 'Pacific/Auckland',
  weekdays: [null, null, null, '22:00', null, null, null],
  wakeups: [null, null, null, '07:30', null, null, null],
  overrides: [
    { date: '2027-01-07', mode: 'disabled', time: null },
    { date: '2026-12-31', mode: 'custom', time: '23:30' },
    { date: '2026-12-24', time: '21:00' },
  ],
};

for (const role of ['wearer', 'keyholder']) {
  test(`${role} sees weekly times, overrides and effective next-year wake date`, async () => {
    const today = { date: '2026-12-31', timezone: schedule.timezone, time: '23:30', instant: '2026-12-31T10:30:00Z' };
    const get = await render({ role, schedule, today });
    assert.match(get('#session-status').textContent, new RegExp(`verified · ${role}`));
    assert.equal(get('#schedule-overview').hidden, false);
    assert.match(get('#schedule-timezone').textContent, /Pacific\/Auckland/);
    assert.match(get('#schedule-tonight').textContent, /date override.*Bedtime 2026-12-31 23:30 · Wake-up 2027-01-01 07:30/);
    assert.equal(get('#schedule-weekly').items.length, 7);
    assert.equal(get('#schedule-weekly').items[3].textContent, 'Thursday: Bedtime 22:00 · Wake-up 07:30');
    const overrides = get('#schedule-overrides').items;
    assert.equal(overrides[0].textContent, '2026-12-24 (legacy): Bedtime 21:00 · Wake-up not set');
    assert.equal(overrides[1].textContent, '2026-12-31 (custom; wake-up inherited from weekly schedule): Bedtime 23:30 · Wake-up 07:30');
    assert.equal(overrides[2].textContent, '2027-01-07 (disabled): Disabled');
    assert.equal(get('#schedule-incomplete').hidden, false);
  });
}

test('a disabled override disables both endpoints for tonight', async () => {
  const get = await render({ role: 'wearer', schedule, today: { date: '2027-01-07', timezone: schedule.timezone, time: null } });
  assert.equal(get('#schedule-tonight').textContent, '2027-01-07 (date override): Disabled');
});

test('legacy missing wakeups stay unset and are identified as incomplete', async () => {
  const legacy = { timezone: 'UTC', weekdays: ['22:00', null, null, null, null, null, null], overrides: [] };
  const get = await render({ role: 'wearer', schedule: legacy, today: { date: '2026-12-28', timezone: 'UTC', time: '22:00' } });
  assert.match(get('#schedule-tonight').textContent, /Bedtime 2026-12-28 22:00 · Wake-up not set/);
  assert.equal(get('#schedule-incomplete').hidden, false);
});

test('unverified and unconfigured sessions do not render the overview', async () => {
  const unauthorized = await render({ role: 'wearer', schedule }, 401);
  const unconfigured = await render({ role: 'keyholder' });
  assert.equal(unauthorized('#schedule-overview'), undefined);
  assert.equal(unconfigured('#schedule-overview'), undefined);
  assert.equal(unconfigured('#home-assistant-setup').hidden, true);
  assert.equal(unconfigured('#ha-light-activity').hidden, true);
});

for (const role of ['wearer', 'keyholder']) {
  test(`${role} sees Home Assistant setup and pre-filled blueprint import link`, async () => {
    const lockId = 'lock_123';
    const secret = 'a'.repeat(64);
    const get = await render({ role, homeAssistant: { lockId, secret, lastLightChangeAt: '2026-12-10T01:15:00+00:00' } });
    assert.equal(get('#ha-light-activity').hidden, false);
    assert.match(get('#ha-light-activity').textContent, /Detected light state change in the last 24 hours: Yes/);
    assert.equal(get('#home-assistant-setup').hidden, false);
    assert.match(get('#ha-rest-command').textContent, /https:\/\/bedtime\.example\.com\/api\/lights/);
    assert.match(get('#ha-rest-command').textContent, /rest_command:/);
    assert.equal(get('#ha-lock-id').textContent, `Lock ID: ${lockId}`);
    assert.equal(get('#ha-blueprint-ready').hidden, false);
    assert.equal(get('#ha-secret-missing').hidden, true);
    const expectedBlueprint = `https://bedtime.example.com/blueprint.yaml?lock_id=${lockId}&secret=${secret}`;
    assert.equal(get('#ha-blueprint-url').textContent, expectedBlueprint);
    assert.equal(
      get('#ha-blueprint-import').href,
      `https://my.home-assistant.io/redirect/blueprint_import/?blueprint_url=${encodeURIComponent(expectedBlueprint)}`,
    );
    const html = readFileSync(require.resolve('../web/index.html'), 'utf8');
    const anchor = html.match(/<a\b[^>]*\bid="ha-blueprint-import"[^>]*>/)?.[0];
    assert.match(anchor, /target="_blank"/);
    assert.match(anchor, /rel="noopener noreferrer"/);
  });
}

test('overview asks user to generate a secret first when none is configured yet', async () => {
  const get = await render({ role: 'wearer', homeAssistant: { lockId: 'lock_123' } });
  assert.equal(get('#ha-light-activity').hidden, false);
  assert.match(get('#ha-light-activity').textContent, /Detected light state change in the last 24 hours: None yet/);
  assert.equal(get('#home-assistant-setup').hidden, false);
  assert.equal(get('#ha-blueprint-ready').hidden, true);
  assert.equal(get('#ha-secret-missing').hidden, false);
});
