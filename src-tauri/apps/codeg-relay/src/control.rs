//! Host control connection `WSS /v1/host` (protocol §3): login with proof of
//! possession of the Host key plus an access key or SRN token, then pairing
//! gates, the device list, token refresh, `conn.open`/`conn.gone` and
//! heartbeats.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use codeg_relay_proto::{
    b64u_decode, b64u_decode_array, close, code, host_cap, host_id_from_pk, sha256, verify_pop,
    Credential, DeviceEntry, HostToRelay, Limits, RelayToHost, TokenError, PAIR_GATE_MAX_TTL_SECS,
    PROTOCOL_VERSION,
};
use serde::de::DeserializeOwned;
use tokio::sync::mpsc;
use tokio::time::{sleep_until, Instant, MissedTickBehavior};

use crate::hub::{CtlCmd, LimitsError, NewSession, RegisterError, SessionEnd, SyncOutcome};
use crate::limits::PreAuthPermit;
use crate::metrics::{host_tag, LOGINS, REPLACED};
use crate::ws::{
    close_ws, error_and_close, error_and_refuse, read_frame, refuse_ws, send_json, Inbound,
};
use crate::{random_bytes, unix_now, Auth, Relay, TokenCheckError, Verified};

/// Longest device tag accepted in `devices.sync` (tags are 22 characters).
const MAX_TAG_LEN: usize = 64;
/// Close code when the relay cannot check SRN tokens yet (no JWKS): the
/// standard "try again later".
const TRY_AGAIN_LATER: u16 = 1013;
/// The standard close code of a Host that stops on purpose.
const NORMAL_CLOSURE: u16 = 1000;

/// Why a login failed.
enum LoginFail {
    Timeout,
    Gone,
    Protocol(&'static str),
    BadSignature,
    BadKey,
    Token(TokenError),
    WrongHost,
    Unavailable,
}

impl LoginFail {
    fn label(&self) -> &'static str {
        match self {
            LoginFail::Timeout => "timeout",
            LoginFail::Gone => "gone",
            LoginFail::Protocol(_) => code::PROTOCOL,
            LoginFail::BadSignature => code::BAD_SIGNATURE,
            LoginFail::BadKey => code::BAD_KEY,
            LoginFail::Token(error) => error.wire_code(),
            LoginFail::WrongHost => code::BAD_TOKEN,
            LoginFail::Unavailable => "unavailable",
        }
    }

    async fn reject(self, ws: &mut WebSocket) {
        match self {
            LoginFail::Gone => {}
            LoginFail::Timeout => refuse_ws(ws, close::TIMEOUT, "timeout").await,
            LoginFail::Protocol(message) => {
                error_and_refuse(ws, code::PROTOCOL, message, close::PROTOCOL).await
            }
            LoginFail::BadSignature => {
                error_and_refuse(
                    ws,
                    code::BAD_SIGNATURE,
                    "the login proof does not verify for this relay's origin",
                    close::BAD_CREDENTIAL,
                )
                .await
            }
            LoginFail::BadKey => {
                error_and_refuse(
                    ws,
                    code::BAD_KEY,
                    "the access key is not valid for this relay",
                    close::BAD_CREDENTIAL,
                )
                .await
            }
            LoginFail::Token(error) => {
                error_and_refuse(
                    ws,
                    error.wire_code(),
                    &error.to_string(),
                    close::BAD_CREDENTIAL,
                )
                .await
            }
            LoginFail::WrongHost => {
                error_and_refuse(
                    ws,
                    code::BAD_TOKEN,
                    "the token was issued for another host",
                    close::BAD_CREDENTIAL,
                )
                .await
            }
            LoginFail::Unavailable => {
                error_and_refuse(
                    ws,
                    "unavailable",
                    "the relay cannot verify SpaceRing tokens right now; try again later",
                    TRY_AGAIN_LATER,
                )
                .await
            }
        }
    }
}

impl From<TokenCheckError> for LoginFail {
    fn from(error: TokenCheckError) -> Self {
        match error {
            TokenCheckError::Token(error) => LoginFail::Token(error),
            TokenCheckError::Unavailable => LoginFail::Unavailable,
        }
    }
}

struct Login {
    host_id: String,
    limits: Limits,
    /// SRN: the account (`sub`) the login belongs to.
    sub: Option<String>,
    /// SRN: token `exp`.
    expires_at: Option<i64>,
    /// SRN: the key id that signed the token.
    kid: Option<String>,
    /// SHA-256 of the continuation key (`auth.cont`).
    cont: Option<[u8; 32]>,
    /// The `hello` carried the `account` cap.
    account: bool,
}

async fn read_json<T: DeserializeOwned>(
    ws: &mut WebSocket,
    within: Duration,
) -> Result<T, LoginFail> {
    match tokio::time::timeout(within, read_frame(ws)).await {
        Err(_) => Err(LoginFail::Timeout),
        Ok(Inbound::Closed) => Err(LoginFail::Gone),
        Ok(Inbound::Binary) => Err(LoginFail::Protocol("expected a text frame")),
        Ok(Inbound::TooLarge) => Err(LoginFail::Protocol("control frame too large")),
        Ok(Inbound::Text(text)) => serde_json::from_str(text.as_str())
            .map_err(|_| LoginFail::Protocol("malformed or unexpected frame")),
    }
}

async fn login(relay: &Relay, ws: &mut WebSocket) -> Result<Login, LoginFail> {
    let within = relay.tuning.host_first_frame;
    let HostToRelay::Hello { v, host_pk, caps } = read_json::<HostToRelay>(ws, within).await?
    else {
        return Err(LoginFail::Protocol("expected hello"));
    };
    let account = caps.iter().any(|cap| cap == host_cap::ACCOUNT);
    if v != PROTOCOL_VERSION {
        return Err(LoginFail::Protocol("unsupported protocol version"));
    }
    let pk = b64u_decode_array::<32>(&host_pk)
        .map_err(|_| LoginFail::Protocol("hostPk is not a b64u Ed25519 key"))?;
    let host_id = host_id_from_pk(&pk);
    let nonce: [u8; 32] = random_bytes();
    let challenge = RelayToHost::Challenge {
        nonce: codeg_relay_proto::b64u_encode(nonce),
    };
    if !matches!(
        tokio::time::timeout(within, send_json(ws, &challenge)).await,
        Ok(true)
    ) {
        return Err(LoginFail::Gone);
    }

    let HostToRelay::Auth { sig, cred, cont } = read_json::<HostToRelay>(ws, within).await? else {
        return Err(LoginFail::Protocol("expected auth"));
    };
    // Only the hash is kept: comparing it is all a later login needs.
    let cont = cont
        .map(|cont| b64u_decode_array::<32>(&cont).map(|bytes| sha256(&bytes)))
        .transpose()
        .map_err(|_| LoginFail::Protocol("cont is not 32 bytes of b64u"))?;
    let sig = b64u_decode(&sig).map_err(|_| LoginFail::BadSignature)?;
    if !verify_pop(&pk, &relay.public_origin, &nonce, &sig) {
        return Err(LoginFail::BadSignature);
    }

    match (&relay.auth, cred) {
        (Auth::AccessKey { .. }, Credential::AccessKey { key }) => {
            if !relay.access_key_matches(&key) {
                return Err(LoginFail::BadKey);
            }
            Ok(Login {
                host_id,
                limits: relay.access_key_limits(),
                sub: None,
                expires_at: None,
                kid: None,
                cont,
                account,
            })
        }
        (Auth::Srn { .. }, Credential::Srn { token }) => {
            let Verified { claims, kid } = relay.check_srn_token(&token, true).await?;
            if claims.hid != host_id {
                return Err(LoginFail::WrongHost);
            }
            Ok(Login {
                host_id,
                limits: relay.cap_limits(claims.lim),
                sub: Some(claims.sub),
                expires_at: Some(claims.exp),
                kid: Some(kid),
                cont,
                account,
            })
        }
        (Auth::AccessKey { .. }, Credential::Srn { .. }) => Err(LoginFail::BadKey),
        (Auth::Srn { .. }, Credential::AccessKey { .. }) => {
            Err(LoginFail::Token(TokenError::Malformed))
        }
    }
}

/// Handles one upgraded `/v1/host` socket.
pub(crate) async fn control_socket(relay: Arc<Relay>, mut ws: WebSocket, permit: PreAuthPermit) {
    let _live = relay.live_guard();
    if relay.is_draining() {
        relay.metrics.inc(LOGINS, &[("result", "draining")]);
        error_and_refuse(
            &mut ws,
            code::DRAINING,
            "the relay is shutting down",
            close::DRAINING,
        )
        .await;
        return;
    }
    let login = match login(&relay, &mut ws).await {
        Ok(login) => login,
        Err(fail) => {
            relay.metrics.inc(LOGINS, &[("result", fail.label())]);
            tracing::debug!(
                target: "codeg_relay::control",
                result = fail.label(),
                "host login refused"
            );
            fail.reject(&mut ws).await;
            return;
        }
    };

    let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
    let registered = relay.hub.register(
        &login.host_id,
        NewSession {
            limits: login.limits,
            sub: login.sub.clone(),
            kid: login.kid.clone(),
            cont: login.cont,
            account: login.account,
            ctl: ctl_tx,
        },
        relay.is_draining(),
    );
    let registered = match registered {
        Ok(registered) => registered,
        Err(RegisterError::HostLimit) => {
            relay.metrics.inc(LOGINS, &[("result", code::HOST_LIMIT)]);
            error_and_refuse(
                &mut ws,
                code::HOST_LIMIT,
                "this account already has the maximum number of hosts online on this relay",
                close::OVER_LIMIT,
            )
            .await;
            return;
        }
        Err(RegisterError::Draining) => {
            relay.metrics.inc(LOGINS, &[("result", "draining")]);
            error_and_refuse(
                &mut ws,
                code::DRAINING,
                "the relay is shutting down",
                close::DRAINING,
            )
            .await;
            return;
        }
    };
    drop(permit);
    let session = registered.session;
    relay.metrics.inc(LOGINS, &[("result", "ok")]);
    if registered.replaced {
        relay.metrics.inc(REPLACED, &[]);
    }
    let tag = host_tag(&login.host_id);
    tracing::info!(
        target: "codeg_relay::control",
        host = %tag,
        replaced = registered.replaced,
        adopted = registered.adopted,
        "host online"
    );

    let mut state = SessionState {
        login: &login,
        session,
        expires_at: login.expires_at,
    };
    let ended = run_session(&relay, &mut ws, &mut state, ctl_rx).await;

    let end = if relay.is_draining() {
        SessionEnd::Drain
    } else {
        match ended {
            Ended::Clean => SessionEnd::Close,
            Ended::Unexpected => SessionEnd::Grace {
                until: grace_deadline(&relay, state.expires_at),
            },
        }
    };
    match relay.hub.end_session(&login.host_id, session, end) {
        Some(until) => {
            tracing::info!(
                target: "codeg_relay::control",
                host = %tag,
                "host offline; keeping its connections for a re-login"
            );
            let relay = Arc::clone(&relay);
            let host_id = login.host_id.clone();
            tokio::spawn(async move {
                sleep_until(until).await;
                relay.hub.expire_kept(&host_id, session);
            });
        }
        None => tracing::info!(target: "codeg_relay::control", host = %tag, "host offline"),
    }
}

/// How a control session ended, as far as its spliced connections care.
enum Ended {
    /// The Host closed normally (1000), or its credential or limits ended
    /// the session: the connections go with it.
    Clean,
    /// Anything else (dropped socket, timeout, protocol error): the link
    /// may come back, so the connections wait for it a little.
    Unexpected,
}

impl Ended {
    /// By the close code the Host sent or the relay closed with.
    fn by_code(code: u16) -> Ended {
        match code {
            NORMAL_CLOSURE | close::BAD_CREDENTIAL | close::REFUSED | close::OVER_LIMIT => {
                Ended::Clean
            }
            _ => Ended::Unexpected,
        }
    }
}

/// Spliced connections of an unexpectedly ended session stay for
/// `host_grace`, but never past the session's token expiry.
fn grace_deadline(relay: &Relay, expires_at: Option<i64>) -> Instant {
    let now = Instant::now();
    let grace = now + relay.tuning.host_grace;
    match expires_at {
        None => grace,
        Some(exp) => {
            let left = exp.saturating_sub(unix_now());
            if left <= 0 {
                now
            } else {
                grace.min(now + Duration::from_secs(left as u64))
            }
        }
    }
}

/// A fatal error on an established control connection.
struct Fatal {
    code: &'static str,
    message: String,
    close: u16,
}

impl Fatal {
    fn protocol(message: &str) -> Fatal {
        Fatal {
            code: code::PROTOCOL,
            message: message.to_owned(),
            close: close::PROTOCOL,
        }
    }
}

struct SessionState<'a> {
    login: &'a Login,
    session: u64,
    expires_at: Option<i64>,
}

async fn run_session(
    relay: &Relay,
    ws: &mut WebSocket,
    state: &mut SessionState<'_>,
    mut ctl_rx: mpsc::UnboundedReceiver<CtlCmd>,
) -> Ended {
    let login = state.login;
    let ready = RelayToHost::Ready {
        host_id: login.host_id.clone(),
        limits: login.limits,
        features: relay.features(),
        expires_at: login.expires_at,
    };
    if !send_frame(relay, ws, &ready).await {
        return Ended::Unexpected;
    }

    let tuning = &relay.tuning;
    let mut ping = tokio::time::interval_at(
        Instant::now() + tuning.control_ping_interval,
        tuning.control_ping_interval,
    );
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut ping_n: u64 = 0;
    let mut last_rx = Instant::now();

    loop {
        let expiry = expiry_deadline(relay, state.expires_at);
        tokio::select! {
            message = ws.recv() => {
                last_rx = Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => {
                        let result = if text.len() > codeg_relay_proto::MAX_CONTROL_FRAME {
                            Err(Fatal::protocol("control frame too large"))
                        } else {
                            handle_frame(relay, state, text.as_str()).await
                        };
                        match result {
                            Ok(replies) => {
                                for reply in &replies {
                                    if !send_frame(relay, ws, reply).await {
                                        return Ended::Unexpected;
                                    }
                                }
                            }
                            Err(fatal) => {
                                error_and_close(ws, fatal.code, &fatal.message, fatal.close).await;
                                return Ended::by_code(fatal.close);
                            }
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        error_and_close(ws, code::PROTOCOL, "binary frame on the control connection", close::PROTOCOL).await;
                        return Ended::by_code(close::PROTOCOL);
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    // A close without a code is not a normal closure.
                    Some(Ok(Message::Close(frame))) => {
                        return frame.map_or(Ended::Unexpected, |frame| Ended::by_code(frame.code));
                    }
                    Some(Err(_)) | None => return Ended::Unexpected,
                }
            }
            command = ctl_rx.recv() => match command {
                Some(CtlCmd::Send(frame)) => {
                    if !send_frame(relay, ws, &frame).await {
                        return Ended::Unexpected;
                    }
                }
                Some(CtlCmd::Close { code, error }) => {
                    match error {
                        Some((error_code, message)) => error_and_close(ws, error_code, &message, code).await,
                        None => close_ws(ws, code, "").await,
                    }
                    return Ended::by_code(code);
                }
                // The hub dropped this session's slot: nothing to keep.
                None => {
                    close_ws(ws, close::GOING_AWAY, "").await;
                    return Ended::Clean;
                }
            },
            _ = ping.tick() => {
                ping_n += 1;
                if !send_frame(relay, ws, &RelayToHost::Ping { n: ping_n }).await {
                    return Ended::Unexpected;
                }
            }
            _ = sleep_until(last_rx + tuning.control_idle_timeout) => {
                close_ws(ws, close::TIMEOUT, "no frame received in time").await;
                return Ended::Unexpected;
            }
            _ = sleep_until(expiry), if state.expires_at.is_some() => {
                error_and_close(ws, code::TOKEN_EXPIRED, "the relay token expired without a refresh", close::BAD_CREDENTIAL).await;
                return Ended::Clean;
            }
        }
    }
}

/// Writes one frame to the Host within `control_write_timeout`; a Host that
/// stopped reading is closed like an idle one. `false` when the session is
/// over.
async fn send_frame(relay: &Relay, ws: &mut WebSocket, frame: &RelayToHost) -> bool {
    match tokio::time::timeout(relay.tuning.control_write_timeout, send_json(ws, frame)).await {
        Ok(sent) => sent,
        Err(_) => {
            tracing::debug!(target: "codeg_relay::control", "control write timed out");
            close_ws(ws, close::TIMEOUT, "frame not taken in time").await;
            false
        }
    }
}

/// When an SRN login must be closed for lack of a refresh.
fn expiry_deadline(relay: &Relay, expires_at: Option<i64>) -> Instant {
    let Some(exp) = expires_at else {
        return Instant::now();
    };
    let remaining = exp
        .saturating_add(relay.tuning.token_expiry_grace_secs)
        .saturating_sub(unix_now())
        .max(0);
    Instant::now() + Duration::from_secs(remaining as u64)
}

fn validate_devices(devices: &[DeviceEntry]) -> Result<(), Fatal> {
    let mut tags = HashSet::with_capacity(devices.len());
    for entry in devices {
        if entry.tag.is_empty() || entry.tag.len() > MAX_TAG_LEN {
            return Err(Fatal::protocol("invalid device tag"));
        }
        if b64u_decode_array::<32>(&entry.token_hash).is_err() {
            return Err(Fatal::protocol("invalid device tokenHash"));
        }
        if !tags.insert(entry.tag.as_str()) {
            return Err(Fatal::protocol("duplicate device tag"));
        }
    }
    Ok(())
}

async fn handle_frame(
    relay: &Relay,
    state: &mut SessionState<'_>,
    text: &str,
) -> Result<Vec<RelayToHost>, Fatal> {
    let host_id = state.login.host_id.as_str();
    let session = state.session;
    let frame: HostToRelay =
        serde_json::from_str(text).map_err(|_| Fatal::protocol("malformed or unknown frame"))?;
    match frame {
        HostToRelay::Hello { .. } | HostToRelay::Auth { .. } => {
            Err(Fatal::protocol("already logged in"))
        }
        HostToRelay::PairArm { gate_hash, exp } => {
            b64u_decode_array::<32>(&gate_hash)
                .map_err(|_| Fatal::protocol("gateHash is not a b64u SHA-256"))?;
            let exp = exp.min(unix_now().saturating_add(PAIR_GATE_MAX_TTL_SECS));
            relay.hub.arm(host_id, session, gate_hash, exp);
            Ok(Vec::new())
        }
        HostToRelay::PairDisarm => {
            relay.hub.disarm(host_id, session);
            Ok(Vec::new())
        }
        HostToRelay::DevicesSync { rev, devices } => {
            validate_devices(&devices)?;
            match relay.hub.sync_devices(host_id, session, devices) {
                SyncOutcome::Synced => Ok(vec![RelayToHost::DevicesSynced { rev }]),
                SyncOutcome::Rejected { max } => Ok(vec![RelayToHost::DevicesRejected {
                    rev,
                    code: code::DEVICE_LIMIT.to_owned(),
                    max,
                }]),
                SyncOutcome::Stale => Ok(Vec::new()),
            }
        }
        HostToRelay::AuthRefresh { token } => {
            let Some(sub) = state.login.sub.as_deref() else {
                return Err(Fatal::protocol("auth.refresh needs an SRN login"));
            };
            // A refresh keeps a session going: keys past their login
            // staleness limit still verify it.
            let Verified { claims, kid } = relay
                .check_srn_token(&token, false)
                .await
                .map_err(|error| match error {
                    TokenCheckError::Token(error) => Fatal {
                        code: error.wire_code(),
                        message: error.to_string(),
                        close: close::BAD_CREDENTIAL,
                    },
                    TokenCheckError::Unavailable => Fatal {
                        code: code::BAD_TOKEN,
                        message: "the relay cannot verify SpaceRing tokens".into(),
                        close: close::BAD_CREDENTIAL,
                    },
                })?;
            if claims.hid != host_id || claims.sub != sub {
                return Err(Fatal {
                    code: code::BAD_TOKEN,
                    message: "a refreshed token must keep the host and the account".into(),
                    close: close::BAD_CREDENTIAL,
                });
            }
            // Limits lowered below current use end the session like an
            // over-limit login (4413).
            relay
                .hub
                .update_limits(host_id, session, relay.cap_limits(claims.lim))
                .map_err(|error| match error {
                    LimitsError::HostLimit => Fatal {
                        code: code::HOST_LIMIT,
                        message: "this account has more hosts online than its limits now allow"
                            .into(),
                        close: close::OVER_LIMIT,
                    },
                    LimitsError::DeviceLimit { max } => Fatal {
                        code: code::DEVICE_LIMIT,
                        message: format!(
                            "this host has more devices than its limits now allow (max {max})"
                        ),
                        close: close::OVER_LIMIT,
                    },
                })?;
            state.expires_at = Some(claims.exp);
            relay.hub.set_kid(host_id, session, Some(kid));
            Ok(vec![RelayToHost::AuthOk {
                expires_at: claims.exp,
            }])
        }
        HostToRelay::Ping { n } => Ok(vec![RelayToHost::Pong { n }]),
        HostToRelay::Pong { .. } => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clean_ends_skip_the_grace_period() {
        for code in [
            NORMAL_CLOSURE,
            close::BAD_CREDENTIAL,
            close::REFUSED,
            close::OVER_LIMIT,
        ] {
            assert!(matches!(Ended::by_code(code), Ended::Clean), "{code}");
        }
        for code in [
            1001,
            1005,
            1006,
            close::PROTOCOL,
            close::TIMEOUT,
            close::REPLACED,
        ] {
            assert!(matches!(Ended::by_code(code), Ended::Unexpected), "{code}");
        }
    }
}
