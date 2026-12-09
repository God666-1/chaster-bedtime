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
      const { role, today } = await response.json();
      status.textContent = `Chaster session verified · ${role}`;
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
      }
    } else {
      throw new Error();
    }
  } catch {
    status.textContent = 'Session lookup is unavailable right now. Try again later.';
  }
}

showSession();
