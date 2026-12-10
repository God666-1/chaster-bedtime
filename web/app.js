function showSchedule(schedule, today) {
  const days = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
  // UTC is only a calendar helper here: these dates belong to the schedule zone.
  const calendarDate = (date) => new Date(`${date}T00:00:00Z`);
  const weeklyPair = (index) => [schedule.weekdays[index], schedule.wakeups?.[index]];
  const overridePair = (entry) => {
    if (entry.mode === 'disabled') return [null, null];
    if (entry.mode !== 'custom') return [entry.time, entry.wakeup];
    const [bed, wake] = weeklyPair((calendarDate(entry.date).getUTCDay() + 6) % 7);
    return [entry.time ?? bed, entry.wakeup ?? wake];
  };
  const describe = (bed, wake, bedDate = '', wakeDate = '') => {
    if (!bed && !wake) return 'Disabled';
    return `Bedtime ${bed ? `${bedDate}${bed}` : 'not set'} · Wake-up ${wake ? `${wakeDate}${wake}` : 'not set'}`;
  };
  const fillList = (selector, lines) => {
    const list = document.querySelector(selector);
    list.replaceChildren(...lines.map((line) => {
      const item = document.createElement('li');
      item.textContent = line;
      return item;
    }));
  };

  const overrides = [...schedule.overrides].sort((a, b) => a.date.localeCompare(b.date));
  const override = overrides.find((entry) => entry.date === today.date);
  const tomorrow = calendarDate(today.date);
  const tonightIndex = (tomorrow.getUTCDay() + 6) % 7;
  const [, wake] = override ? overridePair(override) : weeklyPair(tonightIndex);
  tomorrow.setUTCDate(tomorrow.getUTCDate() + 1);
  const wakeDate = tomorrow.toISOString().split('T')[0];
  document.querySelector('#schedule-timezone').textContent = `Schedule time zone: ${schedule.timezone}`;
  const incomplete = (pair) => Boolean(pair[0]) !== Boolean(pair[1]);
  document.querySelector('#schedule-incomplete').hidden =
    Boolean(schedule.wakeups) && !days.some((_, index) => incomplete(weeklyPair(index))) &&
    !overrides.some((entry) => incomplete(overridePair(entry)));
  document.querySelector('#schedule-tonight').textContent =
    `${today.date} (${override ? 'date override' : 'weekly schedule'}): ${describe(today.time, wake, `${today.date} `, `${wakeDate} `)}`;
  fillList('#schedule-weekly', days.map((day, index) => `${day}: ${describe(...weeklyPair(index))}`));
  fillList('#schedule-overrides', overrides.length
    ? overrides.map((entry) => {
      let label = entry.mode === 'disabled' ? 'disabled' : entry.mode === 'custom' ? 'custom' : 'legacy';
      if (entry.mode === 'custom') {
        const inherited = [!entry.time && 'bedtime', !entry.wakeup && 'wake-up'].filter(Boolean);
        if (inherited.length) label += `; ${inherited.join(' and ')} inherited from weekly schedule`;
      }
      return `${entry.date} (${label}): ${describe(...overridePair(entry))}`;
    })
    : ['No date overrides.']);
  document.querySelector('#schedule-overview').hidden = false;
}

function showHomeAssistant(homeAssistant) {
  const activity = document.querySelector('#ha-light-activity');
  const section = document.querySelector('#home-assistant-setup');
  if (!homeAssistant?.lockId) {
    activity.hidden = true;
    section.hidden = true;
    return;
  }
  if (homeAssistant.lastLightChangeAt) {
    let formatted = homeAssistant.lastLightChangeAt;
    try {
      formatted = new Intl.DateTimeFormat(undefined, {
        dateStyle: 'medium', timeStyle: 'short',
      }).format(new Date(homeAssistant.lastLightChangeAt));
    } catch {
      // Keep ISO timestamp fallback if Intl date formatting is unavailable.
    }
    activity.textContent = `Detected light state change in the last 24 hours: Yes (last at ${formatted}).`;
  } else {
    activity.textContent = 'Detected light state change in the last 24 hours: None yet (in-memory only).';
  }
  activity.hidden = false;
  const origin = window.location.origin;
  const lightsUrl = new URL('/api/lights', origin).toString();
  document.querySelector('#ha-rest-command').textContent =
    `rest_command:\n  light_state_webhook:\n    url: "${lightsUrl}"\n    method: post\n    content_type: "application/json"\n    payload: "{{ payload }}"`;
  document.querySelector('#ha-lock-id').textContent = `Lock ID: ${homeAssistant.lockId}`;
  const ready = document.querySelector('#ha-blueprint-ready');
  const missing = document.querySelector('#ha-secret-missing');
  if (homeAssistant.secret) {
    const blueprintUrl = new URL('/blueprint.yaml', origin);
    blueprintUrl.searchParams.set('lock_id', homeAssistant.lockId);
    blueprintUrl.searchParams.set('secret', homeAssistant.secret);
    const blueprintHref = blueprintUrl.toString();
    document.querySelector('#ha-blueprint-import').href =
      `https://my.home-assistant.io/redirect/blueprint_import/?blueprint_url=${encodeURIComponent(blueprintHref)}`;
    document.querySelector('#ha-blueprint-url').textContent = blueprintHref;
    ready.hidden = false;
    missing.hidden = true;
  } else {
    ready.hidden = true;
    missing.hidden = false;
  }
  section.hidden = false;
}

async function showSession() {
  const status = document.querySelector('#session-status');
  const fragment = window.location.hash.slice(1);
  if (!fragment) return;

  let mainToken;
  try {
    ({ mainToken } = JSON.parse(decodeURIComponent(fragment)));
    if (typeof mainToken !== 'string' || !mainToken) throw new Error();
  } catch {
    status.textContent = 'Invalid Chaster link. Reopen Bedtime from Chaster.';
    return;
  }

  status.textContent = 'Checking your Chaster session…';
  try {
    const response = await fetch('/api/session', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ mainToken }),
    });
    if (response.status === 503) {
      status.textContent = 'Preview mode. The server is not configured to look up sessions yet.';
    } else if (response.status === 400 || response.status === 401) {
      status.textContent = 'Could not verify your session. Reopen Bedtime from Chaster.';
    } else if (response.ok) {
      const { role, today, schedule, homeAssistant } = await response.json();
      status.textContent = `Chaster session verified · ${role}`;
      if (!today) status.textContent += ' · No valid Bedtime schedule available.';
      if (today) {
        status.textContent += ` · ${today.date} (${today.timezone}): ${today.time ? `bedtime ${today.time}` : 'bedtime disabled'}`;
        if (role === 'keyholder' && today.time && today.instant) {
          const viewerZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
          if (viewerZone && viewerZone !== today.timezone) {
            const local = new Intl.DateTimeFormat(undefined, {
              timeZone: viewerZone, dateStyle: 'medium', timeStyle: 'short',
            }).format(new Date(today.instant));
            status.textContent += ` · ${local} in your device time zone (${viewerZone})`;
          }
        } else if (role === 'keyholder' && today.time && !today.instant) {
          status.textContent += ' · Cannot convert this time: it is ambiguous or does not exist in the schedule time zone.';
        }
        if (schedule) showSchedule(schedule, today);
      }
      showHomeAssistant(homeAssistant);
    } else {
      throw new Error();
    }
  } catch {
    status.textContent = 'Session lookup is unavailable right now. Try again later.';
  }
}

showSession();
