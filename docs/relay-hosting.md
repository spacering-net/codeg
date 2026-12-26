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
- [Runbook (SpaceRing nodes)](#runbook-spacering-nodes)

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
relay prints the key; the relay stores only its hash. Then
[add the relay in Codeg](#add-the-relay-in-codeg).

The link stays in the container's logs, though, until they rotate (the
Compose file keeps 3 × 10 MB) or the container is recreated. Anyone who can
read `docker compose logs` can read the key. Once you have copied it, drop
it from the logs:

```bash
docker compose -f docker-compose.relay.yml up -d --force-recreate codeg-relay
```

If the logs were shipped or shared anywhere, [rotate the key](#access-key)
instead.

Volumes: `relay-data` holds `relay.json` (the hashed key), `caddy-data` the
certificates. Keep both: without `caddy-data` every restart requests a new
certificate and soon runs into the CA's rate limits.

The Compose file also raises the open-file limit (`ulimits`), caps memory
(`mem_limit`: 256 MB for the relay, 512 MB for Caddy, sized for a 1 GB
machine; Caddy needs several times the relay's memory per connection, see
[Capacity](#capacity)), rotates logs (`logging`) and checks health with
`codeg-relay healthcheck` (the image has no curl). On a bigger machine raise
`mem_limit` together with [`--max-sockets`](#limits).

The relay logs a warning at start that `--trust-proxy` is on while it listens
on a non-loopback address. In this Compose file that is expected: port 8080
is not published, so only Caddy reaches it.

Building the image yourself instead of pulling it: uncomment the `build:`
block in the Compose file (it builds the `relay` target of this repository's
[`Dockerfile`](../Dockerfile)), or `docker build --target relay -t codeg-relay .`.

## Single binary

Each [release](https://github.com/spacering-net/codeg/releases?q=codeg-relay)
(`codeg-relay vX.Y.Z`, tag `relay-vX.Y.Z`) has `codeg-relay-linux-x64.tar.gz`
and `codeg-relay-linux-arm64.tar.gz` with a `.sha256` each. They need glibc
2.35 or newer (Ubuntu 22.04, Debian 12 or later).

```bash
V=0.1.2; ARCH=x64   # or arm64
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
# Every connection is a file descriptor; the relay raises its soft limit
# to this at start.
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
```

```bash
sudo useradd --system --home-dir /var/lib/codeg-relay --shell /usr/sbin/nologin codeg-relay
sudo systemctl daemon-reload
sudo systemctl enable --now codeg-relay
journalctl -u codeg-relay | grep '#key='
```

As with Docker, the link stays in the journal; anyone who can read it can
read the key (`journalctl --rotate && journalctl --vacuum-time=1s` clears it,
or [rotate the key](#access-key)).

Without `--listen` the relay listens on `127.0.0.1:8080`, reachable only
from the same machine, which is what a local reverse proxy needs.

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
        # Tunnels stay open for hours; keepalives (at least every 25 s)
        # keep them well inside these timeouts.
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
contain host ids. The relay uses no cookies; a proxy may strip them
(Caddy: `header_up -Cookie` inside `reverse_proxy`).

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

### One computer per relay address

A browser keeps the pairing of one computer per site, and with your own
relay the site is the relay's address. So in one browser, one relay address
reaches one computer:

- Opening the pairing link of a second computer on a browser that already
  has one saved for this relay asks first: the Shell says which computer is
  saved there and that continuing replaces it. **Cancel** keeps the saved
  pairing untouched. **Continue** pairs the new computer in its place, and
  also turns off the push notifications that browser had from the old one
  (turn them on again in the new computer's Codeg).
- To reach several computers from one browser through your own relays, give
  each computer its own relay, on its own domain name, or use a separate
  browser profile per computer.

The SpaceRing relay does not have this limit: there every computer gets its
own page address, so one browser can keep any number of them.

## What you are trusting

The relay cannot read anything that passes through it. But the browser side
of the encryption, the Shell, is code the browser downloads from the relay's
site. Whoever controls the relay's site could serve a Shell that leaks what
you type into it. So:

- **Trust the operator of the relay you pair through.** For your own relay
  that is you (and whoever can change the machine or the image you run); for
  the SpaceRing relay it is SpaceRing.
- **The computer's Codeg runs on the Shell's site.** The Codeg interface
  loaded through a relay runs on the same site as the Shell and its stored
  device key. Each site keeps a single computer ([one computer per relay
  address](#one-computer-per-relay-address); on SpaceRing each computer has
  its own site), so one computer's Codeg cannot reach the keys of another.
  Pairing someone else's computer still runs their Codeg in your browser:
  prefer a separate browser profile for that.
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
                    [--max-bps N] [--max-sockets N] [--max-preauth N]
                    [--metrics-listen ADDR] [--page-domain DOMAIN]
codeg-relay key rotate --data-dir DIR [--public-url URL]
codeg-relay healthcheck [--url URL]
codeg-relay --version
```

Every option can also be set through an environment variable named
`CODEG_RELAY_` plus the option in upper case with `_` for `-`
(`CODEG_RELAY_PUBLIC_URL`, `CODEG_RELAY_MAX_DEVICES`, …). Logs go to
standard error; set the level with `RUST_LOG` (default `info`).

| Option | Meaning |
|---|---|
| `--listen` | Address and port for plain HTTP. Default `127.0.0.1:8080` (behind a proxy on the same machine); containers pass `0.0.0.0:8080` (the image's default command and the Compose file do). |
| `--public-url` | The `https://` address devices and Hosts use. It is in the access-key link and must match the address users paste into Codeg. |
| `--data-dir` | Where `relay.json` lives (created owner-only, mode 0600). Required in `access-key` mode unless `CODEG_RELAY_ACCESS_KEY` is set. In `srn` mode it keeps the last good SpaceRing keys and region list (`jwks.json`, `regions.json`, also 0600), loaded at start so a restart while SpaceRing is unreachable still admits Hosts. |
| `--auth` | `access-key` (default, self-hosting) or `srn` (SpaceRing's hosted relay; see below). |
| `--jwks-url`, `--issuer` | `srn` mode only: where SpaceRing publishes its signing keys (default `<issuer>/.well-known/codeg-relay/jwks.json`) and the issuer its tokens carry (default `https://spacering.net`). While the relay has no signing keys, or only keys last fetched more than 7 days ago, it refuses new Host logins (close code 1013); see [JWKS](#jwks). |
| `--trust-proxy` | Take the client address from `X-Forwarded-For`. Use it only when the relay is reachable through your proxy alone (as in the Compose file); otherwise clients could pick their own address and dodge the per-address limits. |
| `--max-devices`, `--max-conns`, `--max-bps` | Per-Host caps: paired devices (default 64), concurrent device connections (default 64), bytes per second over both directions (default 0). 0 means no limit, in both modes; in `srn` mode they cap what SpaceRing's tokens allow. |
| `--max-sockets` | WebSocket connections the relay holds open at once, all kinds together (default 4096). Past it new connections get HTTP 503 before the upgrade. Size it to memory and the open-file limit (see [Limits](#limits)). |
| `--max-preauth` | Of those, connections that have not authenticated yet, from all addresses together (default 1024). Past it: HTTP 503. |
| `--metrics-listen` | Serve `/metrics` on this separate address (e.g. `127.0.0.1:9090`). Without it there is no `/metrics` at all; the public address answers 404. |
| `--page-domain` | SpaceRing nodes only: the parent domain of the Hosts' page addresses (`relay.codeg.app`). The Shell's documents (`/`, other HTML pages, `/__relay/sw.js`, `/__relay/manifest.webmanifest`) are then served only for `<hostId>.<region>.<domain>`, and for `<hostId>.<shellDomain>` of every region in the list at `RELAY_REGIONS_URL` whatever its domain (after 0.1.6), and answer 404 under any other name (the node's own, the region entry, a bare IP). Leave it unset when self-hosting. |
| `healthcheck --url` | Fetches the URL (default `http://127.0.0.1:8080/healthz`, `CODEG_RELAY_HEALTHCHECK_URL`) and exits 0 on a 2xx answer, 1 otherwise. For container health checks: the image has no curl. |
| `CODEG_RELAY_ACCESS_KEY` | Environment variable: use this access key instead of the generated one. |
| `RELAY_REGIONS_URL` (`--regions-url`) | Environment variable or flag, SpaceRing nodes only: where to fetch the region list the relay serves at `/__relay/regions` (see [Deploying a node](#deploying-a-node)). Leave it unset when self-hosting; that path then answers 404. |

## Limits

Fixed by the protocol:

- Per client address: at most 8 connections that have not authenticated yet
  and 60 new connections a minute (refused with HTTP 429 before the
  WebSocket upgrade); 5 failed pairing attempts a minute (close code 4429).
  A Host's data connection for a device that is waiting for it is not
  counted, so a busy Host is not slowed down by its own address; one for no
  waiting device is closed at once (4401).
- A device must authenticate within 2 seconds, a Host within 10 seconds.
- A Host has one connection per relay: a new one from the same Host replaces
  the old one.
- If a Host's connection drops unexpectedly, the relay keeps its open
  tunnels for up to 30 seconds, so that the same Codeg can pick them up again
  when it reconnects at once.

Relay-wide, set by options:

- `--max-sockets` (default 4096) open WebSocket connections and, of those,
  `--max-preauth` (default 1024) not yet authenticated. Past either, new
  connections get HTTP 503 before the upgrade, so a flood costs the relay
  almost nothing; Hosts try another relay or try again later. A device
  connection holds two sockets (the device's and the Host's data
  connection), a Host one more for its control connection.
- The relay raises its open-file soft limit to the hard limit at start
  (and logs both). Keep the hard limit well above `--max-sockets`: the
  Compose file and the systemd unit above set 65536.
- A request's headers must arrive within 15 seconds.

Per Host, a self-hosted relay is generous by default (64 paired devices). A
Host never needs more devices than that relay allows: Codeg gives each relay
only as many of its devices as fit, most recently used first.

## Health and metrics

- `GET /healthz` → `200 ok`.
- `GET /v1` → `{"protocol":1,"features":[…],"auth":"access-key","version":"…"}`.
  The quickest check that a proxy passes the relay through.
- `GET /metrics`, only on the `--metrics-listen` address → Prometheus text
  format: counters and gauges only (connections, open sockets against
  `--max-sockets`, bytes relayed, refusals by reason, in `srn` mode the age
  of the signing keys). Host ids appear only as an 8-character hash prefix;
  nothing identifies a device. The public address answers 404.
- `codeg-relay healthcheck` → exit 0 when `/healthz` answers (Docker
  `HEALTHCHECK`).

The relay logs to standard error; Host ids in logs are shortened the same
way.

## SpaceRing hosted relay (operators)

SpaceRing runs this same program in `srn` mode on several machines, the
*nodes*, grouped into *regions*. Hosts sign in with tokens that SpaceRing
signs (Ed25519, JWS, valid for 6 hours) instead of an access key, and the
token carries the account's limits (devices, concurrent connections,
bandwidth, Hosts per account), so tiers are configured on SpaceRing, not on
the relay.

Users pick a region in Codeg and never see nodes. Each Host connects to one
node of its region, picked by an order fixed per Host, and moves to the next
node in that order by itself when its node fails or drains; its devices
follow without pairing again
([protocol §13](relay-protocol.md#13-spacering-regions-and-nodes-informative)).
The examples below use region `kr` (node `kr-1`). A region can also have
its own API entry (`api` other than `https://spacering.net`); those parts
use a region `cn` with `cn.spacering.net`.

By default, everything a browser loads lives under `codeg.app`, a domain
that carries no login and no cookies; SpaceRing's own site and API stay on
`spacering.net`. **Never put a site with cookies or a login on `codeg.app`,
on any other domain used for page addresses (`shellDomain`), or on a name
under them**: every Host's page would share a site with it.

- [Region configuration](#region-configuration)
- [DNS](#dns)
- [Certificates](#certificates)
- [Deploying a node](#deploying-a-node)
- [The region API entry](#the-region-api-entry)
- [Mainland China](#mainland-china)
- [Adding and retiring nodes and regions](#adding-and-retiring-nodes-and-regions)
- [Before a Codeg release](#before-a-codeg-release)
- [JWKS](#jwks)
- [Drain on SIGTERM](#drain-on-sigterm)
- [Monitoring](#monitoring)

### Region configuration

The list of regions and nodes lives on the SpaceRing website (`RELAY_REGIONS`
in its `wrangler.jsonc`), which serves it at
`https://spacering.net/api/client/v1/relay/regions`. Its format and
validation rules are in
[protocol §8.4](relay-protocol.md#84-region-configuration); the website,
Codeg and the nodes all
check them, and each rejects an invalid list whole and keeps the one it had.

- **Increase `rev` on every change.** Codeg never takes a list whose `rev`
  is lower than the one it has.
- **Codeg learns of a change** at its next start (once its SpaceRing link is
  up) and, while running, at its next token (every token answer carries the
  current `regionsRev`; tokens are refreshed about every 5 hours). Nodes
  reload the list every 10 minutes.
- **A node's `url` is exactly its `--public-url`**: Hosts sign in against
  that address.
- **`weight`** (1–100, default 1) sets a node's share of its region's Hosts:
  give a node with twice the capacity weight 2. Changing weights or adding a
  node changes the first node of some Hosts; Hosts already connected stay
  where they are until they next reconnect.
- **Names:** nodes are `<node>.relay.codeg.app`, region entries
  `<region>.relay.codeg.app` (`shellDomain`), Hosts' page addresses
  `<hostId>.<region>.relay.codeg.app`; ids are lowercase, at most 16
  characters, and region and node ids never repeat each other. A region's
  API entry, when it has one, is `<region>.spacering.net`.
- **Other domains:** these names are a convention. A node may be any
  `https` domain, with a port if it is not 443, except `spacering.net` and
  names under it. Codeg up to 0.60.0, Codeg Mobile up to 2.3.0 and nodes up
  to `codeg-relay` 0.1.6 accept only `.relay.codeg.app` and ignore the whole
  list once it names another domain, so update the nodes first and expect
  older apps to stay on the last list they accepted. A pairing code
  scanned with the iPhone's camera opens the Codeg app at once only for page
  addresses (`shellDomain`) under `relay.codeg.app`; under another domain it
  opens the page, whose "Open in the Codeg app" button does. Node names do
  not matter for this. A region may move to page addresses under another
  domain only while its nodes keep serving the old ones: leave
  `--page-domain` at the old domain, since devices paired before keep their
  address. For the same reason, keep a region with page addresses under
  another domain in the list, `retired`, instead of removing it.

### DNS

Every record is **DNS only** (grey cloud, not proxied): the nodes terminate
TLS themselves, and a region exists precisely so that users do not depend on
reaching Cloudflare's network. Users choose their region, so no geo or
per-carrier DNS is needed. In the `codeg.app` zone, for region `kr`:

| Name | Record | Used for |
|---|---|---|
| `kr.relay.codeg.app` | `A` (and `AAAA`) for every node of the region | Region entry: Codeg's latency probe (`/v1/ping`) |
| `*.kr.relay.codeg.app` | the same addresses, wildcard | Hosts' page addresses `<hostId>.kr.relay.codeg.app`: the Shell |
| `kr-1.relay.codeg.app` | `A` (and `AAAA`) for that node only, one record per node | The node itself: Host control and data connections, device tunnels |

And in the `spacering.net` zone, only for a region with an API entry:

| Name | Record | Used for |
|---|---|---|
| `cn.spacering.net` | `A` (and `AAAA`) for every node of the region | The region's API entry |

Keep the TTL short (300 s or less) on the `codeg.app` records, so that
replacing a node's machine takes effect quickly
([runbook](#a-node-fails-or-its-machine-is-replaced)).

No DNS health checks are needed. Any node of the region can serve the entry
and the pages: a browser that cannot reach the first address tries the
next, and an installed Shell works from its offline cache. Device tunnels go
to node names directly, and a device tries the next node when one does not
answer.

### Certificates

Each node holds certificates for:

- its own name (`kr-1.relay.codeg.app`) and its region entry
  (`kr.relay.codeg.app`), named one by one: a shared `*.relay.codeg.app`
  would be the same set of names on every node and run into the weekly limit
  below once a sixth node is set up;
- `*.<region>.relay.codeg.app`: the page addresses of its region, plus
  those of any retired region it keeps serving;
- `<region>.spacering.net`, when its region has an API entry.

Wildcard certificates can only be issued with the DNS-01 challenge; Caddy
does it, built with the Cloudflare DNS plugin (as in
[Deploying a node](#deploying-a-node)). The API entry is a single name, so
Caddy gets it with its default HTTP challenge, and the node needs no
credentials for `spacering.net` at all.

The node's Cloudflare API token needs **Zone → Zone → Read** and **Zone →
DNS → Edit**, both limited to the **`codeg.app` zone** (Caddy's plugin looks
the zone up first), with client IP filtering set to the nodes' addresses.
Keep it in the node's `.env`, out of the repository. A leaked token can then
change `codeg.app` records only, from a node's address only.

Let's Encrypt issues at most **5 certificates a week for the same set of
names**. Caddy keeps its certificates in the `caddy-data` volume: keep that
volume across upgrades and copy it to a replacement machine, or every fresh
start spends one of the five.

### Deploying a node

One VPS with Docker per node. Next to `docker-compose.relay.yml`, put:

`caddy/Dockerfile`, Caddy with the Cloudflare DNS plugin, both pinned (a
fresh build must not pick up a new Caddy or plugin unnoticed; bump them
deliberately and check a node after):

```dockerfile
FROM caddy:2.11.9-builder AS builder
RUN xcaddy build --with github.com/caddy-dns/cloudflare@v0.2.4

FROM caddy:2.11.9
COPY --from=builder /usr/bin/caddy /usr/bin/caddy
```

`Caddyfile`, here for node `kr-1` of region `kr`:

```caddyfile
# The node itself (kr-1.relay.codeg.app), the region entry
# (kr.relay.codeg.app) and the page addresses of the region. No `log`
# directive anywhere: relay paths name host ids.
kr-1.relay.codeg.app, kr.relay.codeg.app, *.kr.relay.codeg.app {
	tls {
		dns cloudflare {env.CLOUDFLARE_API_TOKEN}
	}
	# Browsers use HTTPS for these names (and below them) from then on.
	header Strict-Transport-Security "max-age=31536000; includeSubDomains"
	reverse_proxy codeg-relay:8080 {
		# The relay uses no cookies; none set by a page reach it.
		header_up -Cookie
		# A Caddy reload keeps open WebSockets (tunnels) for up to
		# 5 minutes instead of cutting them all at once.
		stream_close_delay 5m
	}
}
```

For a region with an API entry (`cn`), add a second site (its certificate
comes through the HTTP challenge; no `tls` block):

```caddyfile
# The region's API entry: forwards the relay API, nothing else, to the
# main site. Requests here carry SpaceRing sign-in tokens in
# Authorization: never add a `log` directive.
cn.spacering.net {
	header Strict-Transport-Security "max-age=31536000"
	handle /api/client/v1/relay/* {
		reverse_proxy https://spacering.net {
			header_up Host spacering.net
		}
	}
	handle {
		respond 404
	}
}
```

`docker-compose.relay.spacering.yml`:

```yaml
services:
  codeg-relay:
    # Pin the version, and better its digest (`docker buildx imagetools
    # inspect ghcr.io/spacering-net/codeg-relay:0.1.2` shows it).
    image: ghcr.io/spacering-net/codeg-relay:0.1.2
    command:
      - serve
      - --listen
      - 0.0.0.0:8080
      - --public-url
      - https://${DOMAIN}
      - --data-dir
      - /data
      - --trust-proxy
      - --auth
      - srn
      - --jwks-url
      - https://spacering.net/.well-known/codeg-relay/jwks.json
      - --issuer
      - https://spacering.net
      # The Shell only on Hosts' page addresses; the node's own name and
      # the region entry answer 404 for pages.
      - --page-domain
      - relay.codeg.app
      # Metrics on their own port, published to this machine's loopback
      # only (below).
      - --metrics-listen
      - 0.0.0.0:9090
      # Below what Caddy and the kernel hold on a 1 GB node (see Capacity),
      # so a full node answers 503 instead of timing out.
      - --max-sockets
      - "3000"
    ports:
      - "127.0.0.1:9090:9090"
    environment:
      # Served to devices at /__relay/regions, their last resort for finding
      # a Host on a node outside their list. Straight from the main site, not
      # through a region entry.
      - RELAY_REGIONS_URL=https://spacering.net/api/client/v1/relay/regions
  caddy:
    build: ./caddy
    image: codeg-relay-caddy:local
    command: [caddy, run, --config, /etc/caddy/Caddyfile, --adapter, caddyfile]
    environment:
      - CLOUDFLARE_API_TOKEN=${CLOUDFLARE_API_TOKEN:?set CLOUDFLARE_API_TOKEN}
    volumes:
      - ./Caddyfile:/etc/caddy/Caddyfile:ro
```

`.env`, with the node's own name (its `url` in the region configuration):

```bash
DOMAIN=kr-1.relay.codeg.app
CLOUDFLARE_API_TOKEN=…   # codeg.app zone only, see Certificates
```

```bash
docker compose -f docker-compose.relay.yml -f docker-compose.relay.spacering.yml up -d --build
```

Then run the [verification checklist](#verification-checklist).

Upgrade by changing the pinned version, then `up -d --build` as above (see
[Upgrading a node](#upgrading-a-node)). Images are
`ghcr.io/spacering-net/codeg-relay:<version>` (and `latest`). Upgrade all
nodes in the same period. The `relay-release.yml` workflow publishes both
the image and the binaries when a `relay-vX.Y.Z` tag that equals the
version in `src-tauri/apps/codeg-relay/Cargo.toml` is pushed; after the very
first release, check in the organisation's package settings that the
`codeg-relay` package is public.

### The region API entry

In some networks, mainland China in particular, `spacering.net` (behind
Cloudflare) may be unreachable. Codeg then still needs to register the
computer once and to fetch a relay token about every 5 hours. For a region
whose `api` is `https://<region>.spacering.net`, Codeg sends its three relay
requests (`relay/hosts`, `relay/token`, `relay/regions`) there first, and to
`https://spacering.net` only when that fails. The region's nodes forward them
(the second Caddyfile site above):

- **Only `/api/client/v1/relay/*`** goes to `https://spacering.net`, with
  `Host: spacering.net`; every other path answers 404. Sign-in pages and
  every other SpaceRing request stay on the main site.
- **No logging of bodies or `Authorization`.** These requests carry the
  user's SpaceRing sign-in token, and the node terminates TLS, so it sees it.
  Caddy keeps no access log unless a site asks for one; do not add one, and
  do not put anything in front of it that records requests.
- The website then sees the node's address, not the user's. It limits these
  three requests per account or Host rather than per address, and must not
  challenge the nodes' addresses (Cloudflare WAF and bot rules) on this
  path.

### Mainland China

- A node inside mainland China needs an ICP filing (备案) for the names it
  serves; nodes in Hong Kong or abroad do not. Start a `cn` region with
  Hong Kong nodes.
- **Test before a region or node goes live.** From several mainland
  networks (China Telecom, China Unicom, China Mobile), using multi-location
  tools such as ITDOG or 17CE, check DNS resolution and HTTPS access for
  `cn.relay.codeg.app`, a page address such as
  `aaaaaaaaaaaaaaaaaaaaaaaaaa.cn.relay.codeg.app`, every node name
  (`cn-1.relay.codeg.app`) and `cn.spacering.net`. Cloudflare's
  authoritative DNS usually resolves from the mainland; confirm it does.
  Only then publish the region.

### Adding and retiring nodes and regions

Names you stop using stay SpaceRing's: never point them at a machine
SpaceRing does not run.

**Adding a node**

1. Deploy it and check it as in [Deploying a node](#deploying-a-node).
2. DNS: its own record, and its address added to the region entry, the
   page wildcard and, if any, the API entry.
3. Add it to the region configuration and increase `rev`.

**Retiring a node**

1. Remove it from the region configuration and increase `rev`. Remove its
   address from the region's shared records (region entry, page wildcard,
   API entry).
2. Wait at least 6 hours: each online Host notices the new list at its next
   token refresh (about every 5 hours) and moves off the node by itself. In
   a hurry, go straight to step 3.
3. Stop the relay alone (`docker compose … stop codeg-relay`, not Caddy,
   which has to keep passing the drain through), which drains: the Hosts
   still on it move to their next node at once, their open tunnels stay 30
   seconds, and devices resume on the new node without pairing again.
4. Delete its own DNS record.

**Retiring a region**

1. Mark it `"retired": true` and increase `rev`. It is no longer offered;
   Codeg asks users still on it to pick another region and keeps working
   meanwhile. Devices follow their computer to the new region by themselves.
2. Some weeks later, remove it from the configuration and increase `rev`.
   Codeg still on it stops using SpaceRing until its user picks a region.
3. Keep the region's entry and page addresses **for good**:
   `<region>.relay.codeg.app` and `*.<region>.relay.codeg.app`
   point at any node still running, whose certificate (Caddy site) includes
   `*.<region>.relay.codeg.app`. Devices paired in that region keep
   that page address, and need it to load the Shell again when the browser
   has dropped its cache.

### Before a Codeg release

Codeg ships a copy of the region configuration, used until it fetches a
newer one (and the only one it has if it never reaches SpaceRing). Before
every release, replace it with production's:

```bash
curl -fsS https://spacering.net/api/client/v1/relay/regions \
  -o src-tauri/src/relay/srn_regions.json
```

A unit test checks that the built-in copy passes validation. Never edit
`rev` by hand: a built-in copy with a `rev` above production's would make
that Codeg ignore every production list until production's `rev` passed it.

### JWKS

- The relay reads `https://spacering.net/.well-known/codeg-relay/jwks.json`
  at start and every 10 minutes, and refetches at once (at most once a
  minute) when a token names a key id it does not know.
- Each good copy is kept in `<data>/jwks.json` with the time it was
  fetched, and loaded at start. If a fetch fails the relay keeps using the
  keys it has, from this process or from that file, so a node restarted
  while SpaceRing is unreachable still admits Hosts.
- **Keys go stale after 7 days.** When the last successful fetch is more
  than 7 days old, or the relay has no keys at all, it refuses new Host
  sign-ins (close code 1013, "try again later") until a fetch succeeds;
  Hosts already online and their token refreshes are not affected. The
  gauge `codeg_relay_jwks_age_seconds` shows the age; alert well before
  7 days.
- **Rotating the signing key** (on SpaceRing): publish the new public key in
  the JWKS as the next key at least 1 hour before SpaceRing starts signing
  with it, and keep a retired key in the JWKS until the last token it signed
  has expired, plus 5 minutes. Tokens live at most 6 hours, so a key can
  be dropped about 6 hours 5 minutes after it stopped signing.
- **A key that leaves the JWKS cuts its Hosts off.** At the first refresh
  that no longer lists a key id (within 10 minutes), every node closes the
  sessions of Hosts that signed in with a token from that key (error
  `bad_token`, close code 4401), and ends their kept tunnels. Hosts in good
  standing fetch a new token by themselves and reconnect. An empty JWKS is
  taken for a broken publish, not a withdrawal of every key: it stops new
  sign-ins but disconnects nobody, and Hosts online keep refreshing their
  tokens against the last keys that were not empty.
- A Host removed in the SpaceRing console stops getting tokens; it is cut off
  when its current token expires (at most 6 hours later). Plan changes take
  effect at the Host's next token, also at most 6 hours later; turning the
  SpaceRing relay off and on again in Codeg fetches one at once.
- **Cutting a Host off at once** (abuse only): remove it on SpaceRing, start
  signing with a new key and drop the old key from the JWKS right away.
  Within 10 minutes every node disconnects the Hosts whose token the old key
  signed; Hosts in good standing fetch a new token by themselves, the
  removed one gets none. No node restart is needed. Every Host reconnects
  once, so keep this for emergencies.

### Drain on SIGTERM

`docker compose stop codeg-relay` / `up -d` with a new image sends `SIGTERM`.
The relay sends `drain {graceMs: 30000}` to every Host, closes new device
connections with 4503, keeps spliced tunnels for 30 seconds, then exits.
Hosts move to the next node of their region right away (they skip the
draining node for at least 2 minutes), and devices resume there. In a region
with a single node, Hosts try the node again every few seconds instead, so
devices there are back once the new relay is up (the 30-second drain plus the
restart). Stop the relay
alone: a plain `docker compose stop` stops Caddy first, which cuts the
tunnels and may cut the `drain` before it reaches the Hosts. Keep
`stop_grace_period` above 30 seconds, or Docker kills the relay mid-drain.

### Monitoring

On each node, `/metrics` is at `http://127.0.0.1:9090/metrics` (the
`--metrics-listen` port, published to the machine's loopback only); scrape
it from there (a Prometheus agent on the node, or over SSH). The public
names answer 404 for it. Alert on:

- `/healthz` of every node and `/v1/ping` of every region entry;
- `/__relay/regions` answering 200 on every node (a 404 means the node never
  got the region list, and devices lose their last resort for finding a Host
  outside their list);
- `codeg_relay_sockets` approaching `codeg_relay_sockets_max`, and
  `codeg_relay_rate_limited_total{scope="max_sockets"}` or
  `{scope="max_preauth"}` rising (the node turns connections away);
- `codeg_relay_jwks_age_seconds` above a day (SpaceRing's JWKS unreachable
  from the node; new sign-ins stop after 7 days);
- the container's health (`docker inspect --format '{{.State.Health.Status}}'`)
  and restarts (memory limit reached).

In `srn` mode the relay keeps nothing that needs a backup: everything it
knows about Hosts, they send again when they reconnect. `relay-data` only
holds the last JWKS and region list, which let a restart admit Hosts while
SpaceRing is unreachable; keep the volume, but a fresh one is fetched again
at start.

## Runbook (SpaceRing nodes)

Every region has at least two nodes (`kr-1`/`kr-2`/`kr-3`,
`jp-1`/`jp-2`, `us-1`/`us-2`, `de-1`/`de-2`). A node that goes down
moves its Hosts to another node of the region (§13.2 of the protocol: 10
s without `ready`, then the next node in their order); their devices
follow through their relay lists. Remove a dead node's address from the
region entry and the page wildcard so that browsers stop trying it.

### Verification checklist

After deploying, replacing or upgrading a node (here `kr-1` in `kr`):

```bash
N=kr-1.relay.codeg.app; R=kr.relay.codeg.app
P=aaaaaaaaaaaaaaaaaaaaaaaaaa.$R            # any page address
curl -fsS https://$N/v1                    # "auth":"srn", the expected "version"
curl -s -o /dev/null -w '%{http_code}\n' https://$R/v1/ping        # 204
curl -fsS https://$N/__relay/regions | head -c 80; echo           # the region list
curl -s -H 'Accept: text/html' -o /dev/null -w '%{http_code} %{content_type}\n' https://$P/   # 200 text/html
curl -s -o /dev/null -w '%{http_code}\n' https://$N/               # 404 (no Shell on the node name)
curl -s -o /dev/null -w '%{http_code}\n' https://$R/               # 404 (nor on the region entry)
curl -s -o /dev/null -w '%{http_code}\n' https://$N/metrics        # 404
curl -sI https://$P/ | grep -i strict-transport-security          # max-age=31536000; includeSubDomains
docker compose -f docker-compose.relay.yml ps          # codeg-relay "healthy"
curl -fsS http://127.0.0.1:9090/metrics | grep -E 'codeg_relay_(sockets_max|jwks_age_seconds)'   # on the node
```

For a region with an API entry, also:

```bash
curl -s -o /dev/null -w '%{http_code}\n' https://cn.spacering.net/api/client/v1/relay/regions  # 200
curl -s -o /dev/null -w '%{http_code}\n' https://cn.spacering.net/   # 404
```

Then pair a real device through the region and open Codeg on it.

### A node fails or its machine is replaced

1. **Bring up the new machine** as in [Deploying a node](#deploying-a-node):
   Docker, `docker-compose.relay.yml`, `docker-compose.relay.spacering.yml`,
   `caddy/Dockerfile`, `Caddyfile` and `.env` (`DOMAIN` is the node's name,
   unchanged; `CLOUDFLARE_API_TOKEN` the `codeg.app` token, whose IP filter
   must now include the new address).
2. **Certificates:** copy the old machine's `caddy-data` volume if it is
   still readable (`docker run --rm -v <project>_caddy-data:/d -v "$PWD":/o
   alpine tar czf /o/caddy-data.tgz -C /d .`, then the reverse on the new
   machine). If it is lost, Caddy requests new certificates: that is one of
   Let's Encrypt's 5 a week for the same names, so do not rebuild a node in
   a loop; test a new setup with Caddy's `acme_ca
   https://acme-staging-v02.api.letsencrypt.org/directory` global option
   first, then remove it.
3. **`relay-data`:** copying it is optional (it holds the last JWKS and
   region list); without it the node fetches both at start, which needs
   SpaceRing up.
4. **DNS:** point the node's own record (`kr-1.relay.codeg.app`), and its
   address in the region entry, the page wildcard and the API entry if any,
   at the new machine. With a 300 s TTL, clients follow within minutes.
5. Run the [verification checklist](#verification-checklist), then shut the
   old machine down for good (if it comes back with the old DNS still
   cached somewhere, it must not hold a working Cloudflare token: revoke and
   reissue the token if the old machine is not under your control).

Hosts reconnect by themselves; nothing has to be done in Codeg or on
SpaceRing. The node's `url` is unchanged, so the region configuration stays
as it is.

### A signing key leaked

The leaked key can sign tokens for any Host with any limits until relays
stop trusting it.

1. On SpaceRing: generate a new key, publish it in the JWKS, start signing
   with it, and **remove the leaked key from the JWKS at once** (skip the
   usual 1 hour overlap).
2. Within 10 minutes (the JWKS refresh) every node refuses tokens from the
   leaked key and disconnects the Hosts signed in with one (4401); genuine
   Hosts fetch a new token and reconnect. To be sure without waiting,
   restart the relays one region at a time
   (`docker compose … restart codeg-relay`): a restarted relay fetches the
   JWKS before admitting anyone.
3. Check on each node: `docker compose … logs codeg-relay | grep withdrawn`
   shows how many Hosts were disconnected, and a token signed with the old
   key id is refused.

### Upgrading a node

1. Change the pinned image (version and digest) in
   `docker-compose.relay.spacering.yml`.
2. `docker compose -f docker-compose.relay.yml -f
   docker-compose.relay.spacering.yml pull codeg-relay`, then `up -d`
   (or `up -d --build` when the Caddy build changed too). Compose recreates
   the relay alone: it drains for 30 seconds ([Drain on SIGTERM](#drain-on-sigterm)),
   then the new version starts. Caddy keeps running; when only the Caddyfile
   changed, `docker compose … exec caddy caddy reload --config
   /etc/caddy/Caddyfile` keeps open tunnels for up to 5 minutes
   (`stream_close_delay`).
3. Run the [verification checklist](#verification-checklist).
4. One node at a time; in a single-node region its devices are away for the
   drain plus the restart, so prefer a quiet hour.

### SpaceRing is down

- **Do not restart nodes while SpaceRing is unreachable** unless you have
  to. Hosts online stay online; Hosts reconnecting are admitted with the
  keys the node holds.
- From relay 0.1.2 a restart is survivable: the node loads the last JWKS
  and region list from `relay-data` and admits Hosts with keys up to 7 days
  old. Never `docker compose down -v` (it deletes that volume) and never
  start a node on a fresh volume while SpaceRing is down: with no keys it
  refuses every sign-in (1013) until SpaceRing is back.
- Codeg itself cannot fetch new tokens meanwhile; tokens last 6 hours, so a
  longer outage takes Hosts offline one by one regardless of the relays.

### Capacity

Measured on a SpaceRing node (1 vCPU, 1 GB RAM with swap, relay 0.1.3
behind Caddy 2.11.9) with synthetic Hosts and devices over the real TLS
path. A device connection holds two relay sockets and two WebSockets
proxied by Caddy.

- The relay needs about 21 KB per socket (83 MiB at 3828 sockets) and a few
  percent of the CPU. It is not what runs out.
- Caddy needs about 80–120 KB per proxied WebSocket. With the old 256 MB
  limit it was full at about 1200 device connections and then paged to swap
  at high CPU.
- The kernel's connection tracking table is the hard ceiling: a 1 GB VM
  defaults to `nf_conntrack_max = 7680`, and Caddy's container uses two
  entries per proxied WebSocket. At about 1900 device connections (3800
  relay sockets, below the relay's own cap) the kernel dropped new packets:
  new clients got Caddy `502`s and timeouts instead of the relay's `503`.
  Established tunnels kept working.
- A Host's own limits refuse cleanly (close code 4413).

So every SpaceRing node runs with:

```bash
# conntrack: the module at boot, then the larger table
echo nf_conntrack > /etc/modules-load.d/codeg-relay.conf
echo 'net.netfilter.nf_conntrack_max = 65536' > /etc/sysctl.d/90-codeg-relay.conf
sysctl -w net.netfilter.nf_conntrack_max=65536
```

the Compose memory split (relay `256m`, Caddy `512m`) and `--max-sockets
3000`: about 1500 concurrent device connections per 1 GB node, with the
relay answering `503` at the cap. Watch `codeg_relay_sockets` against
`codeg_relay_sockets_max`, Caddy's container memory and swap, and
`nf_conntrack: table full` in the kernel log. Scale by adding a node to the
region (raise `weight` for a bigger machine) rather than raising the caps
past what memory and conntrack allow; load-test before raising them.
