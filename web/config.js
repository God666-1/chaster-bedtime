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
function addOverride(entry = {}) {
  if (overrides.children.length >= 50) return;
  const row = document.createElement('div');
  const date = document.createElement('input');
  date.type = 'date'; date.required = true; date.value = entry.date || '';
  date.setAttribute('aria-label', 'Override date');
  const time = document.createElement('input');
  time.type = 'time'; time.value = entry.time || '';
  time.setAttribute('aria-label', 'Override time (empty means disabled)');
  const wakeup = document.createElement('input');
  wakeup.type = 'time'; wakeup.value = entry.wakeup || '';
  wakeup.setAttribute('aria-label', 'Override wake-up');
  const remove = document.createElement('button');
  remove.type = 'button'; remove.textContent = 'Remove';
  remove.addEventListener('click', () => row.remove());
  row.append(date, time, wakeup, remove); overrides.append(row);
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
async function saveSchedule(schedule, secret) {
  const controller = new AbortController();
  let timer;
  try {
    // The server can make four upstream requests, each with a five-second timeout.
    return await Promise.race([
      fetch('/api/configuration/save', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ configurationToken: token, schedule, ...(secret ? { secret } : {}) }), signal: controller.signal }),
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
    const { schedule, secret, canManageSecret } = await response.json();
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
    if (!form.reportValidity()) {
      finishSave('save_failed', 'Check the required fields and try again.');
      return;
    }
    const schedule = {
      timezone: document.querySelector('#timezone').value.trim(),
      weekdays: dayInputs.map(({ input }) => input.value || null),
      wakeups: dayInputs.map(({ wakeup }) => wakeup.value || null),
      overrides: Array.from(overrides.children, row => ({ date: row.children[0].value, time: row.children[1].value || null, wakeup: row.children[2].value || null })),
    };
    const response = await saveSchedule(schedule, document.querySelector('#secret').value);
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
