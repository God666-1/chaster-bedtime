'use strict';
const status = document.querySelector('#status');
const form = document.querySelector('#schedule');
function field(text, input) {
  const label = document.createElement('label');
  label.className = 'field';
  label.textContent = text;
  label.append(input);
  return label;
}
const days = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
const weekdays = document.querySelector('#weekdays');
const dayInputs = days.map(day => {
  const row = document.createElement('div');
  row.className = 'weekday-row';
  const dayLabel = document.createElement('span');
  dayLabel.className = 'weekday-name';
  dayLabel.textContent = day;
  const input = document.createElement('input');
  input.type = 'time';
  input.setAttribute('aria-label', `${day} bedtime`);
  const wakeup = document.createElement('input');
  wakeup.type = 'time';
  wakeup.setAttribute('aria-label', `${day} wake-up`);
  row.append(dayLabel, field('Bedtime', input), field('Wake-up', wakeup));
  weekdays.append(row);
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
  const date = document.createElement('input');
  date.type = 'date'; date.required = true; date.value = entry.date || '';
  const description = document.createElement('p');
  description.className = 'override-dates';
  description.setAttribute('aria-live', 'polite');
  const time = document.createElement('input');
  time.type = 'time'; time.value = entry.time || '';
  const wakeup = document.createElement('input');
  wakeup.type = 'time'; wakeup.value = entry.wakeup || '';
  const times = document.createElement('div');
  times.className = 'field-grid';
  times.append(field('Bedtime (blank = weekly default)', time), field('Wake-up (following day; blank = weekly default)', wakeup));
  const disabledLabel = document.createElement('label');
  disabledLabel.className = 'check-field';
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
  row.append(field('Night begins (local date)', date), description, times, disabledLabel, legacyWarning, remove);
  overrides.append(row);
  updateOverride(row);
  return date;
}
document.querySelector('#add').addEventListener('click', () => addOverride()?.focus());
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
const punishmentSection = document.querySelector('#punishments');
const punishmentField = name => document.querySelector(`#punishment-${name}`);
const cadences = ['once', 'repeat', 'wakeup'];
let savedPunishmentPolicy;
const limits = { actions: 3, logs: 5 };
const actionNames = { addTime: 'Add lock time', freeze: 'Freeze lock', hideTimer: 'Hide timer', customLogs: 'Custom history logs' };

function createLogEditor(updateActions, canAddLog) {
  const editor = document.createElement('fieldset');
  editor.className = 'custom-logs';
  editor.hidden = editor.disabled = true;
  const legend = document.createElement('legend');
  legend.textContent = 'Custom history logs';
  const guidance = document.createElement('p');
  guidance.className = 'field-help';
  guidance.textContent = 'Use single-line text without control characters or %USER%.';
  const rows = document.createElement('div');
  const add = document.createElement('button');
  add.type = 'button';
  add.textContent = 'Add log';
  editor.append(legend, guidance, rows, add);

  function updateButtons() {
    add.disabled = !canAddLog();
    Array.from(rows.children).forEach((row, i) => {
      row.logFields.legend.textContent = `Log ${i + 1}`;
      row.logFields.remove.setAttribute('aria-label', `Remove log ${i + 1}`);
      row.logFields.remove.disabled = rows.children.length <= 1;
    });
  }
  function appendLog({ title: titleValue = '', description: descriptionValue = '' } = {}) {
    const row = document.createElement('fieldset');
    const legend = document.createElement('legend');
    row.append(legend);
    const title = document.createElement('input');
    title.type = 'text';
    title.required = true;
    title.maxLength = 80;
    title.value = titleValue;
    const description = document.createElement('input');
    description.type = 'text';
    description.required = true;
    description.maxLength = 200;
    description.value = descriptionValue;
    row.append(field('Title (up to 80 characters)', title), field('Description (up to 200 characters)', description));
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.textContent = 'Remove log';
    remove.addEventListener('click', () => {
      if (rows.children.length <= 1) return;
      const index = Array.from(rows.children).indexOf(row);
      row.remove();
      updateActions();
      rows.children[Math.min(index, rows.children.length - 1)].logFields.title.focus();
    });
    row.logFields = { legend, title, description, remove };
    row.append(remove);
    rows.append(row);
    return title;
  }
  add.addEventListener('click', () => {
    if (!canAddLog()) return;
    appendLog().focus();
    updateActions();
  });
  return {
    editor,
    updateButtons,
    count: () => rows.children.length,
    load(logs = [{}]) {
      for (const log of logs) appendLog(log);
    },
    read() {
      return Array.from(rows.children, ({ logFields: { title, description } }) => ({ title: title.value, description: description.value }));
    },
    invalidField() {
      for (const { logFields: { title, description } } of rows.children) {
        for (const [input, limit] of [[title, 80], [description, 200]]) {
          if (!input.value.trim() || input.value.length > limit || /[\u0000-\u001f\u007f-\u009f[\]<>]/.test(input.value) || input.value.includes('%USER%')) return input;
        }
      }
    },
  };
}

function createActionEditor(cadence) {
  const container = punishmentField(`${cadence}-settings`);
  const rows = document.createElement('div');
  rows.className = 'action-list';
  const help = document.createElement('p');
  help.className = 'field-help';
  help.id = `punishment-${cadence}-action-help`;
  help.textContent = 'Actions run in the order shown. Add up to 3 actions and 5 history logs in total.';
  const add = document.createElement('button');
  add.type = 'button';
  add.textContent = 'Add action';
  add.setAttribute('aria-describedby', help.id);
  container.append(help, rows, add);
  let active = false;
  let sequence = false;
  const actions = () => Array.from(rows.children, row => row.actionFields);
  const logCount = () => actions().reduce((count, { select, logs }) => count + (select.value === 'customLogs' ? logs.count() : 0), 0);
  const available = (type, current) => type === 'customLogs'
    ? logCount() + (current ? current.logs.count() : 1) <= limits.logs
    : !actions().some(action => action !== current && action.select.value === type);
  function update() {
    add.disabled = !active || rows.children.length >= limits.actions || !Object.keys(actionNames).some(type => available(type));
    actions().forEach((action, i) => {
      const { legend, select, amount, minutes, logs, remove } = action;
      legend.textContent = `Action ${i + 1}`;
      select.disabled = !active;
      for (const option of select.children) option.disabled = option.value !== select.value && !available(option.value, action);
      amount.hidden = minutes.disabled = !(active && select.value === 'addTime');
      logs.editor.hidden = logs.editor.disabled = !(active && select.value === 'customLogs');
      logs.updateButtons();
      remove.hidden = rows.children.length <= 1;
      remove.setAttribute('aria-label', `Remove action ${i + 1}`);
    });
  }
  function appendAction(action = { type: 'addTime' }) {
    const row = document.createElement('fieldset');
    const legend = document.createElement('legend');
    const label = document.createElement('label');
    label.className = 'field';
    label.textContent = 'Action type';
    const select = document.createElement('select');
    for (const [value, text] of Object.entries(actionNames)) {
      const option = document.createElement('option');
      option.value = value;
      option.textContent = text;
      select.append(option);
    }
    select.value = action.type;
    select.addEventListener('change', update);
    label.append(select);
    const amount = document.createElement('label');
    amount.className = 'field';
    amount.textContent = cadence === 'once'
      ? 'Time to add per night (minutes)'
      : cadence === 'repeat'
        ? 'Time to add per repeat (minutes)'
        : 'Time to add for missed wake-up (minutes)';
    const minutes = document.createElement('input');
    minutes.type = 'number';
    minutes.min = '1';
    minutes.max = '525600';
    minutes.required = true;
    minutes.value = action.minutes ?? 5;
    amount.append(minutes);
    const logs = createLogEditor(update, () => active && logCount() < limits.logs);
    logs.load(action.logs);
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.textContent = 'Remove action';
    remove.addEventListener('click', () => {
      if (rows.children.length <= 1) return;
      const index = Array.from(rows.children).indexOf(row);
      row.remove();
      if (rows.children.length === 1) sequence = false;
      update();
      actions()[Math.min(index, rows.children.length - 1)].select.focus();
    });
    row.actionFields = { legend, select, amount, minutes, logs, remove };
    row.append(legend, label, amount, logs.editor, remove);
    rows.append(row);
    return select;
  }
  add.addEventListener('click', () => {
    if (add.disabled) return;
    const type = Object.keys(actionNames).find(type => available(type));
    appendAction({ type }).focus();
    update();
  });
  appendAction();
  return {
    setActive(enabled) { active = enabled; update(); },
    load(action) {
      while (rows.children.length) rows.children[0].remove();
      sequence = action.type === 'sequence';
      (sequence ? action.actions : [action]).forEach(appendAction);
    },
    read() {
      const list = actions().map(({ select, minutes, logs }) => {
        const type = select.value;
        if (type === 'customLogs') return { type, logs: logs.read() };
        if (type === 'addTime') return { type, minutes: Number(minutes.value) };
        return { type };
      });
      return sequence || list.length > 1 ? { type: 'sequence', actions: list } : list[0];
    },
    invalidLog() {
      if (!active) return;
      for (const { select, logs } of actions()) {
        if (select.value !== 'customLogs') continue;
        const input = logs.invalidField();
        if (input) return input;
      }
    },
  };
}
const actionEditors = Object.fromEntries(cadences.map(cadence => [cadence, createActionEditor(cadence)]));

function updatePunishmentFields() {
  const enabled = punishmentField('enabled').checked;
  const settings = punishmentField('settings');
  settings.hidden = settings.disabled = !enabled;
  for (const cadence of cadences) {
    const active = enabled && punishmentField(cadence).checked;
    punishmentField(`${cadence}-settings`).hidden = !active;
    actionEditors[cadence].setActive(active);
    if (cadence === 'repeat') punishmentField('interval').disabled = !active;
    if (cadence === 'wakeup') punishmentField('wakeup-window').disabled = !active;
  }
}
punishmentField('enabled').addEventListener('change', updatePunishmentFields);
for (const cadence of cadences) {
  punishmentField(cadence).addEventListener('change', updatePunishmentFields);
}

function loadPunishments(allowed, policy) {
  if (!allowed) return;
  punishmentSection.hidden = punishmentSection.disabled = false;
  savedPunishmentPolicy = policy;
  punishmentField('enabled').checked = policy?.enabled === true;
  if (policy) {
    punishmentField('grace').value = policy.graceMinutes;
    punishmentField('max-time-punishments').value = policy.maxTimePunishments ?? Number(punishmentField('max-time-punishments').defaultValue);
    const loadAction = (cadence, action) => {
      punishmentField(cadence).checked = !!action;
      if (action) actionEditors[cadence].load(action);
    };
    loadAction('once', policy.once);
    loadAction('repeat', policy.repeat?.action);
    if (policy.repeat) punishmentField('interval').value = policy.repeat.intervalMinutes;
    loadAction('wakeup', policy.wakeup?.action);
    if (policy.wakeup) punishmentField('wakeup-window').value = policy.wakeup.windowMinutes;
  }
  updatePunishmentFields();
}
function readPunishments() {
  if (punishmentSection.hidden) return undefined;
  const defaultMaxTimePunishments = Number(punishmentField('max-time-punishments').defaultValue);
  if (!punishmentField('enabled').checked) {
    // Allow turning actions off even if the visible settings were edited to invalid values.
    const { graceMinutes = Number(punishmentField('grace').defaultValue), maxTimePunishments = defaultMaxTimePunishments, once = null, repeat = null, wakeup = null } = savedPunishmentPolicy ?? {};
    return {
      enabled: false, entities: [], graceMinutes, maxTimePunishments,
      once, repeat,
      ...(wakeup !== null ? { wakeup } : {}),
    };
  }
  const readAction = cadence => actionEditors[cadence].read();
  return {
    enabled: true,
    entities: [],
    graceMinutes: Number(punishmentField('grace').value),
    maxTimePunishments: Number(punishmentField('max-time-punishments').value),
    once: punishmentField('once').checked ? readAction('once') : null,
    repeat: punishmentField('repeat').checked ? { intervalMinutes: Number(punishmentField('interval').value), action: readAction('repeat') } : null,
    ...(punishmentField('wakeup').checked ? { wakeup: { windowMinutes: Number(punishmentField('wakeup-window').value), action: readAction('wakeup') } } : {}),
  };
}
async function saveSchedule(schedule, secret, punishmentPolicy) {
  const controller = new AbortController();
  let timer;
  try {
    // The server can make four upstream requests, each with a five-second timeout.
    return await Promise.race([
      fetch('/api/configuration/save', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ configurationToken: token, schedule, punishmentPolicy, ...(secret ? { secret } : {}) }), signal: controller.signal }),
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
    const { schedule, secret, canManageSecret, canManagePunishments, punishmentPolicy } = await response.json();
    loadPunishments(canManagePunishments, punishmentPolicy);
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
    for (const actionEditor of Object.values(actionEditors)) {
      const input = actionEditor.invalidLog();
      if (input) {
        finishSave('save_failed', 'Each custom history log needs a nonblank title (up to 80 characters) and description (up to 200 characters), without control characters, [, ], <, >, or %USER%.');
        input.focus();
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
    const punishmentPolicy = readPunishments();
    if (punishmentPolicy?.enabled && !punishmentPolicy.once && !punishmentPolicy.repeat && !punishmentPolicy.wakeup) {
      finishSave('save_failed', 'Select at least one punishment rule: once per night, repeat, or wake-up check.');
      punishmentField('once').focus();
      return;
    }
    if (punishmentPolicy?.enabled && punishmentPolicy.wakeup && punishmentPolicy.wakeup.windowMinutes <= punishmentPolicy.graceMinutes) {
      finishSave('save_failed', 'Wake-up window must be greater than the grace period.');
      punishmentField('wakeup-window').focus();
      return;
    }
    const response = await saveSchedule(schedule, document.querySelector('#secret').value, punishmentPolicy);
    if (response.ok) {
      savedPunishmentPolicy = punishmentPolicy;
      finishSave('save_success', 'Saved.');
    } else if (response.status === 400 || response.status === 413 || response.status === 422) {
      finishSave('save_failed', 'The schedule was rejected. Check the time zone, dates, times and any punishment settings, then try again.');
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
