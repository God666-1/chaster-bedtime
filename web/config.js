'use strict';
const status = document.querySelector('#status');
const form = document.querySelector('#schedule');
const days = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
const dayInputs = days.map(day => {
  const label = document.createElement('label');
  label.textContent = `${day} `;
  const input = document.createElement('input');
  input.type = 'time';
  const wakeup = document.createElement('input');
  wakeup.type = 'time';
  wakeup.setAttribute('aria-label', `${day} wake-up`);
  label.append(input, document.createTextNode(' Wake-up '), wakeup);
  document.querySelector('#weekdays').append(label, document.createElement('br'));
  return { input, wakeup };
});
const overrides = document.querySelector('#overrides');
const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
function formatDate(date) {
  return `${date.getUTCDate()} ${months[date.getUTCMonth()]} ${date.getUTCFullYear()}`;
}
function updateOverride(row) {
  const { date, time, wakeup, disabled, description, legacyWarning, legacyMissing } = row.overrideFields;
  time.disabled = wakeup.disabled = disabled.checked;
  legacyWarning.hidden = disabled.checked || !legacyMissing || !!(legacyMissing === 'wakeup' ? wakeup.value : time.value);
  const start = new Date(`${date.value}T00:00:00Z`);
  if (!date.value || Number.isNaN(start.getTime()) || start.toISOString().slice(0, 10) !== date.value) {
    description.textContent = 'Choose the local date on which this night begins.';
    return;
  }
  // Use UTC for calendar arithmetic so the selected time zone and DST cannot shift the dates.
  const end = new Date(start.getTime());
  end.setUTCDate(end.getUTCDate() + 1);
  description.textContent = `Bedtime ${formatDate(start)} → wake-up ${formatDate(end)} (following local day${disabled.checked ? '; disabled' : ''}).`;
}
function addOverride(entry = {}) {
  if (overrides.children.length >= 50) return;
  const row = document.createElement('div');
  row.className = 'override';
  const dateLabel = document.createElement('label');
  dateLabel.textContent = 'Night begins (local date) ';
  const date = document.createElement('input');
  date.type = 'date'; date.required = true; date.value = entry.date || '';
  dateLabel.append(date);
  const description = document.createElement('p');
  description.className = 'override-dates';
  description.setAttribute('aria-live', 'polite');
  const timeLabel = document.createElement('label');
  timeLabel.textContent = 'Bedtime (blank = weekly default) ';
  const time = document.createElement('input');
  time.type = 'time'; time.value = entry.time || '';
  timeLabel.append(time);
  const wakeupLabel = document.createElement('label');
  wakeupLabel.textContent = 'Wake-up (following day; blank = weekly default) ';
  const wakeup = document.createElement('input');
  wakeup.type = 'time'; wakeup.value = entry.wakeup || '';
  wakeupLabel.append(wakeup);
  const disabledLabel = document.createElement('label');
  const disabled = document.createElement('input');
  disabled.type = 'checkbox';
  disabled.checked = entry.mode === 'disabled' || (entry.mode == null && !entry.time && !entry.wakeup && !!entry.date);
  disabledLabel.append(disabled, document.createTextNode(' Disable this entire night'));
  const legacyMissing = entry.mode == null && entry.time && !entry.wakeup ? 'wakeup'
    : entry.mode == null && entry.wakeup && !entry.time ? 'bedtime' : null;
  const legacyWarning = document.createElement('p');
  legacyWarning.className = 'override-warning';
  legacyWarning.textContent = `This older override is missing its ${legacyMissing === 'wakeup' ? 'wake-up' : 'bedtime'}. Enter it before saving, or disable or remove this override. It will not automatically use the weekly default.`;
  const remove = document.createElement('button');
  remove.type = 'button'; remove.textContent = 'Remove override';
  remove.addEventListener('click', () => row.remove());
  row.overrideFields = { date, time, wakeup, disabled, description, legacyWarning, legacyMissing };
  for (const input of [date, time, wakeup]) input.addEventListener('input', () => updateOverride(row));
  disabled.addEventListener('change', () => updateOverride(row));
  row.append(dateLabel, description, timeLabel, wakeupLabel, disabledLabel, legacyWarning, remove);
  overrides.append(row);
  updateOverride(row);
}
document.querySelector('#add').addEventListener('click', () => addOverride());
document.querySelector('#generate-secret').addEventListener('click', () => {
  const bytes = new Uint8Array(32);
  crypto.getRandomValues(bytes);
  document.querySelector('#secret').value = Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
});
form.addEventListener('submit', e => e.preventDefault());
let token, parentOrigin, ready = false, saving = false, saveUncertain = false;
function send(event, payload) {
  try {
    window.parent.postMessage(JSON.stringify({ type: 'partner_configuration', event, ...(payload ? { payload } : {}) }), parentOrigin);
    return true;
  } catch {
    return false;
  }
}
function finishSave(event, text) {
  status.textContent = text;
  if (!send(event)) status.textContent += ' Could not notify Chaster; reopen this page to check the schedule.';
}
const dryField = name => document.querySelector(`#dry-${name}`);
function loadDryRun(allowed, policy) {
  const section = document.querySelector('#dry-run');
  if (!section || !allowed) return;
  section.hidden = false;
  section.disabled = false;
  if (!policy) return;
  dryField('enabled').checked = policy.enabled;
  dryField('entities').value = policy.entities.join(', ');
  dryField('grace').value = policy.graceMinutes;
  dryField('once').checked = !!policy.once;
  dryField('repeat').checked = !!policy.repeat;
  if (policy.once) dryField('once-minutes').value = policy.once.minutes;
  if (policy.repeat) {
    dryField('interval').value = policy.repeat.intervalMinutes;
    dryField('repeat-minutes').value = policy.repeat.action.minutes;
  }
}
function readDryRun() {
  const section = document.querySelector('#dry-run');
  if (!section || section.hidden) return undefined;
  const action = name => ({ type: 'addTime', minutes: Number(dryField(`${name}-minutes`).value) });
  return {
    enabled: dryField('enabled').checked,
    entities: dryField('entities').value.split(',').map(name => name.trim()).filter(Boolean),
    graceMinutes: Number(dryField('grace').value),
    once: dryField('once').checked ? action('once') : null,
    repeat: dryField('repeat').checked ? { intervalMinutes: Number(dryField('interval').value), action: action('repeat') } : null,
  };
}
async function saveSchedule(schedule, secret, punishmentDryRun) {
  const controller = new AbortController();
  let timer;
  try {
    // The server can make four upstream requests, each with a five-second timeout.
    return await Promise.race([
      fetch('/api/configuration/save', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ configurationToken: token, schedule, punishmentDryRun, ...(secret ? { secret } : {}) }), signal: controller.signal }),
      new Promise((_, reject) => {
        timer = setTimeout(() => {
          controller.abort();
          reject(new Error('timeout'));
        }, 25000);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}
async function init() {
  try {
    const referrer = new URL(document.referrer);
    if (window.parent === window || referrer.protocol !== 'https:' || !(referrer.hostname === 'chaster.app' || referrer.hostname.endsWith('.chaster.app'))) throw new Error();
    parentOrigin = referrer.origin;
    ({ partnerConfigurationToken: token } = JSON.parse(decodeURIComponent(location.hash.slice(1))));
    if (typeof token !== 'string' || !token) throw new Error();
    history.replaceState(null, '', location.pathname);
    const response = await fetch('/api/configuration/load', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ configurationToken: token }) });
    if (!response.ok) {
      status.textContent = `Unable to load configuration (HTTP ${response.status}). Reopen this page from Chaster and try again.`;
      return;
    }
    const { schedule, secret, canManageSecret, canManageDryRun, punishmentDryRun } = await response.json();
    loadDryRun(canManageDryRun, punishmentDryRun);
    document.querySelector('#secret-section').hidden = !canManageSecret;
    document.querySelector('#secret-unavailable').hidden = !!canManageSecret;
    document.querySelector('#secret').value = secret || '';
    if (schedule) {
      document.querySelector('#timezone').value = schedule.timezone;
      dayInputs.forEach(({ input, wakeup }, i) => { input.value = schedule.weekdays[i] || ''; wakeup.value = schedule.wakeups?.[i] || ''; });
      schedule.overrides.forEach(addOverride);
    } else {
      try {
        document.querySelector('#timezone').value = Intl.DateTimeFormat().resolvedOptions().timeZone || '';
      } catch {
        // Leave the field empty if the browser cannot suggest a time zone.
      }
    }
    form.hidden = false; ready = true; status.textContent = '';
    if (!send('capabilities', { features: { save: true } })) {
      status.textContent = 'Could not notify Chaster that the page is ready. Reopen this page and try again.';
    }
  } catch {
    status.textContent = 'Unable to load configuration. Reopen this page from Chaster and try again.';
  }
}
window.addEventListener('message', async e => {
  if (!ready || e.source !== window.parent || e.origin !== parentOrigin || typeof e.data !== 'string') return;
  let message;
  try { message = JSON.parse(e.data); } catch { return; }
  if (!message || message.type !== 'chaster' || message.event !== 'partner_configuration_save' || saving) return;
  saving = true;
  try {
    if (saveUncertain) {
      finishSave('save_failed', 'The previous save may have succeeded. Reopen this page to check the saved schedule before trying again.');
      return;
    }
    if (!send('save_loading')) {
      finishSave('save_failed', 'Could not notify Chaster that saving started. Reopen this page and try again.');
      return;
    }
    status.textContent = 'Saving…';
    for (const row of overrides.children) {
      updateOverride(row);
      const { time, wakeup, disabled, legacyMissing } = row.overrideFields;
      if (!disabled.checked && legacyMissing && !(legacyMissing === 'wakeup' ? wakeup.value : time.value)) {
        finishSave('save_failed', `An older override is missing its ${legacyMissing === 'wakeup' ? 'wake-up' : 'bedtime'}. Enter it, or disable or remove the override before saving.`);
        (legacyMissing === 'wakeup' ? wakeup : time).focus();
        return;
      }
    }
    if (!form.reportValidity()) {
      finishSave('save_failed', 'Check the required fields and try again.');
      return;
    }
    const schedule = {
      timezone: document.querySelector('#timezone').value.trim(),
      weekdays: dayInputs.map(({ input }) => input.value || null),
      wakeups: dayInputs.map(({ wakeup }) => wakeup.value || null),
      overrides: Array.from(overrides.children, row => {
        const { date, time, wakeup, disabled } = row.overrideFields;
        return { date: date.value, mode: disabled.checked ? 'disabled' : 'custom', time: disabled.checked ? null : time.value || null, wakeup: disabled.checked ? null : wakeup.value || null };
      }),
    };
    const dryRun = readDryRun();
    if (dryRun?.enabled && (!dryRun.entities.length || (!dryRun.once && !dryRun.repeat))) {
      finishSave('save_failed', 'Dry run needs at least one light and one cadence.');
      return;
    }
    const response = await saveSchedule(schedule, document.querySelector('#secret').value, dryRun);
    if (response.ok) {
      finishSave('save_success', 'Saved.');
    } else if (response.status === 400 || response.status === 413 || response.status === 422) {
      finishSave('save_failed', 'The schedule was rejected. Check the time zone, dates and times, then try again.');
    } else {
      saveUncertain = true;
      finishSave('save_failed', 'Could not confirm the save. It may have succeeded; reopen this page to check the saved schedule before trying again.');
    }
  } catch {
    saveUncertain = true;
    finishSave('save_failed', 'The save could not be confirmed (connection error or timeout). It may have succeeded; reopen this page to check the saved schedule before trying again.');
  } finally { saving = false; }
});
init();
