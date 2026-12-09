# Bedtime for Chaster

A read-only Chaster extension starter in Rust (Axum). The main page works as a standalone preview or inside Chaster's iframe. No database, Home Assistant integration, bedtime rules, or lock actions are included.

| Route | Purpose |
| --- | --- |
| `GET /` | Extension main page and standalone preview |
| `POST /api/session` | Accepts `{"mainToken":"…"}` from the iframe and returns only the Chaster role |
| `GET /healthz` | Process health check; does not contact Chaster |

The browser reads `mainToken` from the URI-encoded JSON fragment. The server uses the application developer token to call Chaster's `GET /api/extensions/auth/sessions/:mainToken`. Neither the developer token nor the upstream lock details are sent to the browser. The [main page](https://docs.chaster.app/api/extensions-api/create-your-extension/main-page) is the only required hosted page for this version; leave the optional configuration and webhook URLs unset.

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

Keep port 3000 private; the systemd service binds to loopback. Expose HTTPS through the proxy, and configure request timeouts and rate limiting there, particularly for `POST /api/session` (which makes an upstream request). Don't cache or log bodies for that route: they contain short-lived Chaster credentials. Don't add `X-Frame-Options: DENY` or `SAMEORIGIN`; the app sets a Content Security Policy that allows Chaster to embed it.

Run the service under a dedicated, unprivileged Debian account. The user unit sets resource limits and restricts process privileges and socket families, but it does not isolate the account's filesystem. Keep `.env` at mode `0600` and don't reuse the account for unrelated services.

In the Chaster Developer Portal, create a test extension called **Bedtime**, select **Unlimited** mode (there are no user actions), and set its **Main page URL** to `https://bedtime.example.com/` (use your actual hostname). Open it from an active test lock. The page should display the verified wearer or keyholder role. This last check requires your Chaster application and a real session token.
