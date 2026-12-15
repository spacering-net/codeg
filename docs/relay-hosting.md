# Hosting a Codeg relay: `codeg-relay`

A relay lets your phone or any browser use the Codeg on your computer from
anywhere, without opening a port on that computer. The computer (the *Host*)
and the browser (the *device*) both connect out to the relay, and the relay
joins the two connections. Everything between device and Host is end-to-end
encrypted; the relay only ever sees ciphertext and how many bytes pass.

You can use the relay SpaceRing runs (Settings → Remote access → Relay access
→ SpaceRing relay, signed in to SpaceRing), host your own, or both. This page
is about hosting your own. The wire protocol is in
[relay-protocol.md](relay-protocol.md).

- [What you need](#what-you-need)
- [Docker Compose (recommended)](#docker-compose-recommended)
- [Single binary](#single-binary)
- [Add the relay in Codeg](#add-the-relay-in-codeg)
- [What you are trusting](#what-you-are-trusting)
- [Access key](#access-key)
- [Upgrading](#upgrading)
- [Options](#options)
- [Limits](#limits)
- [Health and metrics](#health-and-metrics)
- [SpaceRing hosted relay (operators)](#spacering-hosted-relay-operators)

## What you need

- A Linux machine reachable from the internet (x64 or arm64). The relay is
  small: it keeps no database and stores nothing about devices; memory and
  bandwidth grow with the number of open connections.
- A domain name, for example `relay.example.com`, with an `A`/`AAAA` record
  pointing at that machine.
- **A certificate the browser trusts** for that name: one from a public CA
  (the Compose setup below gets one from Let's Encrypt automatically), or one
  from a private CA whose root certificate is installed on every device you
  will use. Self-signed certificates do not work: the device side runs in the
  browser, and a browser's WebSocket and service worker give a page no way to
  accept a certificate the browser itself rejects.
- Ports 80 and 443 open (80 only for the certificate challenge and the
  redirect to HTTPS).

The relay speaks plain HTTP on its own port and expects a reverse proxy in
front of it for TLS. Codeg only talks to a relay over `https://` / `wss://`
(`http://` is accepted for loopback addresses only, for development).

## Docker Compose (recommended)

[`docker-compose.relay.yml`](../docker-compose.relay.yml) runs the relay
behind [Caddy](https://caddyserver.com), which obtains and renews the
certificate and passes WebSocket connections through.

```bash
curl -fsSLO https://raw.githubusercontent.com/spacering-net/codeg/main/docker-compose.relay.yml
echo "DOMAIN=relay.example.com" > .env
docker compose -f docker-compose.relay.yml up -d
```

On its first start the relay creates an access key and prints, once, the link
Codeg needs:

```bash
docker compose -f docker-compose.relay.yml logs codeg-relay | grep '#key='
# https://relay.example.com/#key=crk_…
```

Keep that link somewhere safe (a password manager). It is the only time the
key is shown; the relay stores only its hash. Then
[add the relay in Codeg](#add-the-relay-in-codeg).

Volumes: `relay-data` holds `relay.json` (the hashed key), `caddy-data` the
certificates. Keep both: without `caddy-data` every restart requests a new
certificate and soon runs into the CA's rate limits.

Building the image yourself instead of pulling it: uncomment the `build:`
block in the Compose file (it builds the `relay` target of this repository's
[`Dockerfile`](../Dockerfile)), or `docker build --target relay -t codeg-relay .`.

### Keeping `/metrics` private

Compose's Caddy forwards every path, so `/metrics` (aggregate counters, see
[Health and metrics](#health-and-metrics)) is public. To hide it, delete the
`caddy` service's `command:` (the image's default command then reads
`/etc/caddy/Caddyfile`) and mount this file there
(`- ./Caddyfile:/etc/caddy/Caddyfile:ro` under its `volumes:`):

```caddyfile
relay.example.com {
	@metrics path /metrics
	respond @metrics 404
	reverse_proxy codeg-relay:8080
}
```

## Single binary

Each [release](https://github.com/spacering-net/codeg/releases?q=codeg-relay)
(`codeg-relay vX.Y.Z`, tag `relay-vX.Y.Z`) has `codeg-relay-linux-x64.tar.gz`
and `codeg-relay-linux-arm64.tar.gz` with a `.sha256` each. They need glibc
2.35 or newer (Ubuntu 22.04, Debian 12 or later).

```bash
V=0.1.0; ARCH=x64   # or arm64
base=https://github.com/spacering-net/codeg/releases/download/relay-v$V
curl -fsSLO "$base/codeg-relay-linux-$ARCH.tar.gz"
curl -fsSLO "$base/codeg-relay-linux-$ARCH.tar.gz.sha256"
sha256sum -c "codeg-relay-linux-$ARCH.tar.gz.sha256"
tar xzf "codeg-relay-linux-$ARCH.tar.gz"
sudo install "codeg-relay-linux-$ARCH/codeg-relay" /usr/local/bin/
```

A systemd unit (`/etc/systemd/system/codeg-relay.service`):

```ini
[Unit]
Description=Codeg relay
After=network-online.target
Wants=network-online.target

[Service]
User=codeg-relay
StateDirectory=codeg-relay
StateDirectoryMode=0700
ExecStart=/usr/local/bin/codeg-relay serve \
  --listen 127.0.0.1:8080 \
  --public-url https://relay.example.com \
  --data-dir /var/lib/codeg-relay \
  --trust-proxy
# SIGTERM drains for 30 s (see Upgrading); give it that long.
TimeoutStopSec=40
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

```bash
sudo useradd --system --home-dir /var/lib/codeg-relay --shell /usr/sbin/nologin codeg-relay
sudo systemctl daemon-reload
sudo systemctl enable --now codeg-relay
journalctl -u codeg-relay | grep '#key='
```

Put a TLS reverse proxy in front of `127.0.0.1:8080`. Caddy
(`/etc/caddy/Caddyfile`):

```caddyfile
relay.example.com {
	reverse_proxy 127.0.0.1:8080
}
```

nginx (certificate from certbot or similar):

```nginx
server {
    listen 443 ssl;
    server_name relay.example.com;
    ssl_certificate     /etc/letsencrypt/live/relay.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/relay.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $remote_addr;
        # Tunnels stay open for hours; keepalives (every 30 s) keep them
        # well inside these timeouts.
        proxy_read_timeout 1h;
        proxy_send_timeout 1h;
    }
}
# in the http block:
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}
```

Whatever the proxy, it must pass WebSocket upgrades, must not cache or rewrite
responses, and should not keep access logs you do not need: request paths
contain host ids.

## Add the relay in Codeg

1. In Codeg: **Settings → Remote access → Relay access**, turn it on, then
   **Add relay** and paste the link (`https://relay.example.com/#key=crk_…`).
   Codeg checks that the address is a `codeg-relay` it can speak to, signs in
   once with the key and tells you what is wrong if it cannot (not a
   codeg-relay, protocol not supported, key rejected, certificate not
   trusted). The key is kept in Codeg's secret storage (the system keychain on
   the desktop), and is only ever sent to this relay.
2. **Connect a device**: scan the QR code with the phone (or open the link on
   the other computer). The device opens a small page on the relay's site,
   the *Shell*, which sets up the encrypted tunnel. On the computer, Codeg
   asks you to allow the new device and shows a six-digit **verification
   code**; allow it only if the device shows the same code.
3. From then on the device opens Codeg through the relay. Removing it under
   Remote access cuts it off on every relay at once.

On a codeg-server without a screen (Docker), set
`CODEG_RELAY_LINKS=<link1>,<link2>` instead: at startup Codeg adds each listed
relay that it does not have yet (or stores the new key of one it has),
enables it and turns relay access on. These are not checked when added;
the relay's status under Remote access shows whether it signed in. An entry
that is not a relay link, or uses plain `http://` to another computer, is
skipped with a warning in the log. The desktop app reads the variable too.

Codeg can use several relays at the same time (SpaceRing's and up to five of
your own enabled at once). A device tries all of them and uses whichever connects first, so
one relay going down does not interrupt it.

Only the computer itself, or a browser using *Direct access* with the web
service token, can approve devices or change relay settings. A device that
came in through a relay cannot, so a stolen phone cannot let anyone else in.

## What you are trusting

The relay cannot read anything that passes through it. But the browser side
of the encryption, the Shell, is code the browser downloads from the relay's
site. Whoever controls the relay's site could serve a Shell that leaks what
you type into it. So:

- **Trust the operator of the relay you pair through.** For your own relay
  that is you (and whoever can change the machine or the image you run); for
  the SpaceRing relay it is SpaceRing.
- **One browser profile, one person.** The Codeg interface loaded through a
  relay runs on the relay's site, next to the Shell and its stored device
  keys. If one browser profile is paired with several computers through the
  same relay, each of those computers' Codeg can read the stored keys of the
  others. That is fine for your own computers; for someone else's computer,
  use a different browser profile (or a different browser).
- **The relay's address is part of the pairing.** Devices remember the
  relay's site. If you move your relay to a new domain, pair the devices
  again.

Native apps (later) will not have the browser limitations above.

## Access key

The access key (`crk_` followed by 43 characters) is what lets a Host use
your relay. Devices never see it; they are let in by the Host's own per-device
credentials.

- **Lost it, or it leaked:** rotate it. Codeg instances using the old key are
  disconnected and report the key as rejected; paste the new link there.

  ```bash
  docker compose -f docker-compose.relay.yml exec codeg-relay \
    codeg-relay key rotate --data-dir /data
  ```

  (binary: `sudo -u codeg-relay codeg-relay key rotate --data-dir /var/lib/codeg-relay`).
  The new link is printed by `key rotate`. A running relay notices the new key
  within 5 seconds and disconnects every Host still using the old one; no
  restart is needed.
- **Choosing the key yourself:** set `CODEG_RELAY_ACCESS_KEY=crk_…` in the
  relay's environment; it takes precedence over `relay.json` (and is not
  watched). Rotate by changing it and restarting.

Paired devices keep working across a key rotation once their Host has the new
key.

## Upgrading

```bash
docker compose -f docker-compose.relay.yml pull
docker compose -f docker-compose.relay.yml up -d
```

On `SIGTERM` the relay *drains*: it tells every connected Host to move to its
other relays, refuses new device connections, and keeps open tunnels for 30
seconds before it exits (Compose's `stop_grace_period: 40s` and systemd's
`TimeoutStopSec=40` leave room for that). Hosts and devices reconnect by
themselves once the new version is up; a device that was mid-way through
something sees a short reconnect.

The relay serves the Shell from inside its binary, so a new relay version can
bring a new Shell. Browsers pick it up the next time they load the relay's
page. The Codeg interface itself always comes from the Host, at the Host's
version.

Relay releases are separate from Codeg releases; any relay of protocol
version 1 works with any Codeg that supports relays.

## Options

```text
codeg-relay [serve] --public-url URL [--listen ADDR] [--data-dir DIR]
                    [--auth access-key|srn] [--jwks-url URL] [--issuer URL]
                    [--trust-proxy] [--max-devices N] [--max-conns N]
                    [--max-bps N] [--metrics-listen ADDR]
codeg-relay key rotate --data-dir DIR [--public-url URL]
codeg-relay --version
```

Every option can also be set through an environment variable named
`CODEG_RELAY_` plus the option in upper case with `_` for `-`
(`CODEG_RELAY_PUBLIC_URL`, `CODEG_RELAY_MAX_DEVICES`, …). Logs go to stderr;
set the level with `RUST_LOG` (default `info`).

| Option | Meaning |
|---|---|
| `--listen` | Address and port for plain HTTP, e.g. `0.0.0.0:8080` (the default, Docker) or `127.0.0.1:8080` (behind a local proxy). |
| `--public-url` | The `https://` address devices and Hosts use. It is in the access-key link and must match the address users paste into Codeg. |
| `--data-dir` | Where `relay.json` lives (created owner-only, mode 0600). Required in `access-key` mode unless `CODEG_RELAY_ACCESS_KEY` is set. |
| `--auth` | `access-key` (default, self-hosting) or `srn` (SpaceRing's hosted relay; see below). |
| `--jwks-url`, `--issuer` | `srn` mode only: where SpaceRing publishes its signing keys (default `<issuer>/.well-known/codeg-relay/jwks.json`) and the issuer its tokens carry (default `https://spacering.net`). While the relay has no signing keys at all it refuses new Host logins (close code 1013). |
| `--trust-proxy` | Take the client address from `X-Forwarded-For`. Use it only when the relay is reachable through your proxy alone (as in the Compose file); otherwise clients could pick their own address and dodge the per-address limits. |
| `--max-devices`, `--max-conns`, `--max-bps` | Per-Host caps: paired devices (default 64), concurrent device connections (default 64), bytes per second over both directions (default 0 = unlimited). In `srn` mode they cap what SpaceRing's tokens allow; 0 means no extra cap. |
| `--metrics-listen` | Serve `/metrics` on this separate address instead of the public one. |
| `CODEG_RELAY_ACCESS_KEY` | Environment variable: use this access key instead of the generated one. |

## Limits

Fixed by the protocol:

- Per client address: at most 8 connections that have not authenticated yet
  and 60 new connections a minute; 5 failed pairing attempts a minute.
- A device must authenticate within 2 seconds, a Host within 10 seconds.
- A Host has one connection per relay: a new one from the same Host replaces
  the old one.

Per Host, a self-hosted relay is generous by default (64 paired devices). A
Host never needs more devices than that relay allows: Codeg gives each relay
only as many of its devices as fit, most recently used first.

## Health and metrics

- `GET /healthz` → `200 ok`.
- `GET /v1` → `{"protocol":1,"features":[…],"auth":"access-key","version":"…"}`.
  The quickest check that a proxy passes the relay through.
- `GET /metrics` → Prometheus text format: counters and gauges only
  (connections, bytes relayed, refusals by reason). Host ids appear only as an
  8-character hash prefix; nothing identifies a device.

The relay logs to standard output; Host ids in logs are shortened the same
way.

## SpaceRing hosted relay (operators)

`relay.spacering.net` runs this same program in `srn` mode: Hosts sign in
with short-lived tokens that SpaceRing signs (Ed25519, JWS) instead of an
access key, and the token carries the account's limits (devices, concurrent
connections, bandwidth, Hosts per account), so tiers are configured on
SpaceRing, not on the relay.

### Deployment

One VPS with Docker; DNS `relay.spacering.net` → the VPS. Same Compose file,
with the command overridden by `docker-compose.relay.spacering.yml` next to it:

```yaml
services:
  codeg-relay:
    command:
      - serve
      - --listen
      - 0.0.0.0:8080
      - --public-url
      - https://relay.spacering.net
      - --data-dir
      - /data
      - --trust-proxy
      - --auth
      - srn
      - --jwks-url
      - https://spacering.net/.well-known/codeg-relay/jwks.json
      - --issuer
      - https://spacering.net
```

```bash
DOMAIN=relay.spacering.net docker compose \
  -f docker-compose.relay.yml -f docker-compose.relay.spacering.yml up -d
```

Upgrade with `pull` + `up -d` as above. Images are
`ghcr.io/spacering-net/codeg-relay:<version>` (and `latest`); pin a version in
production. The `relay-release.yml` workflow publishes both the image and the
binaries when a `relay-vX.Y.Z` tag that equals the version in
`src-tauri/apps/codeg-relay/Cargo.toml` is pushed; after the very first
release, check in the organisation's package settings that the
`codeg-relay` package is public.

### JWKS

- The relay reads `https://spacering.net/.well-known/codeg-relay/jwks.json`,
  caches it for 10 minutes, and refetches at once (at most once a minute)
  when a token names a key id it does not know.
- If a fetch fails it keeps using the cached keys. If it has none (a relay
  that started while SpaceRing was unreachable), it refuses new Host
  sign-ins until a fetch succeeds; Hosts already online are not affected.
- **Rotating the signing key** (on SpaceRing): publish the new public key in
  the JWKS as the next key at least 1 hour before SpaceRing starts signing
  with it, and keep a retired key in the JWKS until the last token it signed
  has expired, plus 5 minutes. Tokens live at most 15 minutes, so a key can
  be dropped about 20 minutes after it stopped signing.
- A Host removed in the SpaceRing console stops getting tokens; it is cut off
  when its current token expires (at most 15 minutes later).

### Drain on SIGTERM

`docker compose stop` / `up -d` with a new image sends `SIGTERM`. The relay
sends `drain {graceMs: 30000}` to every Host, closes new device connections
with 4503, keeps spliced tunnels for 30 seconds, then exits. Hosts that have
another relay switch to it right away; with a single hosted relay, Hosts and
devices reconnect once the new container is up (a few seconds). Keep
`stop_grace_period` above 30 seconds, or Docker kills the relay mid-drain.

### Monitoring

Scrape `/metrics` (consider [keeping it private](#keeping-metrics-private))
and alert on `/healthz`. In `srn` mode the relay has nothing worth backing
up: everything it knows, Hosts send again when they reconnect, so a restart
or a fresh VPS costs every Host a reconnect and nothing else.
