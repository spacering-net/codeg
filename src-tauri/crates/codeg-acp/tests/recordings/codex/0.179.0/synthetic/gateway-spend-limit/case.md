# synthetic/gateway-spend-limit — SYNTHETIC, NOT CAPTURED LIVE

**This fixture is synthetic.** `gatewaySpendLimitExceeded` (Codex >= 0.178) cannot be triggered on demand.

How it was built (`/NDLIVE/tools/synth.py`):
- Start from the live `failure` case (0.179.0, a failed turn), frames from `turn/start` to `turn/completed`.
- Drop the `error{willRetry:true}` reconnect frames: the README says a gateway spend-limit rejection fails the turn
  **without retrying**.
- The final `error{willRetry:false}` notification and `turn/completed.turn.error` both carry
  `codexErrorInfo: "gatewaySpendLimitExceeded"` and a gateway-supplied plain-text message.
- The preceding `thread/status/changed{systemError}` frame is kept as observed live for a failed turn.

Sources: `codex-rs/app-server/README.md` "Gateway spend-limit errors" (rust-v0.179.0);
`CodexErrorInfo.ts` in the 0.179.0 experimental schema export (`"gatewaySpendLimitExceeded"` is a plain string variant).

Expected Codeg handling (DESIGN §5C / §16.3): `FailureClass::UsageLimit` with `LimitHit{kind: Credits, scope: Account}`,
show `TurnError.message` verbatim.
