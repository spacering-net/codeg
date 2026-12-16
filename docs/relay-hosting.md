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
| `RELAY_REGIONS_URL` (`--regions-url`) | Environment variable or flag, SpaceRing nodes only: where to fetch the region list the relay serves at `/__relay/regions` (see [Deploying a node](#deploying-a-node)). Leave it unset when self-hosting; that path then answers 404. |

## Limits

Fixed by the protocol:

- Per client address: at most 8 connections that have not authenticated yet
  and 60 new connections a minute; 5 failed pairing attempts a minute.
- A device must authenticate within 2 seconds, a Host within 10 seconds.
- A Host has one connection per relay: a new one from the same Host replaces
  the old one.
- If a Host's connection drops unexpectedly, the relay keeps its open
  tunnels for up to 30 seconds, so that the same Codeg can pick them up again
  when it reconnects at once.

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
The examples below use the
regions `cn` (nodes `cn-1`, `cn-2`, with its own API entry) and `jp` (node
`jp-1`).

- [Region configuration](#region-configuration)
- [DNS](#dns)
- [Certificates](#certificates)
- [Deploying a node](#deploying-a-node)
- [The region API entry](#the-region-api-entry)
- [Mainland China](#mainland-china)
- [Adding and retiring nodes and regions](#adding-and-retiring-nodes-and-regions)
- [Moving `relay.spacering.net` to `jp-1.relay.spacering.net`](#moving-relayspaceringnet-to-jp-1relayspaceringnet)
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
- **Names:** nodes are `<node>.relay.spacering.net`, region entries
  `<region>.relay.spacering.net` (`shellDomain`), Hosts' page addresses
  `<hostId>.<region>.relay.spacering.net`; ids are lowercase, at most 16
  characters, and region and node ids never repeat each other.

### DNS

Every record is in Cloudflare and **DNS only** (grey cloud, not proxied): the
nodes terminate TLS themselves, and a region exists precisely so that users
do not depend on reaching Cloudflare's network. Users choose their region,
so no geo or per-carrier DNS is needed. For region `cn`:

| Name | Record | Used for |
|---|---|---|
| `cn.relay.spacering.net` | `A` (and `AAAA`) for every node of the region | Region entry: Codeg's latency probe, the Shell page |
| `*.cn.relay.spacering.net` | the same addresses, wildcard | Hosts' page addresses `<hostId>.cn.relay.spacering.net` |
| `cn-1.relay.spacering.net` | `A` (and `AAAA`) for that node only, one record per node | The node itself: Host control and data connections, device tunnels |
| `cn.spacering.net` | `A` (and `AAAA`) for every node of the region | The region's API entry; only for regions whose `api` is not `https://spacering.net` |

No DNS health checks are needed. Any node of the region can serve the entry
and the pages: a browser that cannot reach the first address tries the
next, and an installed Shell works from its offline cache. Device tunnels go
to node names directly, and a device tries the next node when one does not
answer.

### Certificates

Each node holds certificates for:

- `*.relay.spacering.net`: its own name and the region entries;
- `*.<region>.relay.spacering.net`: the page addresses of its region, plus
  those of any retired region it keeps serving;
- `<region>.spacering.net`, when its region has an API entry.

Wildcard certificates can only be issued with the DNS-01 challenge. Either
let Caddy do it, built with the Cloudflare DNS plugin (as in
[Deploying a node](#deploying-a-node)), or issue them with
[acme.sh](https://github.com/acmesh-official/acme.sh) and give the files to
the proxy:

```bash
export CF_Token=…   # Cloudflare API token
acme.sh --issue --dns dns_cf \
  -d '*.relay.spacering.net' -d '*.cn.relay.spacering.net' -d cn.spacering.net
```

The Cloudflare API token needs only **Zone → DNS → Edit** on the
`spacering.net` zone. Keep it in the node's environment, out of the
repository. The relay does not look at the `Host` header, so it needs no
change for any of these names.

### Deploying a node

One VPS with Docker per node. Next to `docker-compose.relay.yml`, put:

`caddy/Dockerfile`, Caddy with the Cloudflare DNS plugin:

```dockerfile
FROM caddy:2-builder AS builder
RUN xcaddy build --with github.com/caddy-dns/cloudflare

FROM caddy:2
COPY --from=builder /usr/bin/caddy /usr/bin/caddy
```

`Caddyfile`, here for node `cn-1` of region `cn`:

```caddyfile
{
	acme_dns cloudflare {env.CLOUDFLARE_API_TOKEN}
}

# The node itself (cn-1.relay.spacering.net), the region entry
# (cn.relay.spacering.net) and the page addresses of the region.
*.relay.spacering.net, *.cn.relay.spacering.net {
	@metrics path /metrics
	respond @metrics 404
	reverse_proxy codeg-relay:8080
}

# The region's API entry: forwards the relay API, nothing else, to the
# main site. No `log` directive anywhere: requests here carry SpaceRing
# sign-in tokens in Authorization, and relay paths name host ids.
cn.spacering.net {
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

For a region without an API entry (`jp`, whose `api` is
`https://spacering.net`), leave out the second block and use
`*.relay.spacering.net, *.jp.relay.spacering.net` in the first.

`docker-compose.relay.spacering.yml`:

```yaml
services:
  codeg-relay:
    image: ghcr.io/spacering-net/codeg-relay:0.1.0   # pin a version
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
DOMAIN=cn-1.relay.spacering.net
CLOUDFLARE_API_TOKEN=…
```

```bash
docker compose -f docker-compose.relay.yml -f docker-compose.relay.spacering.yml up -d --build
```

Check it from outside:

```bash
curl -fsS https://cn-1.relay.spacering.net/v1                  # "auth":"srn"
curl -fsS -o /dev/null -w '%{http_code}\n' https://cn.relay.spacering.net/v1/ping   # 204
curl -fsS https://cn-1.relay.spacering.net/__relay/regions     # the region list
curl -s -o /dev/null -w '%{http_code}\n' https://cn.spacering.net/api/client/v1/relay/regions  # 200
curl -s -o /dev/null -w '%{http_code}\n' https://cn.spacering.net/   # 404
```

Upgrade by changing the pinned version, then `up -d --build` as above
(Caddy is rebuilt from `caddy:2`). Images are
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
(the second block of the Caddyfile above):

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
  serves; nodes in Hong Kong or abroad do not. Start the `cn` region with
  Hong Kong nodes.
- **Test before a region or node goes live.** From several mainland
  networks (China Telecom, China Unicom, China Mobile), using multi-location
  tools such as ITDOG or 17CE, check DNS resolution and HTTPS access for
  `cn.relay.spacering.net`, a page address such as
  `abcdefghijklmnopqrstuvwxyz.cn.relay.spacering.net`, every node name
  (`cn-1.relay.spacering.net`) and `cn.spacering.net`. Cloudflare's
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
   `<region>.relay.spacering.net` and `*.<region>.relay.spacering.net`
   point at any node still running, whose certificate (Caddy site) includes
   `*.<region>.relay.spacering.net`. Devices paired in that region keep
   that page address, and need it to load the Shell again when the browser
   has dropped its cache.

### Moving `relay.spacering.net` to `jp-1.relay.spacering.net`

The node that ran during testing as `relay.spacering.net` becomes node `jp-1`
of region `jp`:

1. DNS (DNS only): `jp-1.relay.spacering.net`, `jp.relay.spacering.net` and
   `*.jp.relay.spacering.net` → its address.
2. Redeploy it as in [Deploying a node](#deploying-a-node) with
   `DOMAIN=jp-1.relay.spacering.net` and the `jp` Caddyfile.
3. Publish the region configuration with region `jp` (`api`
   `https://spacering.net`, `shellDomain` `jp.relay.spacering.net`, node
   `jp-1`), and update Codeg's built-in copy
   ([Before a Codeg release](#before-a-codeg-release)).
4. Delete the `relay.spacering.net` record. That name is now the parent of
   every node and page address and never a node itself. Devices paired
   through it during testing have to pair again.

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

- The relay reads `https://spacering.net/.well-known/codeg-relay/jwks.json`,
  caches it for 10 minutes, and refetches at once (at most once a minute)
  when a token names a key id it does not know.
- If a fetch fails it keeps using the cached keys. If it has none (a relay
  that started while SpaceRing was unreachable), it refuses new Host
  sign-ins until a fetch succeeds; Hosts already online are not affected.
- **Rotating the signing key** (on SpaceRing): publish the new public key in
  the JWKS as the next key at least 1 hour before SpaceRing starts signing
  with it, and keep a retired key in the JWKS until the last token it signed
  has expired, plus 5 minutes. Tokens live at most 6 hours, so a key can
  be dropped about 6 hours 5 minutes after it stopped signing.
- A Host removed in the SpaceRing console stops getting tokens; it is cut off
  when its current token expires (at most 6 hours later). Plan changes take
  effect at the Host's next token, also at most 6 hours later; turning the
  SpaceRing relay off and on again in Codeg fetches one at once.
- **Cutting a Host off at once** (abuse only): remove it on SpaceRing, start
  signing with a new key and drop the old key from the JWKS right away, then
  restart the nodes. Every Host's current token is then refused (4401);
  Hosts in good standing fetch a new token by themselves, the removed one
  gets none. Every Host reconnects once, so keep this for emergencies.

### Drain on SIGTERM

`docker compose stop codeg-relay` / `up -d` with a new image sends `SIGTERM`.
The relay sends `drain {graceMs: 30000}` to every Host, closes new device
connections with 4503, keeps spliced tunnels for 30 seconds, then exits.
Hosts move to the next node of their region right away (they skip the
draining node for at least 2 minutes), and devices resume there. In a region
with a single node, Hosts wait out those 2 minutes before they dial the node
again, so devices there are offline for about 2 minutes. Stop the relay
alone: a plain `docker compose stop` stops Caddy first, which cuts the
tunnels and may cut the `drain` before it reaches the Hosts. Keep
`stop_grace_period` above 30 seconds, or Docker kills the relay mid-drain.

### Monitoring

Scrape `/metrics` (the Caddyfile above keeps it off the public names; serve
it with `--metrics-listen` on a private address) and alert on `/healthz` of
every node, on `/v1/ping` of every region entry, and on
`/__relay/regions` answering 200 on every node (a 404 means the node never
got the region list, and devices lose their last resort for finding a Host
outside their list). In `srn` mode the relay has nothing worth backing
up: everything it knows, Hosts send again when they reconnect, so a restart
or a fresh VPS costs every Host a reconnect and nothing else.
