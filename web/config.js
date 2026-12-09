'use strict';
const status = document.querySelector('#status');
const form = document.querySelector('#schedule');
const days = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
const dayInputs = days.map(day => {
  const label = document.createElement('label');
  label.textContent = `${day} `;
  const input = document.createElement('input');
  input.type = 'time';
  label.append(input);
  document.querySelector('#weekdays').append(label, document.createElement('br'));
  return input;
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
  const remove = document.createElement('button');
  remove.type = 'button'; remove.textContent = 'Remove';
  remove.addEventListener('click', () => row.remove());
  row.append(date, time, remove); overrides.append(row);
}
document.querySelector('#add').addEventListener('click', () => addOverride());
let token, parentOrigin, ready = false, saving = false;
function send(event, payload) {
  window.parent.postMessage(JSON.stringify({ type: 'partner_configuration', event, ...(payload ? { payload } : {}) }), parentOrigin);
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
    if (!response.ok) throw new Error();
    const { schedule } = await response.json();
    if (schedule) {
      document.querySelector('#timezone').value = schedule.timezone;
      dayInputs.forEach((input, i) => { input.value = schedule.weekdays[i] || ''; });
      schedule.overrides.forEach(addOverride);
    }
    form.hidden = false; ready = true; status.textContent = '';
    send('capabilities', { features: { save: true } });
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
  send('save_loading');
  try {
    if (!form.reportValidity()) throw new Error();
    const schedule = {
      timezone: document.querySelector('#timezone').value.trim(),
      weekdays: dayInputs.map(input => input.value || null),
      overrides: Array.from(overrides.children, row => ({ date: row.children[0].value, time: row.children[1].value || null })),
    };
    const response = await fetch('/api/configuration/save', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ configurationToken: token, schedule }) });
    if (!response.ok) throw new Error();
    status.textContent = 'Saved.';
    send('save_success');
  } catch {
    status.textContent = 'Could not save. Check the time zone, dates and times, then try again.';
    send('save_failed');
  } finally { saving = false; }
});
init();
