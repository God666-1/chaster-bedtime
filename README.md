# Bedtime for Chaster

A Chaster extension in Rust (Axum). It stores a per-session nighttime schedule in Chaster, announces upcoming bedtimes and changes in lock history, displays the configured schedule on the main page, accepts Home Assistant light events, and can apply opt-in punishments to a running lock. It does not send reminders outside lock history or control Home Assistant.

## Scheduled history announcements

Set `BEDTIME_ANNOUNCEMENT_DIR` to an existing, private, writable directory on persistent storage to enable the announcement worker. Run a single instance and keep the ledger files in that directory: they record reservations and confirmations so restarts and polling do not repeat entries.

The worker polls active locks once a minute (up to 1,000 sessions). For each lock with a complete schedule, it writes a `Bedtime schedule` history entry between two hours before bedtime and bedtime, showing bedtime, next-day wake-up, and the schedule time zone. If that night's bedtime or wake-up is later changed or disabled before the recorded wake-up, it writes a `Bedtime schedule updated` entry. An unconfirmed or failed write suppresses further announcements for that night rather than risking duplicates.

## Punishments

Set `BEDTIME_PUNISHMENT_CLAIM_DIR` to an existing, private, writable directory on persistent storage to enable the worker. Use one evaluator instance and keep the claim files: they prevent duplicate or excessive actions, including on restart. Missing or invalid claim storage prevents dispatch.

On a running lock, a verified wearer or keyholder can opt in through Chaster's configuration flow. Old dry-run policies are ignored; **no existing test configuration becomes live automatically**, and existing locks keep the wake-up check disabled until explicitly enabled. Set a grace period and choose once per night, recurring, wake-up check, or any combination. Each rule can run up to three ordered actions: add time, freeze, hide the timer, or post custom history logs (up to five plain-text logs total per rule; titles up to 80 characters and descriptions up to 200 characters, without `[`, `]`, `<`, `>`, `%USER%`, or control characters). Custom logs let other compatible Chaster extensions or rules react to history entries. Bedtime never automatically reverses lock actions.

The once-per-night action is eligible at the end of grace; the first repeat is eligible one interval later. Repeats use a minimum interval of 5 minutes with no per-night repeat count cap or per-attempt time cap. **Max time punishments per night** (`maxTimePunishments`, default `5`, disregarding any older minute-based cap) limits how many time-adding punishment instances can run in a single night, regardless of how many minutes each adds; zero-minute actions (`freeze`, `hideTimer`, `customLogs`) do not count toward this cap. Attempts are spaced across restarts and policy changes. Actions in a sequence run in order; any unconfirmed or skipped write stops the sequence, is not retried, and blocks further attempts for that bedtime date. Check Chaster history to verify the outcome.

If **Wake-up check** is enabled, choose a **Wake-up window** longer than the grace period. For each enabled night, at least one monitored light must be `on` for at least the grace period in total inside `[wake_up, wake_up + window)`. If satisfied, it passes for that night; if missed when the window ends (after being observed from wake-up start), Bedtime logs `wakeup missed` to history and runs the separate one-time wake-up punishment once for that night. Wake-up time-adding actions share the nightly `maxTimePunishments` cap.

Send authenticated `/api/lights` events on `on`/`off` state changes. By default, Bedtime monitors every light reported by Home Assistant for that lock and treats the last reported state as current for up to 24 hours (until `off` or server restart; no periodic heartbeat is required). The worker rechecks the live lock and schedule and starts or continues grace whenever at least one reported light is `on` during nighttime. Once the grace period elapses, it logs `bedtime violated` to lock history (once per continuous violation) and dispatches configured punishments. It does not backfill missed intervals. Light observations and grace timing are lost on restart; the action ledger persists. State or schedule changes can race with the final check and Chaster action request.

| Route | Purpose |
| --- | --- |
| `GET /` | Extension main page, schedule overview, and Home Assistant setup guide |
| `POST /api/session` | Accepts `{"mainToken":"…"}` and returns the Chaster role, schedule overview, and verified participant Home Assistant details |
| `GET /blueprint.yaml` | Generates the Home Assistant automation blueprint (`?lock_id=…&secret=…`) |
| `GET /config` | Chaster configuration iframe |
| `POST /api/configuration/load`, `POST /api/configuration/save` | Load and save using a Chaster configuration token |
| `POST /api/lights` | Accept an authenticated Home Assistant light state event |
| `GET /healthz` | Process health check; does not contact Chaster |

The browser reads `mainToken` from the URI-encoded JSON fragment. The server uses the application developer token to call Chaster's `GET /api/extensions/auth/sessions/:mainToken`. Neither the developer token nor the upstream lock details are sent to the browser. The [configuration page](https://docs.chaster.app/api/extensions-api/create-your-extension/configuration-page) uses `partnerConfigurationToken` to load and save the configuration via the server. Chaster authorizes the configuration token; the app does not accept a session ID from the browser. The server sends Chaster's documented `PUT` body `{ "config": ... }` and retains other configuration keys. Concurrent edits can overwrite one another.

Set the configuration page URL to `https://bedtime.example.com/config` in the Chaster Developer Portal; leave the webhook URL unset. The iframe must be embedded by an HTTPS `chaster.app` origin and provide a referrer identifying that origin. It accepts save messages only from that parent and origin; if the referrer is unavailable it fails closed. Configure a required IANA time zone and bedtime and wake-up for each enabled weekday (Monday first). Add dated overrides for the night starting on that date. Set either time independently; leaving a field blank uses that weekday's default. Use the disable option to disable the entire night, or remove the override to restore both defaults. If the weekday is disabled, provide both times to enable that night. Existing bedtime-only schedules remain readable, but must be edited to add wake-up times before saving; no wake-up time is inferred. For a new schedule, the editing device's time zone is suggested, but it may not be the wearer's: confirm it before saving. For keyholders, the main page also shows today's bedtime in the keyholder's device time zone, when different. Chaster does not expose the participants' profile time zones through the extension API. Dates and times are stored as local calendar values; ambiguous or nonexistent DST times are not converted. On the main page, wearers and keyholders see tonight's effective dates and times, the full weekly schedule, dated overrides, whether any light state change was detected in the last 24 hours (held in memory), and Home Assistant setup instructions with a pre-filled blueprint import link once a secret is saved. Settings apply to the Chaster configuration being edited, including initial lock configuration and running sessions where Chaster permits edits.

## Home Assistant events

Set `CHASTER_EXTENSION_SLUG` to the extension's exact slug from the Chaster Developer Portal. Set `CHASTER_BEDTIME_MASTER_KEY` to 32 randomly generated bytes encoded as 64 lowercase hexadecimal characters. This server-side key encrypts the per-lock Home Assistant secrets stored in Chaster; it is not itself a Home Assistant secret and must never be sent to Chaster or Home Assistant. Keep a secure backup: losing or changing this key makes existing encrypted secrets unreadable and requires generating new per-lock secrets. Restart the service after changing either setting. Do not reuse the Chaster developer token as this key.

On the current `chaster` deployment, those two variables are in `/home/atlas-chaster/chaster-bedtime/homeassistant.env` (mode `0600`), which is loaded by `~/.config/systemd/user/chaster-bedtime.service.d/homeassistant.conf`. The Chaster developer token remains in `~/chaster-bedtime/.env`. The additional service file is machine-local and is not part of the repository. Never print or share either environment file. Back up `homeassistant.env` securely; do not generate a replacement key on every deployment.

For a **new** installation, put the slug and key in the service environment file before starting the service. For example, after creating `~/chaster-bedtime` on the server, the following creates a separate file without overwriting an existing one or printing the key (replace the example slug):

```sh
(umask 077; set -C; { printf 'CHASTER_EXTENSION_SLUG=bedtime\nCHASTER_BEDTIME_MASTER_KEY='; openssl rand -hex 32; } > ~/chaster-bedtime/homeassistant.env)
```

Add a systemd user-service drop-in containing the following, then reload the user service manager and restart the service:

```ini
[Service]
EnvironmentFile=%h/chaster-bedtime/homeassistant.env
```

The command above intentionally fails if the file already exists. On the deployed server it has already been created; do not rerun it or replace the file.

Set a bedtime and wake-up for each enabled night in the extension's configuration. Once the lock is running, its verified wearer or keyholder can open the configuration to view or generate a Home Assistant secret; Chaster determines who is permitted to save changes. After saving the secret, open the extension overview page inside the lock to view the one-time `configuration.yaml` `rest_command` setup and the one-click Home Assistant blueprint import link (`my.home-assistant.io`, pointing to `/blueprint.yaml?lock_id=…&secret=…`). Do not log query strings on `/blueprint.yaml` at the reverse proxy.

To connect Home Assistant, add this one-time configuration to `configuration.yaml` and restart Home Assistant (replace the hostname with your server's public HTTPS URL):

```yaml
rest_command:
  light_state_webhook:
    url: "https://bedtime.example.com/api/lights"
    method: post
    content_type: "application/json"
    payload: "{{ payload }}"
```

Then import the blueprint from the extension overview page. The blueprint hashes `entity_id` values with SHA-256 and an optional salt before sending them; `/api/lights` accepts both `light.*` names and 64-character lowercase hexadecimal SHA-256 digests. Re-display and rotation require a Chaster-authorized configuration token tied to that running session and a matching participant. Secret management is unavailable during lock creation. The secret is encrypted and bound to the session before storage in Chaster because extension configurations may be publicly readable. Each running session needs its own secret; inherited or legacy ciphertext cannot authenticate. Old plaintext secrets must be treated as exposed and replaced.

Send an HTTPS POST to `/api/lights` with JSON:

```json
{"entity_id":"light.bedroom","new_state":"on","lock_id":"YOUR_LOCK_ID","secret":"YOUR_PER_LOCK_SECRET"}
```

`new_state` must be `on`, `off`, `unknown`, or `unavailable`. Send both on/off transitions. The endpoint fetches the current Chaster session and its schedule for each event and records the light's state in memory. If punishments are enabled and a light stays on past the configured grace period during nighttime, the background evaluator writes a `bedtime violated` history entry and runs the configured punishments. Night intervals start on the chosen weekday or override date and end at wake-up on the following local day, even if its clock time is later than bedtime. A late wake-up can overlap the next night; the union of both intervals counts as nighttime. An override marked disabled disables that night; empty custom time fields inherit the weekday defaults. Existing schedules need wake-up times before events can be evaluated. Ambiguous or nonexistent daylight-saving boundaries fail closed rather than guessing. A configuration edit can still race with the request's fetched snapshot.

State is isolated by lock, session and entity and held in memory for up to 24 hours. Restarts, expiry, lost or reordered events, and multiple instances can cause missed or repeated violations. Use a single instance. Authenticated state updates are serialized; send observations in order. History and action writes have no documented idempotency key: if the response is lost, the endpoint does not retry automatically. Check Chaster history if a write outcome is uncertain.

Only send secrets over HTTPS. Restrict and rate-limit `/api/lights` at the reverse proxy, and do not log request bodies or headers containing credentials. The endpoint may scan up to 1,000 active sessions and rejects larger searches. It does not accept arbitrary API URLs or trust the lock ID alone. See `IMPLEMENTATION-NOTES.md` for current limitations.

## Run locally

```sh
cargo run --locked
```

Open <http://127.0.0.1:3000/>. With no `CHASTER_DEVELOPER_TOKEN`, the app runs in preview mode. To change the local listen address, set `BIND_ADDR`. Run `cargo test --locked` to test session lookup against a local mock; no credentials are needed.

## Deploy to `chaster`

Build on your Nix machine and copy one static Linux binary to Debian. The server needs neither Docker nor Rust. The build uses your local CPU architecture, so `uname -m` and `ssh chaster uname -m` should match.

```sh
nix-build -I nixpkgs=flake:nixpkgs
ssh chaster 'mkdir -p ~/chaster-bedtime'
scp result/bin/chaster-bedtime chaster:chaster-bedtime/chaster-bedtime.new
ssh chaster 'mv ~/chaster-bedtime/chaster-bedtime.new ~/chaster-bedtime/chaster-bedtime'
```

For a quick preview, run `ssh -t chaster '~/chaster-bedtime/chaster-bedtime'`. For a persistent deployment, install the included user service:

```sh
ssh chaster 'mkdir -p ~/.config/systemd/user'
scp chaster-bedtime.service chaster:.config/systemd/user/
ssh chaster
```

Then on Debian:

```sh
# First deploy only: create a private environment file for the service.
(umask 077; set -C; touch ~/chaster-bedtime/.env)
${EDITOR:-vi} ~/chaster-bedtime/.env
# Add CHASTER_DEVELOPER_TOKEN=... from the Chaster application's Tokens tab,
# or leave the file empty for preview mode. If a developer token is set, also
# configure CHASTER_EXTENSION_SLUG and CHASTER_BEDTIME_MASTER_KEY and install
# the drop-in described in "Home Assistant events" before starting the service.
systemctl --user daemon-reload
systemctl --user enable --now chaster-bedtime
curl -fsS http://127.0.0.1:3000/healthz
```

To keep the user service running after logout and start it at boot, enable lingering with `sudo loginctl enable-linger "$USER"` (or ask the server admin). After uploading a new binary, run `systemctl --user restart chaster-bedtime` on Debian.

To toggle diagnostic logging at runtime without restarting the server (so in-memory light states are preserved), send `SIGUSR1` for debug logs or `SIGUSR2` for normal logs, or set `BEDTIME_LOG_LEVEL=debug` at startup:

```sh
systemctl --user kill -s SIGUSR1 --kill-who=main chaster-bedtime
systemctl --user kill -s SIGUSR2 --kill-who=main chaster-bedtime
```

Debug logs record event states, evaluation decisions, and Chaster response statuses without logging secrets, tokens, or raw payloads.

For a private preview before configuring HTTPS, run `ssh -N -L 3300:127.0.0.1:3000 chaster` locally and open <http://127.0.0.1:3300/>.

If your NetBird reverse proxy requires a peer IP, use `systemctl --user edit chaster-bedtime` and add a machine-local drop-in:

```ini
[Service]
ExecStart=
ExecStart=/usr/bin/env BIND_ADDR=100.124.161.74:3000 %h/chaster-bedtime/chaster-bedtime
```

Use the server's actual NetBird IP and restart the service. In NetBird, target `http://100.124.161.74:3000` (HTTP, not HTTPS); keep TCP 3000 restricted to the proxy where your NetBird policy allows it. With this override, use the peer IP instead of `127.0.0.1` for the health check and the SSH tunnel's remote destination.

For Chaster, expose the app at the root of a dedicated **public HTTPS** hostname. Proxy to `127.0.0.1:3000` from the host; the app itself speaks HTTP. For example, on a host running Caddy:

```caddyfile
bedtime.example.com {
    reverse_proxy 127.0.0.1:3000
}
```

Keep port 3000 private; the systemd service binds to loopback. Expose HTTPS through the proxy, and configure request timeouts and rate limiting there, particularly for `POST /api/session` and `/api/configuration/*` (which make upstream requests). Don't cache or log request or response bodies for these routes: they contain short-lived Chaster credentials or private configuration. Never log Chaster configuration tokens or upstream URLs; restrict access to logs at the proxy and upstream client. Don't add `X-Frame-Options: DENY` or `SAMEORIGIN`; the app sets a Content Security Policy that allows Chaster to embed it.

Run the service under a dedicated, unprivileged Debian account. The user unit sets resource limits and restricts process privileges and socket families, but it does not isolate the account's filesystem. Keep `.env` at mode `0600` and don't reuse the account for unrelated services.

In the Chaster Developer Portal, create a test extension called **Bedtime**, select **Unlimited** mode (there are no user actions), and set its **Main page URL** to `https://bedtime.example.com/` (use your actual hostname). Open it from an active test lock. The page should display the verified wearer or keyholder role. This last check requires your Chaster application and a real session token.
