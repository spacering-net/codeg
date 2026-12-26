# Codeg Relay protocol, version 1

This document is normative for `codeg-relay` (the relay server), the Codeg
host (desktop and `codeg-server`), the relay Shell (the browser loader served
by the relay) and the Codeg web app when it runs inside the Shell. Rust lives
in `src-tauri/crates/codeg-relay-proto`, TypeScript in `relay-shell/src/proto`.
Both implementations are checked against the shared vectors in
`relay-shell/test-vectors/`.

Roles: **Host** is the Codeg instance being reached. **Relay** splices
WebSockets and never sees plaintext. **Device** is the browser (the Shell)
that reaches the Host through a relay. **App** is the Host's own Codeg web
UI, loaded through the tunnel into an iframe of the Shell.

## 0. Trust boundary

End-to-end encryption (§9) protects the tunnel from a relay that only
forwards: such a relay sees ciphertext in padded size classes, the hostId,
addresses and timing, and can drop or delay traffic, but cannot read or
alter what Host and Device exchange, nor pair a Device of its own past the
SAS comparison.

Account pairing (§9.3) has no SAS: the Host's user approves a Device
because it belongs to the Host's SpaceRing account, and a pairing ticket
(§8.5) is what proves that. Whoever controls that account, or SpaceRing's
ticket signing keys, can therefore ask to pair; with the Host's setting that
approves such Devices without asking, they can pair. A relay alone still
cannot: a ticket it forwards names the Device's Noise key (`dpk`), which the
Host checks against the handshake, so the relay cannot use it for a key of
its own.

It does not protect against whoever serves the **Shell**. The Shell is the
code that reads the pairing secret from the link's fragment, creates and
stores the Device's keys and token, runs the handshakes, shows the SAS and
decrypts the tunnel; the App runs in an iframe of the same origin. A relay
that serves the Shell — on SpaceRing, the nodes of a region serve every
Host's page origin in it (§13.1); a self-hosted relay serves its own Shell —
and is compromised (or run by someone hostile) can serve a Shell that reads
pairing secrets and stored Device keys, or that pairs as a new Device: the
SAS the user compares then matches, because the malicious Shell is the one
running the handshake. The origin a Device loads the Shell from is therefore
its root of trust. SpaceRing's operator runs the nodes that serve SpaceRing
page origins and is technically in that position; nothing in this protocol
claims that SpaceRing cannot see tunnel content. A Host that does not want
to rely on SpaceRing pairs its Devices through a self-hosted relay, whose
operator then holds that position instead.

## 1. Encodings and identifiers

| Name | Definition |
|---|---|
| `b64u` | Base64url, RFC 4648 §5, **no padding**. Decoders reject padding, characters outside the url-safe alphabet (including `+`, `/` and whitespace), lengths that are 1 mod 4 and non-zero trailing bits, so every value has exactly one spelling (vectors `b64u`, `b64uInvalid`). |
| `hostId` | `base32lower(SHA-256(hostEd25519Pk)[0..16])`: RFC 4648 base32 alphabet, lowercase, no padding, 26 characters, the last 2 bits zero. Computed by whoever needs it; never trusted from the wire. A hostId read from a link, a token or a host name must be exactly this shape (vectors `hostIdInvalid`). |
| `connId` | 16 random bytes, b64u (22 chars). Chosen by the relay. |
| `ticket` | 32 random bytes, b64u. Chosen by the relay. |
| device `tag` | 16 random bytes, b64u. Chosen by the Host at approval. |
| device token `T` | 32 random bytes chosen by the Device. `tokenHash = b64u(SHA-256(T))`. |
| access key | `crk_` + b64u(32 random bytes). The relay stores `SHA-256(key)` only. |
| continuation key `cont` | 32 random bytes, b64u. Drawn by the Host per link (§3.1). The relay stores `SHA-256` of the decoded bytes only. |
| pairing ticket `jti` | 1–64 characters of the b64u alphabet; SpaceRing draws 16 random bytes, b64u. Names one SRN pairing ticket (§8.5); relays and Hosts compare it as an opaque string. |
| page origin | `https://<hostId>.<shellDomain>`, e.g. `https://<hostId>.kr.relay.codeg.app`: the origin a SpaceRing-paired Device loads the Shell from (§8.4, §13). Never a relay origin. |
| relay origin | `scheme "://" host [":" port]`: lowercase scheme and host, IDN to punycode, default port (443 for https/wss, 80 for http/ws) removed, `wss`→`https` and `ws`→`http`, no path, no trailing slash. Two origins are equal iff their normalized strings are equal. |
| timestamps | Unix seconds (integer) unless the field name ends in `Ms`. |

`HKDF(ikm, info, L)` is HKDF-SHA256 with an **empty salt**, `info` the
UTF-8 bytes of the given string, output length `L` bytes.

## 2. Relay HTTP surface

| Request | Response |
|---|---|
| `GET /v1` | `200 {"protocol":1,"features":[…],"auth":"access-key"\|"srn","version":"x.y.z"}`. Features in v1: `access-key` or `srn-token` (exactly one), `shell`, `drain`, and `account` on a relay that admits account pairings (§5; SRN relays from 0.1.4). Clients decide by features, never by version. |
| `GET /v1/ping` | `204` |
| `GET /healthz` | `200 ok` |
| `GET /metrics` | Prometheus text, counters and gauges only; host ids appear only as an 8-char hash prefix. Served only on the separate metrics listener (`--metrics-listen`); on the public listener it is always `404`, and a relay without a metrics listener serves it nowhere. |
| `GET /__relay/sw.js` | The Shell service worker, header `Service-Worker-Allowed: /`, `Cache-Control: no-cache`. |
| `GET /sw.js` | Always `404`. |
| `GET /__relay/manifest.webmanifest` | The Shell's web app manifest, `Content-Type: application/manifest+json`: `id`, `start_url` and `scope` `/`, `display` `standalone`, theme and background colors, icons of 192 and 512 px in `any` and `maskable` variants (under `/__relay/`), `name` and `short_name` both `Codeg`. With `?name=<host name>` the relay removes control characters from the name, keeps at most its first 40 characters, and sets `name` to `Codeg · <name>` and `short_name` to the first 12 characters of the name (JSON-escaped). |
| `GET /__relay/regions` | The SpaceRing region configuration (§8.4), for the Device's last resort (§13.4). Only on a relay given a source for it (`RELAY_REGIONS_URL`): it fetches the source at start and every 10 min (no redirects, no credentials), validates it by §8.4 and serves the last valid copy unchanged, `200`, `Content-Type: application/json`, `Cache-Control: no-store`. A failed fetch, an invalid copy, or a copy whose `rev` is lower than the one held keeps the previous one. No source, or no valid copy yet → `404` (also `no-store`). A relay with a data directory keeps the last valid copy in `<data-dir>/regions.json` and loads it at start, validating it again by §8.4 (an invalid file is ignored). |
| `GET /__relay/*` | Shell assets. |
| any other `GET` | If `Accept` contains `text/html`: the Shell `index.html` (`Cache-Control: no-cache`); else `404`. |
| `WSS /v1/host` | Host control connection (§3). |
| `WSS /v1/host/data/{connId}` | Host data connection (§4). |
| `WSS /v1/connect/{hostId}` | Device connection (§5). |

Page domain. A relay may be given a page domain `P` (`--page-domain`,
`CODEG_RELAY_PAGE_DOMAIN`; SpaceRing nodes run with `relay.codeg.app`). It
then serves the Shell documents — `/`, the `text/html` fallback of any other
`GET`, `/__relay/sw.js` and `/__relay/manifest.webmanifest` — only when the
request's host name is `<hostId>.<label>.<P>` (a well-formed hostId, then a
single DNS label such as a region's) or `<hostId>.<shellDomain>` of a region
in the configuration it serves (§8.4, relays after 0.1.6), and answers `404`
to them under any other name. The host name is the `Host` header (or, without one, the
authority of the request URI), with any port and trailing dots removed and
letters lowercased; a name starting with `[` (an IPv6 literal) is never a
page address. So a node's own name or address never runs an App. Everything
else (`/v1*`, the WebSocket routes, `/healthz`, `/__relay/regions`, the
other Shell assets) is served the same under every name. This is the only
use a relay makes of the `Host` header; without a page domain (self-hosted
relays) it serves the same surface under every name it is reached by.
SpaceRing relies on this to serve each Host's page origin from the nodes of
its region (§13.1).

Clients never follow redirects when talking to a relay. Every response
carries `X-Content-Type-Options: nosniff`; Shell documents carry
`Content-Security-Policy: default-src 'self'; connect-src 'self' wss: https:; frame-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; worker-src 'self'; frame-ancestors 'self'; base-uri 'none'; object-src 'none'`
and `Referrer-Policy: no-referrer`. Responses to the App (from the SW) are not
subject to this policy (they are synthesized by the SW from the Host).

A client must send its request headers within 15 s of connecting, or the
relay drops the connection. The three WebSocket routes are admitted before
the upgrade (§7): a refused upgrade is an HTTP `503` or `429` with
`Cache-Control: no-store` and `Retry-After: 5`, never a WebSocket close.

## 3. Host control connection `WSS /v1/host`

All control frames are WebSocket **text** frames holding one JSON object with
a `"t"` field. Unknown fields are ignored; unknown `t` values are a protocol
error (close 4400). Maximum control frame 16 KiB.

### 3.1 Login

1. Host → `{"t":"hello","v":1,"hostPk":"<b64u Ed25519 public key, 32 B>","caps":[…]}` (within 10 s of upgrade).
   `caps` lists what the Host understands beyond the first control
   protocol, so a relay can gate newer frames on it; a relay ignores values
   it does not know, and a missing `caps` means none. Values:
   - `drain`: the Host follows the `drain` frame (§7);
   - `auth-refresh`: it sends `auth.refresh` and reads `auth.ok` (§3.3);
   - `devices-sync`: it sends `devices.sync` and reads `devices.synced` /
     `devices.rejected` (§3.3);
   - `cont`: it sends the continuation key `cont` in `auth` (below, §3.2);
   - `account`: it answers `conn.open` of kind `account` (§9.3). Sent on
     SpaceRing links only (an SRN login); the relay sends an account
     pairing only to a Host whose `hello` carried it (§5).

   Current Hosts send the first four (`host_cap::ALL` in
   `codeg-relay-proto`) on every link, and add `account` on SpaceRing links.
2. Relay → `{"t":"challenge","nonce":"<b64u 32 random bytes>"}`
3. Host → `{"t":"auth","sig":"<b64u Ed25519 signature>","cred":CRED,"cont":"<b64u 32 B>"}` (within 10 s
   of the challenge, so a login takes at most about 20 s; a missing frame
   closes with 4408) where
   `CRED` is `{"type":"access-key","key":"crk_…"}` or `{"type":"srn","token":"<JWS>"}`.
   The signed message is the bytes
   `UTF8("codeg-relay/1\n" + relayOrigin + "\n") || nonce_raw_32_bytes`, where
   `relayOrigin` is the normalized origin of the relay as the Host addressed
   it (the relay compares against its configured public origin).
   `cont` is the continuation key: 32 random bytes the Host draws when it
   creates a link to a relay and keeps, in memory only, for the whole life of
   that link, sending the same value on every reconnect of it. A new link
   (to another relay, or to the same relay after the Host stopped the
   previous link) draws a new key. The relay keeps only the SHA-256 of the
   decoded bytes, for the session. `cont` is optional on the wire; a login
   without a valid `cont` never takes over connections (§3.2).
4. Relay checks the signature, then the credential:
   - access key: constant-time compare of `SHA-256(key)` with the stored hash;
   - SRN token: §8.2, plus `hid == hostId`.
   Success → `{"t":"ready","hostId":"…","limits":LIMITS,"features":[…],"expiresAt":<exp or null>}`.
   Failure → `{"t":"error","code":C,"message":"…"}` then close (`bad_signature`/`bad_key`/`bad_token`/`token_expired` → 4401; `tier_denied` → 4403; `host_limit` → 4413). Rate limits refuse a login
   before the WebSocket upgrade, with HTTP `429` or `503` (§7).
   An SRN relay that cannot check tokens at the moment — no JWKS fetched
   yet, a JWKS without keys, or a cached copy past its staleness limit —
   answers `{"t":"error","code":"unavailable",…}` and closes with **1013**
   (try again later); this is not a credential failure.
5. One control connection per `hostId` on a relay. A newly authenticated
   connection replaces the old one; the old one receives close **4409**. The
   old session's spliced connections move to the new session when both
   logins carried the same `cont`, and are closed (1001) otherwise (§3.2).

`LIMITS` = `{"hosts":u32,"devices":u32,"conns":u32,"bps":u64}`; `bps = 0`
means unlimited. Access-key relays default to
`{"hosts":0,"devices":64,"conns":64,"bps":0}` (`hosts` 0 = not applicable).

### 3.2 Lifecycle

When a control session ends, the relay at once drops its unused tickets, the
pairing gate and the device list. What happens to the Host's spliced data and
Device connections depends on how the session ended:

| The session ended by | Spliced connections |
|---|---|
| the Host closing with 1000 | closed at once (1001) |
| a credential failure: 4401 (including token expiry without refresh), 4403, 4413 | closed at once (1001) |
| access key rotation (access-key relays) | closed at once (1001), together with any still kept from an earlier session |
| `drain` (§7) | kept until `graceMs` elapses |
| replacement (4409, §3.1) | taken over by the new session at once if both logins carried the same `cont`, else closed at once (1001) |
| anything else (ping timeout, network loss, any other close), when the ended session's login carried `cont` | kept for the grace period, below |
| anything else, when the ended session's login carried no `cont` | closed at once (1001): no login could take them over |

**Grace period** (`HOST_GRACE_SECS = 30`): the connections are kept until
`min(end + 30 s, exp of the ended session's token)` (end + 30 s on
access-key relays). During it:

- The Host has no session on this relay: every new `pair`, `resume` and
  `account` for it gets 4404 (§5).
- A new login for the same `hostId` carrying the same `cont` takes the kept
  connections over: they join the new session, count toward its
  `limits.conns` and `limits.bps`, give their share back to the new session
  when they end, and end with it.
- A login with another `cont`, or none, closes the kept connections at once
  (1001); the new session starts with none.
- When the grace period runs out without a takeover, the kept connections
  are closed (1001).

A Host never relies on the relay to close the tunnels of a link it stops on
purpose: when it stops a link for any reason other than following `drain`
(a relay or relay access turned off, sign-out, identity reset, moving to
another SpaceRing node or region, §13.2), it closes that link's tunnels
itself, since the relay may be keeping them in a grace period. Tunnels it
left on a node after `drain` are closed as well once it turns SpaceRing or
relay access off, signs out, resets its identity or switches region. A
tunnel whose data connection completes its handshake after the Host stopped
the link it belongs to is never let through.

### 3.3 Frames after `ready`

| Dir | Frame | Meaning |
|---|---|---|
| H→R | `{"t":"pair.arm","gateHash":"<b64u SHA-256(gate)>","exp":<unix s>}` | One pairing gate per Host (replaces any previous). The relay clamps `exp` to ≤ now + 300 s. In memory only. |
| H→R | `{"t":"pair.disarm"}` | Remove the gate. |
| H→R | `{"t":"devices.sync","rev":u64,"devices":[{"tag":"…","tokenHash":"…"}]}` | Full replacement. Sent after every `ready` and on every change. Until the first `devices.sync` of a session is accepted, the relay answers every `pair`, `resume` and `account` for this Host with 4404 (§5); once one is accepted (even an empty list), an unknown device gets 4403. |
| R→H | `{"t":"devices.synced","rev":u64}` | Accepted. |
| R→H | `{"t":"devices.rejected","rev":u64,"code":"device_limit","max":u32}` | List longer than `limits.devices`; relay keeps the previous list. Host trims to `max` and resends. |
| H→R | `{"t":"auth.refresh","token":"<JWS>"}` | SRN only. The Host sends it at `expiresAt − min(3600 s + j, L / 2)`, where `j` is uniform in 0–600 s, drawn once per token, and `L` is the token's remaining lifetime when the Host received it: normally 1 h to 1 h 10 min before expiry, so that a SpaceRing outage of up to an hour costs nothing, while a short-lived token is refreshed half-way instead of in a loop. A Host that cannot get a new token retries with backoff until `expiresAt`. The new token must carry the same `hid` and `sub`, else close 4401. New limits below current use (more of the account's Hosts online than `lim.hosts`, or a synced device list longer than `lim.devices`) → `error` `host_limit` / `device_limit` and close 4413; connections above a lowered `conns` finish normally. Relay answers `{"t":"auth.ok","expiresAt":…}`. Token expiry without refresh → close 4401. |
| R→H | `{"t":"conn.open","connId":"…","ticket":"…","kind":"pair"\|"resume"\|"account","tag":"…"?}` | A Device passed the relay's checks of its first frame (§5): the gate (`pair`), its device token (`resume`) or its pairing ticket (`account`); `tag` present for `resume` only. The Host opens a data connection within 10 s. |
| R→H | `{"t":"conn.gone","connId":"…"}` | The Device side closed before or after splicing. |
| R→H | `{"t":"drain","graceMs":u32}` | The relay is going down; see §7. |
| both | `{"t":"ping","n":u64}` / `{"t":"pong","n":u64}` | Every 15 s from either side; no frame of any kind for 25 s → close 4408. |
| R→H | `{"t":"error","code":"…","message":"…"}` | Informational, followed by a close when fatal. |

## 4. Host data connection `WSS /v1/host/data/{connId}`

First frame (text, within 10 s): `{"t":"ticket","ticket":"…"}`. The ticket is
single use, bound to the current control connection and this `connId`, and
expires 10 s after `conn.open`. A `connId` the relay is not waiting for (the
Device left, the ticket expired, or it never existed) is still upgraded and
then closed with 4401 at once; so is a bad ticket. Data connections count
only toward the relay-wide socket cap, not the per-IP pre-auth limits (§7). On success the
relay splices this socket with the waiting Device socket and sends the Device
`accepted` (§5). From then on every frame is a **binary** frame forwarded
verbatim; the relay only counts bytes and enforces `limits.bps`. When either
side closes, the relay closes the other with the same code if it is in
4000–4999, else 1001.

## 5. Device connection `WSS /v1/connect/{hostId}`

First frame (text, within 2 s), one of:

- `{"t":"pair","v":1,"gate":"<b64u gate, 32 B>"}` — the relay compares
  `SHA-256(gate)` with the armed gate (constant time). A match **consumes the
  gate on this relay**.
- `{"t":"resume","v":1,"tag":"…","token":"<b64u T>"}` — the relay compares
  `SHA-256(T)` with the synced `tokenHash` of `tag`.
- `{"t":"account","v":1,"ticket":"<SRN pairing ticket>"}` — an account
  pairing (§9.3): a Device signed in to the Host's SpaceRing account shows a
  pairing ticket (§8.5) instead of a gate. Only SRN relays from 0.1.4 admit
  it (feature `account`, §2); an older relay closes 4400. The relay checks,
  in this order:
  1. too many failed pairing attempts from this IP (below) → 4429, before
     anything else;
  2. no control session for `hostId`, a grace period, or a session whose
     first `devices.sync` was not accepted yet → 4404;
  3. the session did not log in with an SRN token (an access key) → 4401;
     its `hello` did not carry the `account` cap (§3.1) → **4426**
     (`host_outdated`);
  4. the relay already holds 10 000 unexpired ticket ids (below) → 4429;
  5. the ticket does not verify by §8.5 against the relay's JWKS, with the
     configured issuer; `hid` is not this `hostId`; `sub` is not the account
     of the session's current token (its login, or its latest accepted
     `auth.refresh`, which keeps the account, §3.3); or the relay holds its
     `jti` → 4401. These refusals count as failed pairing attempts of the
     IP. The JWKS is the one §8.2 describes, used as for a new login: a
     ticket with an unknown `kid` refetches it (at most once a minute),
     and while the last successful fetch is more than 7 days old or the
     JWKS has no keys every ticket gets 4401 (not counted against the IP);
  6. `limits.conns` reached → 4413.

  Then, in one atomic step, the relay records the `jti` until `exp + 60`
  and sends the Host `conn.open` with `kind` `account` and no `tag`; a
  refused ticket records nothing. From here on it is a pairing connection:
  it counts toward `limits.conns`, and is spliced and `accepted` as below.
  The relay never drops a recorded `jti` before `exp + 60`, when the ticket
  no longer verifies anyway; while it holds 10 000 of them, new account
  pairings get 4429 until some expire. Each relay keeps its own record, so
  the Host checks the `jti` again (§9.3).

On success the relay sends the Host `conn.open`, waits for the Host's data
connection (≤ 10 s, else close 4408), splices, then sends the Device
`{"t":"accepted","connId":"…"}`. From then on only binary frames. Failures
close without involving the Host: Host offline 4404; gate mismatch, gate
used or expired 4401; unknown tag or token mismatch 4403
(`unknown_device`); `limits.conns` reached 4413; too many failed pairing
attempts from this IP 4429; and the `account` refusals above (4401, 4426,
4429). Wrong gates and refused pairing tickets count together toward the
per-IP limit (§7), which applies to `pair` and `account` alike; `resume` is
not subject to it. The per-IP and relay-wide limits refuse before the
upgrade (HTTP `429` / `503`, §7), which a browser only sees as a failed
connection (close 1006).

"Host offline" (4404, retryable) covers three cases, for `pair`, `resume`
and `account` alike: no control session for this `hostId`; a grace period
(§3.2), during which the Host has not logged in again yet; and a session
whose first `devices.sync` has not been accepted yet (§3.3). The relay never answers
4403 before it has a device list, so a Host that just logged in, or just
moved to this relay, is never mistaken for one that removed the Device.

## 6. Close codes

| Code | Meaning |
|---|---|
| 4400 | Protocol error |
| 4401 | Invalid or expired credential |
| 4403 | Refused (unknown device, tier does not allow) |
| 4404 | Host not online: no session, grace period, or first device list not yet accepted (§5); retryable |
| 4408 | Timeout |
| 4409 | Replaced by a newer control connection |
| 4410 | `pair_superseded`: another connection won this pairing secret (sent by the Host on its data connection; the relay passes it to the Device) |
| 4413 | Over a limit |
| 4426 | `host_outdated`: the Host cannot take an account pairing, because its `hello` did not carry the `account` cap (§5); the Host's Codeg needs updating |
| 4429 | Rate limited (failed pairing attempts from this IP; a relay holding its maximum of account pairing ticket ids; the other limits answer before the upgrade, §7) |
| 4503 | Relay draining |

## 7. Limits and drain

- Admission, checked before the WebSocket upgrade on all three WebSocket
  routes, in this order: the relay-wide socket cap (`--max-sockets`,
  default 4096), the relay-wide cap on unauthenticated sockets
  (`--max-preauth`, default 1024), then per IP ≤ 8 concurrent
  unauthenticated sockets and ≤ 60 new sockets per minute. The first two
  answer HTTP `503`, the per-IP ones HTTP `429`, each with
  `Cache-Control: no-store` and `Retry-After: 5`. Host data connections
  (§4) are checked against the relay-wide socket cap only.
- Pre-auth: first frame within 2 s (Device) / 10 s (Host); control frames
  ≤ 16 KiB; binary frames ≤ 65535 bytes; request headers within 15 s (§2).
- Per Host: `limits.devices` synced devices, `limits.conns` concurrent spliced
  Device connections, `limits.bps` token bucket over both directions (bucket
  size 1 s of traffic).
- Failed pairing attempts (wrong gates and refused pairing tickets
  together): ≤ 5 per IP per minute (4429 after, once upgraded, for `pair`
  and `account`).
- Account pairing ticket ids: at most 10 000 unexpired ones per relay, none
  dropped before it expires; at the maximum new account pairings get 4429
  (§5).
- A refusing close (a failed or timed-out login, `draining`, a refused or
  missing first frame `pair`, `resume`, `account` or `ticket`, an unknown
  `connId`) does not wait for the peer's close frame: the relay reads off
  the frames that have already arrived and drops the socket.
- SRN: at most `limits.hosts` concurrent control connections with the same
  `sub` on this relay (4413).
- `drain`: on SIGTERM the relay sends `drain{graceMs:30000}` to every Host,
  stops accepting new Device connections (4503), keeps spliced ones for
  `graceMs`, then exits.
- Unexpected end of a control session: spliced connections are kept for at
  most 30 s (§3.2).

## 8. Credentials

### 8.1 Access key (self-hosted relay)

Generated at first start (`crk_…`), printed once as
`https://<public origin>/#key=crk_…` and stored hashed in `<data>/relay.json`
(mode 0600). `codeg-relay key rotate` replaces it. `CODEG_RELAY_ACCESS_KEY`
overrides it. The Host sends the key only to the relay whose normalized
origin matches the link it came from.

### 8.2 SRN relay token

Compact JWS of at most 8192 bytes, three segments of strict b64u (§1); the
header and the claims each decode to a JSON object, or the token is
malformed. Header: `{"alg":"EdDSA","kid":"…","typ":"JWT"}`; any other
`alg`, a missing, empty or non-string `kid`, any `crit`, or a `typ` that is
present and not `JWT` (compared without regard to ASCII letter case) →
reject. Claims:

```json
{"iss":"https://spacering.net","aud":"codeg-relay","sub":"<SRN number as decimal string>",
 "hid":"<hostId>","tier":"free"|"paid","lim":{"hosts":2,"devices":4,"conns":4,"bps":2097152},
 "iat":0,"exp":0,"jti":"…"}
```

Valid iff signature verifies with the JWKS key `kid`, `iss` equals the
configured issuer, `aud == "codeg-relay"` (a single string; an array is
rejected), `sub` is a canonical decimal u64 (no sign, no leading zeros), `hid`
is a well-formed hostId, `iat`, `exp` and `lim.bps` are integers in
`0..=2^53-1` (JavaScript's safe integers) and `lim.hosts`, `lim.devices`,
`lim.conns` integers in `0..=2^32-1`, `exp > iat`, `iat - 60 ≤ now < exp + 60`, and
`exp - iat ≤ 21600` (`TOKEN_MAX_LIFETIME_SECS`; SpaceRing issues tokens for
6 h). A token with `exp ≤ iat` is rejected as malformed claims. Integer
claims must be written as JSON integer literals: `1.0` or `1e3` is not an
integer, even where a JSON parser would read it as one.
`tier` is informational: unknown values are accepted. JWKS: `GET https://spacering.net/.well-known/codeg-relay/jwks.json`
→ `{"keys":[{"kty":"OKP","crv":"Ed25519","x":"<b64u>","kid":"…","alg":"EdDSA","use":"sig"}]}`.
The relay refetches it every 10 min, and at most once a minute on an
unknown `kid`, and keeps the previous copy on fetch failure. A relay with a
data directory keeps the last successfully fetched copy that has keys,
with the time it was fetched, in `<data-dir>/jwks.json` and loads it at
start (due for a refetch at once). New logins get `unavailable` and close
1013 (§3.1) while the copy's last successful fetch is more than 7 days old,
or while the latest fetch returned a JWKS without keys. An empty JWKS is
never written to `jwks.json` and closes no session: open sessions keep
going, and their `auth.refresh` is verified against the last copy that had
keys and answered `auth.ok` as usual. `auth.refresh` is not subject to the
7-day limit either.
A login is checked once; revoking a signing key means removing its `kid`
from the JWKS. After every JWKS refresh that returned keys the relay closes
each Host control session whose `kid` — of its login, or of its latest
accepted `auth.refresh` — is no longer listed (a refresh that returned no
keys skips this check): it sends
`{"t":"error","code":"bad_token",…}` and closes with 4401; connections kept
for that Host in a grace period (§3.2) end with 1001. So a revocation takes
effect at the next refresh, within 10 min (relays before 0.1.2 keep such
sessions until they restart or the Host logs in again).

One token is valid on every SpaceRing node (`aud` is the fixed
`codeg-relay`). A Host sends SRN tokens only to relay origins that are the
`url` of a node in its effective region configuration (§8.4). A node may
live under any domain, always over `https` (debug builds started with
`CODEG_SRN_RELAY_LOOPBACK` set also accept `http` on loopback addresses).
SpaceRing's own site and its API origins (`spacering.net` and every name
under it) are never relays. Page origins and region
entries are never node urls (§8.4), so they never receive a token.

### 8.3 SRN relay API (Host → SpaceRing)

Three requests serve relays: `relay/hosts`, `relay/token` and
`relay/regions`. `<api>` below is the `api` origin of the Host's selected
region (§8.4), or `https://spacering.net` when no region is selected. The
Host sends each request to `<api>` first; on a network error or a 5xx answer
it sends it once more to `https://spacering.net` when that is another
origin (`relay/regions` has a longer list, §8.4). Any other answer is
final. Paths and bodies are the same at every origin: a region entry other
than `https://spacering.net` forwards exactly `/api/client/v1/relay/*` to
`https://spacering.net` and answers `404` to everything else. The Host
follows no redirect and bounds every request in time and answer size
(64 KiB). The other SpaceRing requests (sign-in, account) always go to
`https://spacering.net`.

`POST <api>/api/client/v1/relay/hosts`, `Authorization:
Bearer <desktop/server login token>`, scope `relay:host`, body
`{"host_id":"…","host_pk":"<b64u Ed25519>","name":"…","ts":<unix s>,"sig":"<b64u>"}`
with `sig` over `UTF8("codeg-relay/register\n" + srn + "\n" + host_id + "\n" + ts)`
(`srn` = the account's SpaceRing number in decimal; `ts` in decimal). The
server requires `|ts − now| ≤ 300` and `host_id == hostId(host_pk)`.
Responses: `200 {"host_id","status":"created"|"existing"|"restored"}`;
`409 {"error":"host_taken"}`; `403 {"error":"host_removed"}`;
`403 {"error":"host_limit","hosts":[{"host_id","name","created_at"}]}`;
`403 {"error":"insufficient_scope"}`; `401`.

`POST <api>/api/client/v1/relay/token`, same auth, body
`{"host_id":"…"}` → `200 {"token","expires_at","tier","limits":LIMITS,"regionsRev":u64}`;
`404 {"error":"host_not_registered"}`, `403 {"error":"host_removed"}`,
`403 {"error":"insufficient_scope"}`, `401`. Never registers implicitly.
`regionsRev` is the `rev` of SpaceRing's current region configuration; a
Host whose effective configuration has a lower `rev` fetches it (§8.4). The
answer carries no relay list: nodes come from the region configuration
only.

`GET <api>/api/client/v1/relay/regions`, no `Authorization`, no cookies →
`200` with the region configuration (§8.4) as JSON. Any other answer means
SpaceRing has none to offer; the Host keeps the one it has.

### 8.4 Region configuration

SpaceRing groups its relay nodes into regions. Codeg builds embed a copy of
the configuration; Hosts refresh it from SpaceRing, and SpaceRing relays
serve it to Devices (§2). Example:

```json
{
  "v": 1,
  "rev": 7,
  "regions": [
    {
      "id": "cn",
      "name": "Mainland China",
      "names": {"zh-CN": "中国大陆", "zh-TW": "中國大陸"},
      "api": "https://cn.spacering.net",
      "shellDomain": "cn.relay.codeg.app",
      "nodes": [
        {"id": "cn-1", "url": "https://cn-1.relay.codeg.app"},
        {"id": "cn-2", "url": "https://cn-2.relay.codeg.app", "weight": 2}
      ]
    },
    {
      "id": "jp",
      "name": "Japan",
      "names": {"zh-CN": "日本"},
      "api": "https://spacering.net",
      "shellDomain": "jp.relay.codeg.app",
      "nodes": [{"id": "jp-1", "url": "https://jp-1.relay.codeg.app"}]
    }
  ]
}
```

| Field | Meaning |
|---|---|
| `v` | Format version, `1`. |
| `rev` | Revision, an integer ≥ 1, increased by every change. |
| `regions[].id` | Region id. |
| `regions[].name`, `names` | English name, and names by locale (the codes of Codeg's UI languages, e.g. `zh-CN`). A locale without an entry uses `name`. `names` may be omitted. |
| `regions[].api` | The origin the Host sends its relay API requests to when this region is selected (§8.3). |
| `regions[].shellDomain` | The region entry: latency probes go to `https://<shellDomain>/v1/ping`, and the Host's page origin is `https://<hostId>.<shellDomain>` (§13.1). |
| `regions[].nodes[]` | `id`, `url` (the node's relay origin) and `weight`, an integer 1–100, default 1: a node's share of the region's Hosts is proportional to it (§13.2). |
| `regions[].retired` | Optional, default `false`. `true`: the region is going away; it is no longer offered for selection, and Hosts using it ask their user to pick another. |

Validation. Codeg, SpaceRing relays and SpaceRing itself check every rule
below; a configuration failing any one is rejected **whole**, and the
previous one stays in use. Relays may live under any domain; SpaceRing's
API origins stay under the API suffix `A` = `.spacering.net`, and no relay
does, so that no page a relay serves is same-site with SpaceRing's own site
(its sign-in, its cookies). Debug builds of Codeg started with
`CODEG_SRN_RELAY_LOOPBACK` set also accept `http://` origins on loopback
addresses.

Versions that predate this rule (Codeg up to 0.60.0, Codeg Mobile up to
2.3.0, `codeg-relay` up to 0.1.6) accept only names under `.relay.codeg.app`
without a port. They reject a configuration naming any other domain and keep
the last one they had.

- At most 65536 bytes of JSON. `v == 1`, `rev ≥ 1`.
- 1–16 regions; 1–32 nodes per region; at most 64 nodes in total (so a
  Device's last resort, §13.4, covers every node at once).
- Region ids and node ids match `[a-z][a-z0-9-]{0,15}` (and so are never a
  26-character hostId), and are unique across the whole configuration: a
  region id never equals a node id.
- A node `url` is an `https://` origin in normalized form (§1), with a port
  only when it is not 443, and no path or user info. Its host is a domain
  name of at least two labels (never an IP address), and neither
  `spacering.net` nor a name under it. No two nodes share a `url`.
- `api` is the SpaceRing origin (`https://spacering.net`) or an `https://`
  origin without a port whose host ends with `A`.
- A `shellDomain` is a lowercase domain name of at least two labels, neither
  `spacering.net` nor a name under it, different in every region. No node
  host equals a `shellDomain` or ends with `.<shellDomain>`.

Effective configuration (Host). The Host loads the embedded copy and its
cached copy and uses the one with the higher `rev`, so a newer Codeg build
overrides an older cache. It fetches `relay/regions` (§8.3) trying, in
order and without duplicates, the selected region's `api`,
`https://spacering.net`, then the other regions' `api`; it moves on only
after a network error or a 5xx answer, gives each attempt 5 s and at most
64 KiB, follows no redirect and sends no credential. It adopts and caches a
fetched configuration when it is valid and its `rev` is not lower than the
effective one. No signature is needed: the Host fetches it itself over HTTPS
from SpaceRing's own names, which is what vouches for the nodes it lists.

### 8.5 SRN pairing ticket

SpaceRing issues a pairing ticket to a Device signed in to a SpaceRing
account, for one Host of that account and one Device key
(`POST https://spacering.net/api/client/v1/relay/pair-ticket`, scope
`relay:pair`, body `{"host_id","device_pk"}`). The Device shows it to the
relay in its first frame (§5) and to the Host in msg1 (§9.3), which lets it
ask the Host for pairing without a pairing link. The ticket follows the
rules of §8.2 for its form and header: a compact JWS of at most 8192 bytes,
strict b64u segments, header `{"alg":"EdDSA","kid":"…","typ":"JWT"}` with
the same refusals, signed by a key of the same JWKS. Claims:

```json
{"iss":"https://spacering.net","aud":"codeg-relay-pair","sub":"<SRN number as decimal string>",
 "hid":"<hostId>","dpk":"<b64u X25519 public key, 32 B>","iat":0,"exp":0,"jti":"<b64u 16 random bytes>"}
```

Valid iff the signature verifies with the JWKS key `kid`, `iss` equals the
configured issuer, `aud == "codeg-relay-pair"` (`PAIR_TICKET_AUDIENCE`; a
single string, an array is rejected), `sub` is a canonical decimal u64,
`hid` is a well-formed hostId, `dpk` is the b64u of 32 bytes that are not a
small-order X25519 key (§9.2), `jti` is 1–64 characters of the b64u
alphabet (§1), `iat` and `exp` are integers in `0..=2^53-1` written as JSON
integer literals, `exp > iat`, `iat - 60 ≤ now < exp + 60`, and
`exp - iat ≤ 300` (`PAIR_TICKET_MAX_LIFETIME_SECS`; SpaceRing issues tickets
for 5 minutes). A ticket carries no `tier` or `lim`; other claims are
ignored. Because the two `aud` values differ, a relay token never passes as
a pairing ticket nor a pairing ticket as a relay token. `codeg-relay-proto`
implements these checks (`verify_pair_ticket`); the relay and the Host both
call it, then check the claims against what they know.

What a ticket binds: the account (`sub`), the Host (`hid`) and the Device's
Noise static key (`dpk`), for 5 minutes. It is single use, checked
separately by every relay (§5) and by the Host (§9.3): each records the
`jti` of every ticket it accepted, atomically with accepting it, keeps it
until `exp + 60`, when the ticket no longer verifies anyway, and refuses a
`jti` it holds. Neither drops an unexpired record to make room. A Device
requests a new ticket for every attempt to pair, and may show that ticket
to several nodes in one attempt (§9.3, account pairing step 3); the Host
accepts it at most once.

## 9. End-to-end encryption

### 9.1 Host identity

Ed25519 key pair (relay login, SRN registration) and X25519 key pair (Noise
static). `hostNoisePk` = b64u of the X25519 public key.

### 9.2 Noise

Noise revision 34. Handshake and transport messages are each carried in one
binary WebSocket frame (≤ 65535 bytes). Prologue:
`UTF8("codeg-relay/1\n" + hostId + "\n" + connId)`. The Device is the
initiator; the Host is the responder.

- Pairing: `Noise_IKpsk1_25519_AESGCM_SHA256`, PSK =
  `HKDF(S, "codeg-relay/psk", 32)`.
- Resume: `Noise_IK_25519_AESGCM_SHA256`.
- Account pairing (§9.3): `Noise_IK_25519_AESGCM_SHA256`, with the
  `hostNoisePk` the Device took from SpaceRing's host list.

Small-order keys: an X25519 public key of small order makes every DH with it
all zeros. Both sides refuse such a key wherever the peer supplies it — the
Host for the Device's ephemeral and static keys in msg1, the Device for
`hostNoisePk` and the Host's ephemeral key in msg2 — and abort the
handshake (vectors `x25519LowOrder`). An implementation whose X25519 does
not refuse them itself checks that the DH result is not all zeros.

Handshake payloads are UTF-8 JSON:

| Message | Pairing | Resume | Account pairing |
|---|---|---|---|
| msg1 (Device→Host) | `{"proto":[1],"name":"<device name>","ua":"<user agent>","tokenHash":"<b64u SHA-256(T)>"}` | `{"proto":[1],"tag":"…"}` | `{"proto":[1],"name":"<device name>","ua":"<user agent>","tokenHash":"<b64u SHA-256(T)>","ticket":"<SRN pairing ticket, §8.5>"}` (`Msg1Account`) |
| msg2 (Host→Device) | `{"proto":1,"hostVersion":"…","buildId":"…","hostName":"…","caps":[],"hostPk":"<b64u Ed25519 public key, 32 B>","noiseSig":"<b64u Ed25519 signature, 64 B>"}` | same | same |

`SAS = format("%06u", u32be(HKDF(handshakeHash, "codeg-relay/sas", 4)) mod 1000000)`,
where `handshakeHash` is the Noise `h` after the last handshake message.

`hostPk` and `noiseSig` bind the Host's Noise static key to its identity:
`noiseSig` is the Ed25519 signature, by the Host identity key, over
`UTF8("codeg-relay/noise\n") || hostNoisePk_raw_32_bytes`
(`NOISE_BINDING_CONTEXT`). Both are required in every msg2. In pairing the
Device checks, **before it shows the SAS**, that `hostId(hostPk)` equals the
pairing link's `hostId` and that `noiseSig` verifies with `hostPk` over the
X25519 key the handshake ran against. If either check fails it aborts:
it closes the connection, shows no SAS and stores nothing. A link that pairs
one Host's `hostId` with another key therefore fails, even through a relay
that cooperates with whoever forged it. An account pairing checks msg2 the
same way, against the `hostId` it asked to pair with, and aborts likewise.
(In resume the stored `hostNoisePk` already authenticates the Host.) The
shared vectors cover the signature (`noiseBinding`). The binding travels in msg2, which is encrypted, rather
than in the pairing link, so that the QR code does not grow; the vectors
`noiseBindingInvalid` list msg2 identities a Device must refuse.

### 9.3 Pairing

1. Host draws a 32-byte secret `S`; `gate = HKDF(S, "codeg-relay/gate", 32)`;
   it arms every online relay with `SHA-256(gate)`.
2. Pairing link: `<shell origin>/#pair=<b64u(UTF8(JSON))>` with JSON
   `{"v":1,"hostId","hostNoisePk","s":"<b64u S>","relays":[{"id","url"}],"name":"<host name>","exp":<unix s>}`.
   Decoders reject a link unless `hostId` is well formed, `hostNoisePk` and
   `s` are 32 bytes each, `relays` is non-empty with a non-empty `id` and a
   normalized origin (§1) as `url` in every entry, and `exp` is an integer
   with `0 ≤ exp ≤ 2^53 − 1`.
   The Shell origin follows the first online relay whose `/v1` features
   contain `shell` (SpaceRing first, then self-hosted in list order): for a
   SpaceRing node it is the Host's page origin
   `https://<hostId>.<shellDomain>` in the selected region (§13.1), for a
   self-hosted relay that relay's origin. `relays` lists only the SpaceRing
   node the Host is connected to and the online self-hosted relays;
   `pair.ok` delivers the full list (§10.3).

   Codeg app: on a phone the Shell also offers the link it was opened with
   to the Codeg app, as `https://codeg.app/add#d=<b64u(UTF8(JSON))>` with JSON
   `{"v":2,"link":"<the pairing link>"}`. The app claims that address
   whatever domain the relay is under, and pairs with `link` as if it had
   scanned it; Codeg Mobile up to 2.3.0 says the code is damaged or from a
   newer Codeg, and scans the QR code instead. (`"v":1` there is a direct-access invitation, not a relay's.)

   Page binding: when the first label of the page's host name is a
   well-formed hostId (a SpaceRing page origin), the Shell accepts only
   pairing links whose `hostId` equals that label, and rejects any other
   before it contacts a relay. On other page hosts (self-hosted relays) one
   origin stores one Host, and the Shell asks the user before a pairing link
   for another Host replaces the stored one.
3. The Device draws `T` (once per pairing) and an X25519 static key (kept),
   connects to the listed relays (first immediately, the rest 300 ms apart,
   stop starting new ones once one is `accepted`), and on each runs the
   pairing handshake.
4. The Host arbitrates atomically: as soon as a msg1 decrypts under the PSK
   of `S` (which proves its sender knows `S`) while `S` is unused, it marks
   `S` used by this `connId` — before it looks at the msg1 payload, so a
   payload it then refuses still spends `S` — and answers msg2; any other
   connection presenting the same `S` is closed with **4410** without msg2.
   The Device keeps the connection that delivered a valid msg2 and drops the
   others. After that `S` is never valid again; the Host arms a new `S`.
5. Right after msg2 the Host sends CTRL `pair.pending`. Both sides show the
   SAS; the Host user allows or denies within 5 minutes.
   - Allow → the Host stores the device (`noise_pk`, new `tag`,
     `token_hash`), syncs every relay, then sends CTRL
     `{"t":"pair.ok","tag":"…","relays":[…]}` followed by CTRL `ready`.
     The Device stores `{hostId, hostNoisePk, tag, T, relays, hostName}`.
   - Deny or timeout → CTRL `{"t":"pair.denied","reason":"denied"|"timeout"}`, close.
   - The connection drops before `pair.ok` → approval void (a stored row is
     deleted again).

Account pairing. A Device signed in to the SpaceRing account of a Host pairs
with it without a pairing link, through SpaceRing nodes only. It replaces
the secret `S` with a pairing ticket (§8.5) and the SAS with the account:

1. The Device lists the account's Hosts from SpaceRing
   (`GET https://spacering.net/api/client/v1/relay/hosts`, scope
   `relay:pair`), each with its `host_id`, `host_pk`, `noise_pk`
   (`hostNoisePk`), `noise_sig` (`noiseSig`) and region, which the Host
   reported when it fetched its relay token. It refuses an entry unless
   `hostId(host_pk)` equals `host_id` and `noise_sig` verifies with
   `host_pk` over `noise_pk` (§9.2). An entry without `noise_pk` is a Host
   too old for account pairing.
2. For one attempt the Device draws `T` and an X25519 static key (kept on
   success) and requests a ticket for the `hostId` and that key's public
   half (`dpk`).
3. It connects to the nodes of the Host's region, in the order the Host
   chooses its own node (§13.2), then those of the other regions, the first
   at once and the rest 300 ms apart, stopping once one is `accepted`, and
   sends `account` with the ticket (§5). On each accepted connection it runs
   `Noise_IK` against `hostNoisePk` (§9.2) with the `Msg1Account` payload,
   whose `ticket` is the same ticket.
4. The Host takes account pairings only on links where it sent the
   `account` cap (§3.1); on any other link it treats `conn.open` of kind
   `account` as a refused ticket (below). Before it sends msg2, it checks
   the ticket:
   - it verifies by §8.5 against its own copy of the JWKS
     (`https://spacering.net/.well-known/codeg-relay/jwks.json`, fetched
     every 10 min, at most once a minute on an unknown `kid`, the previous
     copy kept when a fetch fails), and refuses every ticket while the last
     successful fetch is more than 7 days old or the copy has no keys;
   - `sub` equals the account of the SRN relay token of the link that
     carried this connection, as the link recorded it at its login or its
     latest accepted `auth.refresh` — not the account the Host is signed in
     to at the time of the check;
   - `hid` equals its own hostId;
   - `dpk` equals the Device's static key that msg1 delivered;
   - `iat` is not earlier than the start of the Host process, so a restart
     (which forgets the recorded ids) does not reopen a ticket to replay;
   - its `jti` is unused: the Host records it atomically, in one in-memory
     set shared by all its SpaceRing links, until `exp + 60`, and refuses a
     `jti` the set holds.

   Any failure: the Host closes the data connection with 4401 (reason
   `bad_ticket`) without sending msg2; it records the `jti` only when every
   other check passed. The relay passes 4401 to the Device (§4).
5. The Host sends msg2; the Device checks it as in pairing (§9.2: `hostPk`
   and `noiseSig` against the `hostId` it asked for) and aborts otherwise.
6. Approval follows step 5 of pairing, without a SAS: the Host sends CTRL
   `pair.pending`; the Host user sees that a device of the Host's SpaceRing
   account, named by msg1's `name`, asks to connect, and allows or denies
   within 5 minutes. The Host allows at once, without asking, only when its
   owner turned on the setting that devices of the same SpaceRing account
   need no confirmation (off by default); otherwise no other rule of the
   Host lets an account pairing skip the question. Then `pair.ok` and
   `ready`, or `pair.denied`, exactly as in pairing, and a connection that
   drops before `pair.ok` voids the approval. The Host stores the device as
   in pairing (`noise_pk`, new `tag`, `token_hash`); the Device stores the
   same as after pairing.

### 9.4 Resume

The Device connects with `resume{tag, T}` and runs `Noise_IK` with the stored
`hostNoisePk`. The Host looks up the device by its Noise static key; it
continues only if the row exists and its `tag` equals the `tag` of `conn.open`
and of msg1. Then the first transport message is CTRL `ready`; otherwise CTRL
`{"t":"auth.fail","reason":"unknown_device"}` and close 4403.

## 10. Tunnel (inside Noise transport messages)

### 10.1 Frame

Each Noise transport plaintext is exactly one frame:

```
[u8 op][u8 flags][u32be stream][u32be len][payload: len bytes][zero padding]
```

The plaintext length (header + payload + padding) is the smallest of
`{256, 1024, 4096, 16384, 65519}` that fits; `len ≤ 65509`. Receivers ignore
padding content but reject `len` larger than the remaining bytes, a
plaintext whose length is not exactly that size for `len`, an unknown op,
reserved flag bits, an op on the wrong kind of stream (stream 0 for
connection-level ops, non-zero for the others) and a fixed-size payload of
another length (vectors `frameInvalid`).

| op | hex | stream | payload |
|---|---|---|---|
| `CTRL` | 0x01 | 0 | JSON (§10.3) |
| `HTTP_OPEN` | 0x02 | s | JSON `{"method","path","query","headers":[[name,value],…]}` (`query` without `?`, may be empty) |
| `RESP_OPEN` | 0x03 | s | JSON `{"status":200..599,"headers":[[name,value],…]}` |
| `WS_OPEN` | 0x04 | s | JSON `{"path","query","protocols":[…]}`; `path` ∈ `/ws/events`, `/ws/browser-tunnel` |
| `WS_ACCEPT` | 0x05 | s | JSON `{"protocol":string\|null}` |
| `WS_REJECT` | 0x06 | s | JSON `{"status":u16}`; the stream is released |
| `DATA` | 0x07 | s | bytes |
| `WS_CLOSE` | 0x08 | s | JSON `{"code":u16,"reason":"…"}` |
| `RESET` | 0x09 | s | empty |
| `CREDIT` | 0x0A | s | `u32be bytes` |
| `REKEY` | 0x0B | 0 | empty |
| `PING` | 0x0C | 0 | 8 bytes |
| `PONG` | 0x0D | 0 | the 8 bytes of the PING |

Flags: `FIN = 0x01`, `BINARY = 0x02`; other bits must be zero.

### 10.2 Streams

- Only the Device opens streams, with odd ids 1, 3, 5, … (strictly
  increasing). Stream 0 carries CTRL, REKEY, PING, PONG.
- At most 128 streams of a tunnel are open at once (opened and not yet
  released). The Device queues further opens; the Host answers an open
  beyond the limit with `RESET` (HTTP) or `WS_REJECT` 503 (WebSocket) and
  keeps the tunnel, unless as many frames as the limit are already queued
  ahead of `DATA`: then it closes the tunnel with 4400.
- HTTP: `HTTP_OPEN` (with `FIN` = no request body) → request `DATA*` (last
  one with `FIN`; an empty `DATA` with `FIN` is allowed) → `RESP_OPEN` (with
  `FIN` = no response body) → response `DATA*` with `FIN`. The stream is
  released when both directions finished or on `RESET`. Requests carrying an
  `Upgrade` header get `RESP_OPEN 400`.
- WebSocket: `WS_OPEN` → `WS_ACCEPT` or `WS_REJECT`. Each WS message is one
  or more `DATA` frames, the last with `FIN`; `BINARY` set on every frame of a
  binary message. `WS_CLOSE` from each side once; the stream is released
  after both. `RESET` maps to close code 1006.
- Flow control: every stream has a send window of 262144 bytes and the
  connection a send window of 4194304 bytes, both counted in `DATA` payload
  bytes. A sender may send `DATA` of `n` bytes only if both windows are ≥ `n`
  and decrements both. The receiver, **for each DATA frame it consumes**,
  sends `CREDIT` on that stream with the frame's `n`, which restores both
  windows. A stream whose `DATA` has been blocked by a window for 30 s
  closes the tunnel (counted per stream: progress on other streams does not
  reset it), as does one transport message (a single padded frame, at most
  64 KiB) that the socket has not finished taking after 30 s (close 4408).
  `CTRL`, `CREDIT`, `REKEY`, `PING`, `PONG` are never flow-controlled and are
  sent ahead of queued `DATA`.
- Reassembly limits: one WS message ≤ 64 MiB; all partial messages of a
  tunnel ≤ 96 MiB. Exceeding either closes the tunnel.
- Any decryption failure, unknown op, bad flags, frame on an unknown or
  released stream (except a `CREDIT`/`RESET` racing a release), or a frame
  the state machine does not allow closes the tunnel (WebSocket close 4400).

### 10.3 CTRL messages (JSON with `"t"`)

| t | Dir | Fields |
|---|---|---|
| `ready` | H→D | `hostVersion`, `buildId`, `hostName` |
| `pair.pending` | H→D | — |
| `pair.ok` | H→D | `tag`, `relays:[{id,url}]` |
| `pair.denied` | H→D | `reason` |
| `auth.fail` | H→D | `reason` |
| `relays.update` | H→D | `relays:[{id,url}]` |
| `bye` | both | `reason`: `shutdown` (D→H only: the Device closes), `revoked`, `update_host`, `update_shell` (H→D). A Host shutting down or turning relay access off sends no `bye`; it closes with 1001. |
| `presence` | D→H | `visible: bool`: whether the Shell page is visible. Sent once right after the Device received `ready`, then on every visibility change. Allowed only in `ready`; earlier it is a protocol error (4400). The Host sends no push notification (§14) to a Device whose page is visible. |

`relays` (in `pair.ok` and `relays.update`) is the order in which the Host
suggests the Device try relays on resume, at most 16 entries
(`DEVICE_RELAYS_MAX`). The Device stores it as given and treats ids as
opaque; the Host uses `srn-<nodeId>` for SpaceRing nodes and `own-<id>` for
self-hosted relays (§13.3 for the order). The Host queues the first CTRL
messages of a tunnel in a fixed order, before it lets any stream through:
in pairing, on approval, `pair.ok` then `ready`; in resume `ready` then
`relays.update`.
After that it sends `relays.update` whenever the list or its order changes.

### 10.4 State machine

```
pairing: handshake done → awaiting_approval (only CTRL pair.pending/pair.ok/pair.denied from the Host)
         → pair.ok then ready → ready
resume:  handshake done → first transport message is CTRL ready or auth.fail → ready
ready:   HTTP_OPEN / WS_OPEN allowed; CTRL presence allowed (D→H)
```

An account pairing (§9.3) follows the `pairing` line.

The Host accepts no stream before it sent `ready`; the Device opens none
before it received `ready`. `PING`, `PONG`, `CREDIT`, `REKEY` are allowed in
every state after the handshake.

Liveness: each side sends `PING` on its own schedule and closes the tunnel
when it has received nothing at all for its idle limit.

| Side | `PING` every | Idle limit |
|---|---|---|
| Device, page visible | 10 s | 25 s |
| Device, page hidden | 25 s | 60 s |
| Host | 25 s | 60 s |

Every `PING` is answered at once with a `PONG` carrying its 8 bytes, however
often it comes; the Host keeps the longer limit to tolerate the timer
throttling of background pages. When its page becomes visible again, the
network comes back (`online`) or the page is restored from the back-forward
cache, the Device sends a `PING` at once, and if nothing arrives within
5 s it closes the tunnel and resumes immediately, without backoff.

### 10.5 Rekey

A sender emits `REKEY` under the old key and then calls Noise `Rekey()` on its
sending cipher; the receiver calls `Rekey()` on its receiving cipher after
decrypting it. Each side rekeys its sending direction after 1 GiB or 1 hour.
Noise `Rekey(k)`: `k' = first 32 bytes of ENCRYPT(k, n = 2^64−1, ad = empty, plaintext = 32 zero bytes)`;
the nonce counter is not reset.

## 11. Host bridge rules

- Request headers forwarded: `content-type`, `content-length`, `accept`,
  `accept-language`, `range`, `if-none-match`, `if-modified-since`,
  `if-range`, `x-codeg-*`. Everything else is dropped, and the bridge sets
  `authorization: Bearer <in-process relay token>`, `host: relay.invalid`
  and `accept-encoding`: `gzip` when the Device's own `accept-encoding`
  takes `gzip` (not with `q=0`) and the request has no `range`, otherwise
  `identity`. The Shell asks for `gzip` on every other request and decodes
  the body itself (`DecompressionStream`), dropping `content-encoding` and
  `content-length` before anything else sees the response.
- Response headers forwarded: `content-type`, `content-length`,
  `content-disposition`, `content-range`, `accept-ranges`, `etag`,
  `last-modified`, `cache-control`, `location` (made relative when it points
  at the Host), `x-codeg-*`, and `content-encoding: gzip` when the request
  asked for it. `set-cookie`, any other `content-encoding` and hop-by-hop
  headers are dropped.
- Routes that are forbidden through a relay answer 403: relay, device and
  SRN management, direct-access device management and pairing
  (`/api/direct_devices_*`, and the Codeg app's token-less
  `/api/direct/pair`), web-service token and access settings, SRN account
  endpoints, `/auth/srn/*`. Events of direct-access pairing
  (`direct-pairing://*`) are not sent to a relayed event socket either.
- The bridge marks every request it forwards with the Device the tunnel
  belongs to (inside the Host, never taken from a request header). Push
  subscription routes (`/api/push_*`) serve only requests carrying that mark
  and answer 403 to any other.
- `SW_MAX_REQUEST_BODY = 104857600` (100 MiB) bounds request bodies the
  Shell service worker forwards; every Host route outside `shellUpload` has a
  body limit ≤ this. `SHELL_UPLOAD_MAX_FILE = 536870912` (512 MiB).

## 12. Shell ↔ App contract

This contract is the only coupling between a Shell (versioned with the relay)
and an App (versioned with the Host). It changes only with a new iframe name.

- The Shell creates the App iframe with `name="codeg-relay-app/1"` and
  `src="/"` (same origin). Every App request goes through the Shell's service
  worker and tunnel, except WebSockets and `shellUpload`.
- Handshake: the App creates a `MessageChannel` and calls
  `parent.postMessage({type:"codeg-relay-hello",v:1}, location.origin, [port2])`.
  The Shell accepts it only from its own iframe's window and answers on the
  port `{type:"hello-ack",v:1,hostVersion,hostName,features:[…]}`.
  `features` (absent from older Shells) lists what the Shell understands
  beyond the messages below: `http`, `tunnel-ready` and `locale`. The Shell
  and the App ship separately (with the relay and with the Host), so an App
  uses a capability only when the Shell lists it, and each side ignores
  message types it does not know.
- Language (`locale`): the App posts `{type:"locale",locale}` (`en`,
  `zh-CN`, `zh-TW`, `ja`, `ko`, `es`, `de`, `fr`, `pt`, `ar`) at start and
  whenever its language changes; the Shell shows its own screens in it and
  keeps it for its next start. A pairing link may also name it before the
  fragment, `https://<shell origin>/?hl=<locale>#pair=…`: the Shell takes it
  and removes it from the address. Until either has happened the Shell goes
  by the browser's languages.
- WebSocket over the port (`id` is a string chosen by the App):

| App → Shell | Shell → App |
|---|---|
| `{type:"ws-open",id,path,query,protocols}` | `{type:"ws-accept",id,protocol}` / `{type:"ws-reject",id,status}` |
| `{type:"ws-send",id,data}` (`string` or `ArrayBuffer`) | `{type:"ws-message",id,data}` |
| `{type:"ws-close",id,code,reason}` | `{type:"ws-close",id,code,reason,wasClean}` |
| | `{type:"ws-error",id}` (followed by `ws-close` 1006) |

- Upload: App → `{type:"upload",id,path,fields:[[name,value],…],files:[{field,file:File}]}`;
  Shell → `{type:"upload-progress",id,sent,total}`* then
  `{type:"upload-done",id,status,headers:[[name,value],…],body:string}` or
  `{type:"upload-error",id,code:"too_large"|"tunnel"|"aborted",message}`.
  App → `{type:"upload-cancel",id}`. The Shell builds the
  `multipart/form-data` body itself (fields first, then files in order),
  reads files in 61440-byte slices, rejects any file larger than
  `SHELL_UPLOAD_MAX_FILE` with `too_large` before sending anything.
- HTTP through the service worker: the App may send
  `x-codeg-timeout-ms: <ms>` with any request, the time it waits for the
  request itself. The worker then waits for the response head that long plus
  10 s (at least 60 s, at most 2 h), and 60 s for a request without it (older
  Apps), so the App's own timeout fires first; on its own timeout it answers
  `504` and resets the tunnel stream. The tunnel has no response-head
  timeout of its own (a dead tunnel is caught by `PING`, §10.4). A request
  the App aborts is reset on the tunnel, so the Host stops working on it.
  The header reaches the Host like any `x-codeg-*` header (§11).
- HTTP over the port (`http`): for calls that may outlive a service worker
  fetch event (browsers stop one after about 5 minutes), App →
  `{type:"http",id,method,path,query,headers:[[name,value],…],body}` (`body`
  an `ArrayBuffer` or `null`); Shell → `{type:"http-done",id,status,headers,body}`
  with the whole response (at most 64 MiB) or
  `{type:"http-error",id,code:"too_large"|"tunnel",message}`. App →
  `{type:"http-cancel",id}` resets the tunnel stream. The Shell sets no
  deadline; the App's own timeout cancels the call.
- Tunnel loss: the Shell sends `ws-close` (1006) for every open socket; the
  App's normal reconnect logic reopens them after the Shell resumes. With
  `tunnel-ready`, the Shell also sends `{type:"tunnel-ready"}` every time its
  tunnel becomes ready (the first time and after each resume) while the
  App's port exists, and the App reconnects its sockets at once instead of
  waiting out its backoff.
- Open a conversation: Shell → App `{type:"open-conversation",conversationId}`,
  where `conversationId` is the Host's integer conversation id (for example
  from a push notification the user clicked, §14). The App's
  `codeg-relay-hello` is its "ready" signal: the Shell queues the request
  until the App's port exists, and drops it if the Host the tunnel is
  connected to is not the Host the request was made for. The App opens that
  conversation, or its home view when the conversation does not exist. An
  App embedded in the Shell sends `codeg-relay-hello` as soon as it starts,
  so that requests reach it on a cold start too.

## 13. SpaceRing regions and nodes (informative)

This section describes how Codeg uses the region configuration (§8.4). Node
selection is local Host behavior; relays and Devices need none of it beyond
the normative rules above.

### 13.1 Page origins

Each Host has one page origin per region, `https://<hostId>.<shellDomain>`,
for example `https://<hostId>.kr.relay.codeg.app`. It only delivers the
Shell; the nodes serve it (§2), and with their page domain set they serve
Shell documents under page origins only. QR codes, bookmarks and home-screen icons
point at it, and the Device keeps its keys, its pairing record, its service
worker and its push subscription there. After loading, the Device connects
to node origins directly, never to the page origin. Browsers isolate storage
by origin, so one browser can pair any number of Hosts without one record
overwriting another, and a Host can move between nodes and regions without
its Devices pairing again.

A Device's page origin is fixed when it pairs, from the region selected at
that time. If the Host later switches region, already paired Devices keep
their page origin (served from their cache, or by the nodes, which keep
serving retired regions' page domains) and find the Host through their relay
list; Devices paired afterwards get the new region's page origin.

DNS queries and TLS SNI reveal the hostId; it identifies no user.

### 13.2 Node choice on the Host

The Host connects to exactly one node of its selected region at a time. It
orders the region's nodes by weighted rendezvous hashing:

```
x     = u64be(SHA-256(UTF8("codeg-relay/hrw\n" + hostId + "\n" + nodeId))[0..8])
u     = (x + 0.5) / 2^64
score = weight / −ln(u)
```

Highest score first; when all weights are equal the Host compares `x`
directly (no floating point); equal scores order by node id ascending. A
node is first for a share of Hosts proportional to its weight; adding or
removing one node moves only the Hosts for which that node is or becomes
first, and the Hosts of a failed node spread over the others.

- Each round tries the nodes in this order, skipping nodes that failed in
  this round and nodes that sent `drain` within the last
  `max(graceMs, 2 min)`.
- A node fails when the link is not `ready` 35 s after the Host started to
  dial it with a token in hand (longer than one whole login attempt, dial
  15 s and login 15 s, so a slow network is not cut off; time spent getting
  a token does not count), or at once when an attempt's upgrade is refused
  with an HTTP 5xx (the node's front reaching no relay, or the relay at its
  socket cap). `drain`, or the node leaving the configuration, moves the
  Host on at once.
  4401, 4403, 4409, 4413 and 4429 are not node failures.
- When the whole round failed, the Host backs off and starts a new round
  from the first node.
- Once connected the Host stays, even if a node ranked higher comes back or
  is added; it chooses again only on its next reconnect.
- On moving, the Host waits for the old link to end, invalidates it (§3.2),
  closes its tunnels unless it left because of `drain`, connects to the
  next node, then syncs devices, arms pairing, pushes `relays.update` and
  refreshes its QR code.

Switching region: the Host first connects to the new region (keeping the old
link working meanwhile); if a node there is `ready` within 15 s it stores
the new region, pushes `relays.update`, refreshes its QR code, then stops
the old link and closes its tunnels; otherwise it stays in the old region.
When the old region was unreachable anyway it switches directly. A region
marked `retired` keeps working; a selected region that disappears from the
configuration stops the SpaceRing link until the user picks another.

The Host refreshes the configuration (§8.4) after the first `ready` of its
SpaceRing link in each run, when a token answer's `regionsRev` is higher
than its effective `rev`, and when the user asks (merged, at least 10 s
apart). It measures a region's latency with `GET https://<shellDomain>/v1/ping`.

### 13.3 The Device relay list

The SpaceRing part of the list the Host sends Devices (§10.3), without
duplicates:

1. the node the Host is connected to, or the first in its order when it is
   connected to none;
2. the next nodes of the selected region in the Host's order, up to 3 nodes
   of that region in total;
3. for every other region, in configuration order and skipping `retired`
   ones, its first 2 nodes in the Host's order for that region.

The SpaceRing and self-hosted parts are merged in the Host's relay order,
and the list is cut to 16 entries, dropping other regions' nodes from the
end first. With SpaceRing off or no region selected the SpaceRing part is
empty.

The Device races the list in order as usual (§9.3): its first attempt goes
to the Host's node; a node the Host is not on answers 4404 quickly and the
race goes on. The nodes of other regions let a Device that was offline while
the Host switched region find it.

### 13.4 Device last resort: the catalog

The list is short; a Host can end up on a node outside it (after several
failures in a row, or nodes added or removed while a Device was offline).
On a SpaceRing page origin (first host label a hostId), when a whole resume
round fails and its aggregate outcome is "Host offline" or "unreachable",
at most once every 60 s, the Device:

1. fetches `GET /__relay/regions` from its own page origin (404, as on
   self-hosted relays: skip);
2. keeps the node urls that are `https` origins, under any domain, at most
   64;
3. drops the nodes it already tried, puts its page's region first, and tries
   the rest in batches of 4 (300 ms apart within a batch), stopping at the
   first that is `accepted`.

The Host then pushes its `relays.update` as on every resume, and the Device
is back on the short list. An `auth.fail` from the Host, or 4403 from every
relay, still means the Device was removed and never triggers the catalog.

## 14. Web Push (Host → Shell service worker)

A Host sends notifications to Devices paired through a relay as Web Push,
directly to each Device's push service: the payload is encrypted with
`aes128gcm` (RFC 8291) for the subscription's `p256dh` and `auth`, and the
request carries VAPID (RFC 8292, ES256) with the Host's own P-256 key. The
push service can read neither the content nor forge it. Requests use
`TTL: 86400`, `Urgency: high` for `permission_request` and
`question_request`, and follow no redirect.

The plaintext is UTF-8 JSON of at most 1 KiB:

```json
{"v":1,"hostId":"…","kind":"turn_complete","conversationId":42,"title":"…","agent":"…","at":0}
```

- `kind`: `turn_complete`, `permission_request`, `question_request`,
  `error`, or `test` (a test push; `conversationId` is not used).
- `reason` and `source`, on a `question_request` only: the conversation
  stopped because what it ran on (`source`, its name) can't be used, and
  waits for a choice of what to go on with. `reason` is `usage_limit`,
  `no_balance`, `signed_out`, `key_refused`, `service_down`, `removed`,
  `turned_off`, `not_in_this_folder` or `other`; a Device words one it does
  not know as `other`, and one that knows neither field shows an ordinary
  question.
- `title`, `agent` and `source` are left out when the Device chose to hide
  content.
- The service worker writes the notification text itself, in the Shell's
  language; the Host does not know the Device's language.

On a click, the service worker compares `hostId` with the Host stored for
its origin. If they match it focuses (or opens) the Shell page, which
forwards `open-conversation` to the App (§12); otherwise, and for `test`, it
only focuses or opens the page, since conversation ids are local to a Host.
