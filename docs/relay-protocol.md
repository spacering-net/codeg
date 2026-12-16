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

## 1. Encodings and identifiers

| Name | Definition |
|---|---|
| `b64u` | Base64url, RFC 4648 §5, **no padding**. Decoders reject padding and non-alphabet characters. |
| `hostId` | `base32lower(SHA-256(hostEd25519Pk)[0..16])`: RFC 4648 base32 alphabet, lowercase, no padding, 26 characters. Computed by whoever needs it; never trusted from the wire. |
| `connId` | 16 random bytes, b64u (22 chars). Chosen by the relay. |
| `ticket` | 32 random bytes, b64u. Chosen by the relay. |
| device `tag` | 16 random bytes, b64u. Chosen by the Host at approval. |
| device token `T` | 32 random bytes chosen by the Device. `tokenHash = b64u(SHA-256(T))`. |
| access key | `crk_` + b64u(32 random bytes). The relay stores `SHA-256(key)` only. |
| relay origin | `scheme "://" host [":" port]`: lowercase scheme and host, IDN to punycode, default port (443 for https/wss, 80 for http/ws) removed, `wss`→`https` and `ws`→`http`, no path, no trailing slash. Two origins are equal iff their normalized strings are equal. |
| timestamps | Unix seconds (integer) unless the field name ends in `Ms`. |

`HKDF(ikm, info, L)` is HKDF-SHA256 with an **empty salt**, `info` the
UTF-8 bytes of the given string, output length `L` bytes.

## 2. Relay HTTP surface

| Request | Response |
|---|---|
| `GET /v1` | `200 {"protocol":1,"features":[…],"auth":"access-key"\|"srn","version":"x.y.z"}`. Features in v1: `access-key` or `srn-token` (exactly one), `shell`, `drain`. Clients decide by features, never by version. |
| `GET /v1/ping` | `204` |
| `GET /healthz` | `200 ok` |
| `GET /metrics` | Prometheus text, counters and gauges only; host ids appear only as an 8-char hash prefix. |
| `GET /__relay/sw.js` | The Shell service worker, header `Service-Worker-Allowed: /`, `Cache-Control: no-cache`. |
| `GET /sw.js` | Always `404`. |
| `GET /__relay/*` | Shell assets. |
| any other `GET` | If `Accept` contains `text/html`: the Shell `index.html` (`Cache-Control: no-cache`); else `404`. |
| `WSS /v1/host` | Host control connection (§3). |
| `WSS /v1/host/data/{connId}` | Host data connection (§4). |
| `WSS /v1/connect/{hostId}` | Device connection (§5). |

Clients never follow redirects when talking to a relay. Every response
carries `X-Content-Type-Options: nosniff`; Shell documents carry
`Content-Security-Policy: default-src 'self'; connect-src 'self' wss: https:; frame-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; worker-src 'self'`
and `Referrer-Policy: no-referrer`. Responses to the App (from the SW) are not
subject to this policy (they are synthesized by the SW from the Host).

## 3. Host control connection `WSS /v1/host`

All control frames are WebSocket **text** frames holding one JSON object with
a `"t"` field. Unknown fields are ignored; unknown `t` values are a protocol
error (close 4400). Maximum control frame 16 KiB.

### 3.1 Login

1. Host → `{"t":"hello","v":1,"hostPk":"<b64u Ed25519 public key, 32 B>","caps":[]}` (within 10 s of upgrade).
2. Relay → `{"t":"challenge","nonce":"<b64u 32 random bytes>"}`
3. Host → `{"t":"auth","sig":"<b64u Ed25519 signature>","cred":CRED}` where
   `CRED` is `{"type":"access-key","key":"crk_…"}` or `{"type":"srn","token":"<JWS>"}`.
   The signed message is the bytes
   `UTF8("codeg-relay/1\n" + relayOrigin + "\n") || nonce_raw_32_bytes`, where
   `relayOrigin` is the normalized origin of the relay as the Host addressed
   it (the relay compares against its configured public origin).
4. Relay checks the signature, then the credential:
   - access key: constant-time compare of `SHA-256(key)` with the stored hash;
   - SRN token: §8.2, plus `hid == hostId`.
   Success → `{"t":"ready","hostId":"…","limits":LIMITS,"features":[…],"expiresAt":<exp or null>}`.
   Failure → `{"t":"error","code":C,"message":"…"}` then close (`bad_signature`/`bad_key`/`bad_token`/`token_expired` → 4401; `tier_denied` → 4403; `host_limit` → 4413; rate limited → 4429).
5. One control connection per `hostId`. A newly authenticated connection
   replaces the old one; the old one receives close **4409**.

`LIMITS` = `{"hosts":u32,"devices":u32,"conns":u32,"bps":u64}`; `bps = 0`
means unlimited. Access-key relays default to
`{"hosts":0,"devices":64,"conns":64,"bps":0}` (`hosts` 0 = not applicable).

### 3.2 Lifecycle

When a control connection ends for any reason (close, ping timeout,
replacement, token expiry), the relay immediately closes every data and
device connection of that Host (close 1001), drops unused tickets, the pairing
gate and the device list. Exception: after `drain`, already spliced
connections stay until `graceMs` elapses.

### 3.3 Frames after `ready`

| Dir | Frame | Meaning |
|---|---|---|
| H→R | `{"t":"pair.arm","gateHash":"<b64u SHA-256(gate)>","exp":<unix s>}` | One pairing gate per Host (replaces any previous). The relay clamps `exp` to ≤ now + 300 s. In memory only. |
| H→R | `{"t":"pair.disarm"}` | Remove the gate. |
| H→R | `{"t":"devices.sync","rev":u64,"devices":[{"tag":"…","tokenHash":"…"}]}` | Full replacement. Sent after every `ready` and on every change. |
| R→H | `{"t":"devices.synced","rev":u64}` | Accepted. |
| R→H | `{"t":"devices.rejected","rev":u64,"code":"device_limit","max":u32}` | List longer than `limits.devices`; relay keeps the previous list. Host trims to `max` and resends. |
| H→R | `{"t":"auth.refresh","token":"<JWS>"}` | SRN only, sent ≥ 3 min before `expiresAt`. The new token must carry the same `hid` and `sub`, else close 4401. New limits below current use (more of the account's Hosts online than `lim.hosts`, or a synced device list longer than `lim.devices`) → `error` `host_limit` / `device_limit` and close 4413; connections above a lowered `conns` finish normally. Relay answers `{"t":"auth.ok","expiresAt":…}`. Token expiry without refresh → close 4401. |
| R→H | `{"t":"conn.open","connId":"…","ticket":"…","kind":"pair"\|"resume","tag":"…"?}` | A Device passed the gate; `tag` present for `resume`. The Host opens a data connection within 10 s. |
| R→H | `{"t":"conn.gone","connId":"…"}` | The Device side closed before or after splicing. |
| R→H | `{"t":"drain","graceMs":u32}` | The relay is going down; see §7. |
| both | `{"t":"ping","n":u64}` / `{"t":"pong","n":u64}` | Every 30 s from either side; no frame of any kind for 45 s → close 4408. |
| R→H | `{"t":"error","code":"…","message":"…"}` | Informational, followed by a close when fatal. |

## 4. Host data connection `WSS /v1/host/data/{connId}`

First frame (text, within 10 s): `{"t":"ticket","ticket":"…"}`. The ticket is
single use, bound to the current control connection and this `connId`, and
expires 10 s after `conn.open`. A bad ticket → close 4401. On success the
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

On success the relay sends the Host `conn.open`, waits for the Host's data
connection (≤ 10 s, else close 4408), splices, then sends the Device
`{"t":"accepted","connId":"…"}`. From then on only binary frames. Failures
close without involving the Host: Host offline 4404; gate mismatch, gate
used or expired 4401; unknown tag or token mismatch 4403
(`unknown_device`); `limits.conns` reached 4413; rate limited 4429.

## 6. Close codes

| Code | Meaning |
|---|---|
| 4400 | Protocol error |
| 4401 | Invalid or expired credential |
| 4403 | Refused (unknown device, tier does not allow) |
| 4404 | Host not online |
| 4408 | Timeout |
| 4409 | Replaced by a newer control connection |
| 4410 | `pair_superseded`: another connection won this pairing secret (sent by the Host on its data connection; the relay passes it to the Device) |
| 4413 | Over a limit |
| 4429 | Rate limited |
| 4503 | Relay draining |

## 7. Limits and drain

- Pre-auth: per IP ≤ 8 concurrent unauthenticated sockets and ≤ 60 new
  sockets per minute; first frame within 2 s (Device) / 10 s (Host);
  control frames ≤ 16 KiB; binary frames ≤ 65535 bytes.
- Per Host: `limits.devices` synced devices, `limits.conns` concurrent spliced
  Device connections, `limits.bps` token bucket over both directions (bucket
  size 1 s of traffic).
- Pairing gate failures: ≤ 5 per IP per minute (4429 after).
- SRN: at most `limits.hosts` concurrent control connections with the same
  `sub` on this relay (4413).
- `drain`: on SIGTERM the relay sends `drain{graceMs:30000}` to every Host,
  stops accepting new Device connections (4503), keeps spliced ones for
  `graceMs`, then exits.

## 8. Credentials

### 8.1 Access key (self-hosted relay)

Generated at first start (`crk_…`), printed once as
`https://<public origin>/#key=crk_…` and stored hashed in `<data>/relay.json`
(mode 0600). `codeg-relay key rotate` replaces it. `CODEG_RELAY_ACCESS_KEY`
overrides it. The Host sends the key only to the relay whose normalized
origin matches the link it came from.

### 8.2 SRN relay token

Compact JWS. Header: `{"alg":"EdDSA","kid":"…","typ":"JWT"}`; any other
`alg`, a missing `kid` or any `crit` → reject. Claims:

```json
{"iss":"https://spacering.net","aud":"codeg-relay","sub":"<SRN number as decimal string>",
 "hid":"<hostId>","tier":"free"|"paid","lim":{"hosts":2,"devices":4,"conns":4,"bps":2097152},
 "iat":0,"exp":0,"jti":"…"}
```

Valid iff signature verifies with the JWKS key `kid`, `iss` equals the
configured issuer, `aud == "codeg-relay"` (a single string; an array is
rejected), `sub` is a canonical decimal u64 (no sign, no leading zeros), `hid`
is a well-formed hostId, `iat - 60 ≤ now < exp + 60`, and `exp - iat ≤ 3600`.
`tier` is informational: unknown values are accepted. JWKS: `GET https://spacering.net/.well-known/codeg-relay/jwks.json`
→ `{"keys":[{"kty":"OKP","crv":"Ed25519","x":"<b64u>","kid":"…","alg":"EdDSA","use":"sig"}]}`.
The relay caches it 10 min, refetches at most once a minute on an unknown
`kid`, keeps the cache on fetch failure, and refuses new Host logins while the
cache is empty.

A Host sends SRN tokens only to relays that are both in the SRN-provided
relay list and whose host ends with `.spacering.net` (debug builds may
override the suffix with `CODEG_SRN_RELAY_SUFFIX`).

### 8.3 SRN registration (Host → SpaceRing)

`POST https://spacering.net/api/client/v1/relay/hosts`, `Authorization:
Bearer <desktop/server login token>`, scope `relay:host`, body
`{"host_id":"…","host_pk":"<b64u Ed25519>","name":"…","ts":<unix s>,"sig":"<b64u>"}`
with `sig` over `UTF8("codeg-relay/register\n" + srn + "\n" + host_id + "\n" + ts)`
(`srn` = the account's SpaceRing number in decimal; `ts` in decimal). The
server requires `|ts − now| ≤ 300` and `host_id == hostId(host_pk)`.
Responses: `200 {"host_id","status":"created"|"existing"|"restored"}`;
`409 {"error":"host_taken"}`; `403 {"error":"host_removed"}`;
`403 {"error":"host_limit","hosts":[{"host_id","name","created_at"}]}`;
`403 {"error":"insufficient_scope"}`; `401`.

`POST https://spacering.net/api/client/v1/relay/token`, same auth, body
`{"host_id":"…"}` → `200 {"token","expires_at","tier","limits":LIMITS,"relays":[{"id","url","name","region"}]}`;
`404 {"error":"host_not_registered"}`, `403 {"error":"host_removed"}`,
`403 {"error":"insufficient_scope"}`, `401`. Never registers implicitly.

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

Handshake payloads are UTF-8 JSON:

| Message | Pairing | Resume |
|---|---|---|
| msg1 (Device→Host) | `{"proto":[1],"name":"<device name>","ua":"<user agent>","tokenHash":"<b64u SHA-256(T)>"}` | `{"proto":[1],"tag":"…"}` |
| msg2 (Host→Device) | `{"proto":1,"hostVersion":"…","buildId":"…","hostName":"…","caps":[]}` | same |

`SAS = format("%06u", u32be(HKDF(handshakeHash, "codeg-relay/sas", 4)) mod 1000000)`,
where `handshakeHash` is the Noise `h` after the last handshake message.

### 9.3 Pairing

1. Host draws a 32-byte secret `S`; `gate = HKDF(S, "codeg-relay/gate", 32)`;
   it arms every online relay with `SHA-256(gate)`.
2. Pairing link: `https://<shell origin>/#pair=<b64u(UTF8(JSON))>` with JSON
   `{"v":1,"hostId","hostNoisePk","s":"<b64u S>","relays":[{"id","url"}],"name":"<host name>","exp":<unix s>}`.
   The Shell origin is the first online relay whose `/v1` features contain
   `shell` (SRN first, then self-hosted in list order).
3. The Device draws `T` (once per pairing) and an X25519 static key (kept),
   connects to the listed relays (first immediately, the rest 300 ms apart,
   stop starting new ones once one is `accepted`), and on each runs the
   pairing handshake.
4. The Host arbitrates atomically: on a valid msg1 for `S` while `S` is
   unused, it marks `S` used by this `connId` and answers msg2; any other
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
padding content but reject `len` larger than the remaining bytes and a
plaintext whose length is not exactly that size for `len`.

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

### 10.4 State machine

```
pairing: handshake done → awaiting_approval (only CTRL pair.pending/pair.ok/pair.denied from the Host)
         → pair.ok then ready → ready
resume:  handshake done → first transport message is CTRL ready or auth.fail → ready
ready:   HTTP_OPEN / WS_OPEN allowed
```

The Host accepts no stream before it sent `ready`; the Device opens none
before it received `ready`. `PING`, `PONG`, `CREDIT`, `REKEY` are allowed in
every state after the handshake. PING every 25 s from both sides; nothing
received for 60 s → close.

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
  `authorization: Bearer <in-process relay token>`,
  `accept-encoding: identity`, `host: relay.invalid`.
- Response headers forwarded: `content-type`, `content-length`,
  `content-disposition`, `content-range`, `accept-ranges`, `etag`,
  `last-modified`, `cache-control`, `location` (made relative when it points
  at the Host), `x-codeg-*`. `set-cookie`, `content-encoding` and hop-by-hop
  headers are dropped.
- Routes that are forbidden through a relay answer 403: relay, device and
  SRN management, web-service token and access settings, SRN account
  endpoints, `/auth/srn/*`.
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
  port `{type:"hello-ack",v:1,hostVersion,hostName}`.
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
- Tunnel loss: the Shell sends `ws-close` (1006) for every open socket; the
  App's normal reconnect logic reopens them after the Shell resumes.
