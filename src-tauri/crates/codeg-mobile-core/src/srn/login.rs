//! One sign-in to SpaceRing (OAuth 2.0 authorization code with PKCE, RFC
//! 7636): the `state` and the verifier it is made with, and reading the
//! answer the system browser hands back.
//!
//! The answer comes to `https://codeg.app/srn/callback` with the code and
//! the state in the fragment (`#code=…&state=…`, or `#error=…&state=…`), so
//! neither ever reaches a server. Only an answer at exactly that address,
//! with this sign-in's state, is read; anything else is refused before its
//! code is looked at.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use super::{SrnError, CALLBACK_HOST, CALLBACK_PATH};

/// The secrets of one sign-in. Prints as `[redacted]`.
pub struct LoginFlow {
    state: String,
    verifier: String,
}

impl std::fmt::Debug for LoginFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LoginFlow([redacted])")
    }
}

/// 32 random bytes as 43 URL-safe base64 characters: a valid `state`, and
/// a valid PKCE verifier (RFC 7636's alphabet holds these characters).
fn random_value() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

impl Default for LoginFlow {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginFlow {
    pub fn new() -> Self {
        Self {
            state: random_value(),
            verifier: random_value(),
        }
    }

    pub fn state(&self) -> &str {
        &self.state
    }

    pub fn verifier(&self) -> &str {
        &self.verifier
    }

    /// The S256 challenge: b64u(SHA-256(verifier)).
    pub fn challenge(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()))
    }

    /// The code in the browser's answer `url`, once it is known to be the
    /// answer to this sign-in: exactly `https://codeg.app/srn/callback`,
    /// with this sign-in's state. A declined sign-in is
    /// [`SrnError::Denied`].
    pub fn read_callback(&self, url: &str) -> Result<String, SrnError> {
        let url = Url::parse(url).map_err(|_| SrnError::BadCallback("not an address"))?;
        let exact = url.scheme() == "https"
            && url.host_str() == Some(CALLBACK_HOST)
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == CALLBACK_PATH
            // SpaceRing writes the answer in the fragment and nothing else.
            && url.query().is_none();
        if !exact {
            return Err(SrnError::BadCallback("another address"));
        }
        let fragment = url.fragment().unwrap_or_default();
        let mut state = None;
        let mut code = None;
        let mut error = None;
        for (name, value) in url::form_urlencoded::parse(fragment.as_bytes()) {
            let slot = match name.as_ref() {
                "state" => &mut state,
                "code" => &mut code,
                "error" => &mut error,
                _ => continue,
            };
            // A name given twice is not an answer SpaceRing writes.
            if slot.replace(value.into_owned()).is_some() {
                return Err(SrnError::BadCallback("a repeated field"));
            }
        }
        // The state first: nothing else of an answer to another sign-in
        // (a code, or a "declined" someone else's page made) counts.
        let state = state.ok_or(SrnError::BadCallback("no state"))?;
        let same: bool = state.as_bytes().ct_eq(self.state.as_bytes()).into();
        if !same {
            return Err(SrnError::BadCallback("another sign-in's state"));
        }
        if let Some(error) = error {
            return Err(if error == "access_denied" {
                SrnError::Denied
            } else {
                SrnError::BadCallback("an error SpaceRing does not send")
            });
        }
        let code = code.ok_or(SrnError::BadCallback("no code"))?;
        let looks_like_code = (16..=256).contains(&code.len())
            && code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !looks_like_code {
            return Err(SrnError::BadCallback("not a code"));
        }
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "c0de_c0de-c0de_c0de-c0de_c0de-c0de_c0de-c0d";

    fn callback(flow: &LoginFlow, rest: &str) -> String {
        format!(
            "https://codeg.app/srn/callback#state={}&{rest}",
            flow.state()
        )
    }

    #[test]
    fn each_flow_has_fresh_secrets_and_their_challenge() {
        let a = LoginFlow::new();
        let b = LoginFlow::new();
        assert_ne!(a.state(), b.state());
        assert_ne!(a.verifier(), b.verifier());
        assert_eq!(a.state().len(), 43);
        assert_eq!(a.verifier().len(), 43);
        // RFC 7636 appendix B.
        let rfc = LoginFlow {
            state: String::new(),
            verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into(),
        };
        assert_eq!(
            rfc.challenge(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert!(!format!("{a:?}").contains(a.state()));
    }

    #[test]
    fn the_code_of_this_sign_in_is_read() {
        let flow = LoginFlow::new();
        let url = callback(&flow, &format!("code={CODE}"));
        assert_eq!(flow.read_callback(&url).unwrap(), CODE);
    }

    #[test]
    fn another_sign_ins_answer_is_refused_before_anything_else() {
        let flow = LoginFlow::new();
        let other = LoginFlow::new();
        let url = callback(&other, &format!("code={CODE}"));
        assert_eq!(
            flow.read_callback(&url),
            Err(SrnError::BadCallback("another sign-in's state"))
        );
        // Not even a refusal counts without this sign-in's state.
        let declined = callback(&other, "error=access_denied");
        assert!(matches!(
            flow.read_callback(&declined),
            Err(SrnError::BadCallback(_))
        ));
        let stateless = format!("https://codeg.app/srn/callback#code={CODE}");
        assert_eq!(
            flow.read_callback(&stateless),
            Err(SrnError::BadCallback("no state"))
        );
    }

    #[test]
    fn a_declined_sign_in_says_so() {
        let flow = LoginFlow::new();
        let url = callback(&flow, "error=access_denied");
        assert_eq!(flow.read_callback(&url), Err(SrnError::Denied));
        let odd = callback(&flow, "error=server_error");
        assert!(matches!(
            flow.read_callback(&odd),
            Err(SrnError::BadCallback(_))
        ));
    }

    #[test]
    fn only_the_exact_callback_address_is_read() {
        let flow = LoginFlow::new();
        let rest = format!("state={}&code={CODE}", flow.state());
        for address in [
            "http://codeg.app/srn/callback",
            "https://codeg.app:8443/srn/callback",
            "https://evil.codeg.app/srn/callback",
            "https://codeg.app.evil.com/srn/callback",
            "https://codeg.app/srn/callback/",
            "https://codeg.app/srn/callbackx",
            "https://user@codeg.app/srn/callback",
            "codeg-mobile://srn-callback",
            "https://codeg.app/srn/callback?x=1",
            "https://codeg.app/srn/callback?",
        ] {
            let url = format!("{address}#{rest}");
            assert!(
                matches!(flow.read_callback(&url), Err(SrnError::BadCallback(_))),
                "{address}"
            );
        }
        // The code goes in the fragment, never the query.
        let in_query = format!("https://codeg.app/srn/callback?{rest}");
        assert!(flow.read_callback(&in_query).is_err());
    }

    #[test]
    fn a_repeated_or_odd_code_is_refused() {
        let flow = LoginFlow::new();
        let twice = callback(&flow, &format!("code={CODE}&code={CODE}"));
        assert!(flow.read_callback(&twice).is_err());
        let odd = callback(&flow, "code=a%20b%3Cscript%3E");
        assert!(flow.read_callback(&odd).is_err());
        let missing = callback(&flow, "");
        assert_eq!(
            flow.read_callback(&missing),
            Err(SrnError::BadCallback("no code"))
        );
    }
}
