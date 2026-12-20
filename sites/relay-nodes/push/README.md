# The push gateway on the relay nodes: `codeg-push`

`push.codeg.app` forwards notifications from Codeg computers to the Codeg
app on phones, through APNs (iPhone) and FCM (Android). It runs as one more
container on each SpaceRing relay node (kr-1, jp-1, us-1), behind the node's
existing Caddy ([relay hosting guide](../../../docs/relay-hosting.md#deploying-a-node)).

- **Stateless.** A phone trades its APNs device token or FCM installation id
  for a *handle*, the token sealed (XChaCha20-Poly1305) under the gateway's
  handle key. There is no database and no volume; the nodes share only the
  key file, so any node serves any handle.
- **Sees no content.** Computers encrypt every notification for the phone
  (RFC 8291); the gateway only forwards the ciphertext.
- **Logs nothing personal.** No token, handle, ciphertext or client address
  in its logs; Caddy keeps no access log for it.
- **Not self-hostable.** Only Codeg's own APNs key and Firebase project can
  reach the official app, so there is no user-facing compose file.

## API (what computers and phones call)

| Request | Answer |
|---|---|
| `POST /v1/register` `{"platform":"apns","env":"production"\|"sandbox","token":"<hex>"}` or `{"platform":"fcm","token":"<FID>"}` | `200 {"handle":"h1.…"}`, `400 {"error":"bad_token"}` / `{"error":"bad_request"}`, `429` + `Retry-After` |
| `POST /v1/send` `{"handle","body":"<base64url aes128gcm>","ttl":0–86400,"urgent":bool,"topic":"<≤32 base64url>"}` | see below |

`/v1/send` answers:

| Answer | When |
|---|---|
| `201 {}` | APNs or FCM took it |
| `410 {"error":"gone"}` | the platform confirmed the token is gone: APNs 410 (`Unregistered`, `ExpiredToken`), FCM 404 `UNREGISTERED` |
| `410 {"error":"handle_invalid"}` | the handle does not open (unknown or removed key, tampered, not a handle) |
| `429 {"error":"rate_limited"}` + `Retry-After` | the gateway's limits, APNs 429, FCM 429 |
| `502 {"error":"upstream_config"}` + `Retry-After` | refused for something that may be **ours**: APNs 403 and every other APNs 4xx (`BadDeviceToken` included: it is also what a token of the other environment gets), FCM 401/403/400 and 404 without `UNREGISTERED` |
| `502 {"error":"upstream"}` + `Retry-After` | another 5xx, a network error, a timeout |
| `503 {"error":"unavailable"}` + `Retry-After` | APNs/FCM 503, the platform not configured, no FCM access token |
| `503 {"error":"busy"}` + `Retry-After` | 256 upstream requests already in flight on this node |
| `400 {"error":"bad_request"}`, `413 {"error":"too_large"}` | malformed request; ciphertext over 2048 bytes or a body over 4 KiB |

Configuration problems never come back as 4xx: a computer drops a
subscription on 401/403/404/410, and must not because our key, topic or
project is wrong. They are counted as `push_send_total{outcome="upstream_config"}`.
After APNs `ExpiredProviderToken` or an FCM 401 the gateway renews its
credential and sends once more; it retries nothing else (the computer does).

Limits, per node (three nodes: three times these): register 30 at once then
one a minute per client address (IPv6 by /64); send 30 at once then one
every 2 s per handle, and 120 at once then four a second per address.

## Secrets

Three files, none in the repository, each also kept in the password
manager:

| File | What | Where it comes from |
|---|---|---|
| `apns.p8` | the APNs key (Team `9L8S788XMV`, Sandbox & Production) | Apple Developer → Keys; downloadable **once**. Its Key ID goes into `.env` as `APNS_KEY_ID` |
| `fcm.json` | the JSON key of service account `codeg-push-sender` (role *Firebase Cloud Messaging API Admin* only) | Google Cloud IAM, Firebase project of the app |
| `handle-keys.json` | the handle keys, **the same file on every node** | `codeg-push gen-handle-key`, once |

Create the handle keys once and copy the file to every node:

```bash
docker run --rm ghcr.io/spacering-net/codeg-push:0.1.0 gen-handle-key > handle-keys.json
```

On each node, as root:

```bash
install -d -m 0500 -o 10002 -g 10002 /opt/codeg-push/secrets
install -m 0400 -o 10002 -g 10002 apns.p8 fcm.json handle-keys.json /opt/codeg-push/secrets/
```

UID/GID 10002 is the image's `codeg-push` user (the relay's is 10001): only it
(and root) can read the secrets, and the container mounts them read-only.
The image runs as that user, never as root, and holds no state.

## Deploying on a node

Next to the node's `docker-compose.relay.yml`,
`docker-compose.relay.spacering.yml`, `Caddyfile` and `.env`:

1. Copy [`docker-compose.push.yml`](docker-compose.push.yml).
2. Add `APNS_KEY_ID=…` to `.env`.
3. Add the two parts of [`Caddyfile.push`](Caddyfile.push) to the
   `Caddyfile`: the `push.codeg.app` site, and `handle /push-status` inside
   the node's own site (`kr-1.relay.codeg.app, kr.relay.codeg.app, …`).
   The certificate comes through the DNS challenge with the node's existing
   Cloudflare token (it must be allowed to edit the `codeg.app` zone).
4. Start it with the node's other compose files:

   ```bash
   docker compose -f docker-compose.relay.yml -f docker-compose.relay.spacering.yml \
     -f docker-compose.push.yml up -d --build
   ```

## DNS

In the `codeg.app` zone on Cloudflare, `push.codeg.app` has one `A` record per
node, **DNS only** (not proxied), TTL 60:

| Node | Address |
|---|---|
| kr-1 | 43.155.211.80 |
| jp-1 | 149.28.20.239 |
| us-1 | 149.28.242.209 |

A computer that cannot reach the first address tries the next (and retries
a failed push). Take a node that stays down out of the records.

## Verification checklist

- `curl -fsS https://push.codeg.app/healthz` answers `ok`.
- `curl -fsS https://kr-1.relay.codeg.app/push-status` (and the other two
  nodes) answers `"status":"ok"`, with `"fcm":{"auth":"ok"…}` within a
  minute of the start (the gateway fetches its FCM access token at once;
  APNs shows `unknown` until the first push).
- `docker compose … exec codeg-push id` shows
  `uid=10002(codeg-push) gid=10002(codeg-push)`.
- On the node, `curl -fsS http://127.0.0.1:9091/metrics` shows
  `push_build_info{version="…"}`; `https://push.codeg.app/metrics` is 404.
- A test push from a Codeg computer to a phone arrives (Settings → push →
  test).

## Monitoring

- UptimeRobot: `https://push.codeg.app/status` and each node's
  `https://<node>.relay.codeg.app/push-status`, keyword `"status":"ok"`.
  `/status` answers **503** when APNs or FCM refused our credentials every
  time in the last five minutes (`lastError` says what: an APNs reason such
  as `InvalidProviderToken`, or `oauth_refused` for the service account).
- Prometheus (`127.0.0.1:9091/metrics` on each node): alert when
  `push_send_total{outcome="upstream_config"}` rises, or `/status` is 503.
  Also there: `push_register_total{platform,outcome}`,
  `push_upstream_seconds{platform}`, `push_rate_limited_total{scope}`,
  `push_credential_refresh_total{platform,outcome}`, `push_inflight`.

## Upgrading

Change the pinned version in `docker-compose.push.yml` on every node, then
`up -d` as above; a stopping gateway finishes the requests in flight
(computers retry the rest on another node). The `push-release.yml` workflow
publishes the image `ghcr.io/spacering-net/codeg-push:<version>` (and
`latest`) and the binaries when a `push-vX.Y.Z` tag that equals the version
in `src-tauri/apps/codeg-push/Cargo.toml` is pushed on `main`. After the very
first release, check in the organisation's package settings that the
`codeg-push` package is public.

## Rotating the handle key

Yearly, and at once if the key may have leaked (whoever holds it can make
handles for tokens they know, that is, send unreadable notifications to
phones whose token they already have; they read nothing).

1. `codeg-push gen-handle-key --rotate handle-keys.json > handle-keys.new.json`
   adds a key and makes it current; the old ones stay. Deploy the new file
   to **every** node and restart the gateways.
2. Phones register again when their handle is 30 days old, and hand the new
   handle to their computers.
3. After 60 days remove the old key from the file (`"keys"`), deploy and
   restart. A computer still holding an old handle gets
   `410 handle_invalid`, marks the subscription expired, and the phone
   subscribes again the next time it opens that computer.

## Credentials refused or revoked

Every push then fails with 502/503 and `/status` goes 503; computers keep
their subscriptions. Replace the file (a new `.p8` and its Key ID in `.env`,
or a new service-account key) under `/opt/codeg-push/secrets/` on every node
with the same owner and modes, then `up -d --force-recreate codeg-push`.
