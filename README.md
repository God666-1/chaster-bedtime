# Bedtime for Chaster

A Chaster extension starter in Rust (Axum). The main page works as a standalone preview or inside Chaster's iframe. The configuration page stores a per-session bedtime schedule in Chaster. **This version does not enforce the schedule, send reminders, control Home Assistant, or perform lock actions.** No database is required.

| Route | Purpose |
| --- | --- |
| `GET /` | Extension main page and standalone preview |
| `POST /api/session` | Accepts `{"mainToken":"…"}` and returns the Chaster role and, if configured, the effective bedtime for the current local date |
| `GET /config` | Chaster configuration iframe |
| `POST /api/configuration/load`, `POST /api/configuration/save` | Load and save using a Chaster configuration token |
| `GET /healthz` | Process health check; does not contact Chaster |

The browser reads `mainToken` from the URI-encoded JSON fragment. The server uses the application developer token to call Chaster's `GET /api/extensions/auth/sessions/:mainToken`. Neither the developer token nor the upstream lock details are sent to the browser. The [configuration page](https://docs.chaster.app/api/extensions-api/create-your-extension/configuration-page) uses `partnerConfigurationToken` to load and save the configuration via the server. Chaster authorizes the configuration token; the app does not accept a session ID from the browser. The server sends Chaster's documented `PUT` body `{ "config": ... }` and retains other configuration keys. Concurrent edits can overwrite one another.

Set the configuration page URL to `https://bedtime.example.com/config` in the Chaster Developer Portal; leave the webhook URL unset. The iframe must be embedded by an HTTPS `chaster.app` origin and provide a referrer identifying that origin. It accepts save messages only from that parent and origin; if the referrer is unavailable it fails closed. Configure a required IANA time zone and bedtime and wake-up for each enabled weekday (Monday first). Add dated overrides to replace the night starting on that date, or leave both times blank to disable it. Removing an override restores the weekly setting. Existing bedtime-only schedules remain readable, but must be edited to add wake-up times before saving; no wake-up time is inferred. For a new schedule, the editing device's time zone is suggested, but it may not be the wearer's: confirm it before saving. For keyholders, the main page also shows today's bedtime in the keyholder's device time zone, when different. Chaster does not expose the participants' profile time zones through the extension API. Dates and times are stored as local calendar values; ambiguous or nonexistent DST times are not converted, and schedule execution is not implemented yet. Settings apply to the Chaster configuration being edited, including initial lock configuration and running sessions where Chaster permits edits.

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
# or leave the file empty for preview mode.
systemctl --user daemon-reload
systemctl --user enable --now chaster-bedtime
curl -fsS http://127.0.0.1:3000/healthz
```

To keep the user service running after logout and start it at boot, enable lingering with `sudo loginctl enable-linger "$USER"` (or ask the server admin). After uploading a new binary, run `systemctl --user restart chaster-bedtime` on Debian.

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
