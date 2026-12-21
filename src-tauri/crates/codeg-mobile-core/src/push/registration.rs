//! This phone's registration with the push gateway: the push address it
//! registered and the `handle` the gateway gave for it. Kept in the secret
//! store ([`REGISTRATION_SECRET`]): whoever holds the handle can send this
//! phone notifications through the gateway.
//!
//! A registration is used until the address changes (a new APNs token, a
//! new FID) or it is [`MAX_AGE_MS`] old: the gateway rotates the key it
//! seals handles with, and a handle registered again carries the new one to
//! every computer at its next sync.

use serde::{Deserialize, Serialize};

use super::PushToken;
use crate::secrets::{SecretError, SecretStore};

/// The secret holding the [`Registration`].
pub const REGISTRATION_SECRET: &str = "push.registration";
/// A handle is registered again after this long (30 days).
pub const MAX_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Registration {
    pub token: PushToken,
    /// What the gateway answered (`h1.…`): what computers send to.
    pub handle: String,
    /// Unix ms.
    pub registered_at: i64,
}

impl std::fmt::Debug for Registration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registration")
            .field("token", &self.token)
            .field("registered_at", &self.registered_at)
            .finish_non_exhaustive()
    }
}

impl Registration {
    /// Whether it still stands for `token` at `now` (Unix ms).
    pub fn is_current(&self, token: &PushToken, now: i64) -> bool {
        self.token == *token && (0..MAX_AGE_MS).contains(&(now - self.registered_at))
    }

    /// Which handle a computer was given.
    pub fn handle_fingerprint(&self) -> String {
        super::fingerprint(&self.handle)
    }

    pub fn load(secrets: &dyn SecretStore) -> Result<Option<Self>, SecretError> {
        let Some(json) = secrets.get(REGISTRATION_SECRET)? else {
            return Ok(None);
        };
        // An unreadable one is registered again.
        Ok(serde_json::from_str(&json).ok())
    }

    pub fn save(&self, secrets: &dyn SecretStore) -> Result<(), SecretError> {
        let json = serde_json::to_string(self)
            .map_err(|err| SecretError::Storage(format!("push registration: {err}")))?;
        secrets.set(REGISTRATION_SECRET, &json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::push::ApnsEnv;

    fn apns(token: &str) -> PushToken {
        PushToken::Apns {
            env: ApnsEnv::Sandbox,
            token: token.into(),
        }
    }

    #[test]
    fn stands_for_its_address_for_thirty_days() {
        let registration = Registration {
            token: apns("aa"),
            handle: "h1.x".into(),
            registered_at: 1_000,
        };
        assert!(registration.is_current(&apns("aa"), 1_000));
        assert!(registration.is_current(&apns("aa"), 1_000 + MAX_AGE_MS - 1));
        assert!(!registration.is_current(&apns("aa"), 1_000 + MAX_AGE_MS));
        assert!(!registration.is_current(&apns("bb"), 1_000));
        let production = PushToken::Apns {
            env: ApnsEnv::Production,
            token: "aa".into(),
        };
        assert!(!registration.is_current(&production, 1_000));
        // A clock set back: registered again rather than trusted.
        assert!(!registration.is_current(&apns("aa"), 0));
    }

    #[test]
    fn is_kept_in_the_secret_store() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = crate::secrets::FileSecretStore::new(dir.path().join("s.json"));
        assert_eq!(Registration::load(&secrets).unwrap(), None);
        let registration = Registration {
            token: PushToken::Fcm {
                token: "fid".into(),
            },
            handle: "h1.secret".into(),
            registered_at: 5,
        };
        registration.save(&secrets).unwrap();
        assert_eq!(
            Registration::load(&secrets).unwrap(),
            Some(registration.clone())
        );
        assert!(!format!("{registration:?}").contains("h1.secret"));
        secrets.set(REGISTRATION_SECRET, "nonsense").unwrap();
        assert_eq!(Registration::load(&secrets).unwrap(), None);
    }
}
