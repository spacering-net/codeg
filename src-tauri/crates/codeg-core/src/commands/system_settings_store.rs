//! The stored system proxy and language settings, and how they are read back.
//! Split out of `commands::system_settings` (which re-exports all of it) for
//! the crate layering: `network::proxy` and the personal agent read these
//! settings without reaching the settings commands.

use sea_orm::DatabaseConnection;

use crate::app_error::AppCommandError;
use crate::db::service::app_metadata_service;
use crate::models::{SystemLanguageSettings, SystemProxySettings};
use crate::network::proxy;

pub const SYSTEM_PROXY_SETTINGS_KEY: &str = "system_proxy_settings";
pub const SYSTEM_LANGUAGE_SETTINGS_KEY: &str = "system_language_settings";

/// Trim, validate, and canonicalize proxy settings. Shared by the save path,
/// the load path, and the web handler so all three agree on what gets stored.
///
/// Enabling the proxy rewrites the address into one that carries an explicit
/// scheme (see [`proxy::normalize_proxy_url`]) — the stored value, the value
/// echoed back to the settings page, and the value exported to child processes
/// are then the same string. Because the load path normalizes too, a row saved
/// by an older build with a bare `host:port` heals on read; no migration. The
/// bypass list is canonicalized either way, so the page always shows it in the
/// form it documents (see [`proxy::canonical_no_proxy`]), and checked only
/// while it is exported (see [`proxy::normalize_no_proxy`]).
pub fn normalize_proxy_settings(
    settings: SystemProxySettings,
) -> Result<SystemProxySettings, AppCommandError> {
    if !settings.enabled {
        let proxy_url = settings
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let no_proxy = settings
            .no_proxy
            .as_deref()
            .and_then(proxy::canonical_no_proxy);

        return Ok(SystemProxySettings {
            enabled: false,
            proxy_url,
            no_proxy,
        });
    }

    let proxy_url = settings
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppCommandError::configuration_missing("Proxy URL is required when proxy is enabled")
        })?;

    Ok(SystemProxySettings {
        enabled: true,
        proxy_url: Some(proxy::normalize_proxy_url(proxy_url)?),
        no_proxy: proxy::normalize_no_proxy(settings.no_proxy.as_deref().unwrap_or_default())?,
    })
}

#[codeg_macros::boxed_async]
pub async fn load_system_proxy_settings(
    conn: &DatabaseConnection,
) -> Result<SystemProxySettings, AppCommandError> {
    let raw = app_metadata_service::get_value(conn, SYSTEM_PROXY_SETTINGS_KEY)
        .await
        .map_err(AppCommandError::from)?;

    let Some(raw) = raw else {
        return Ok(SystemProxySettings::default());
    };

    let parsed = serde_json::from_str::<SystemProxySettings>(&raw).map_err(|e| {
        AppCommandError::configuration_invalid("Failed to parse stored proxy settings")
            .with_detail(e.to_string())
    })?;
    normalize_proxy_settings(parsed)
}

#[codeg_macros::boxed_async]
pub async fn load_system_language_settings(
    conn: &DatabaseConnection,
) -> Result<SystemLanguageSettings, AppCommandError> {
    let raw = app_metadata_service::get_value(conn, SYSTEM_LANGUAGE_SETTINGS_KEY)
        .await
        .map_err(AppCommandError::from)?;

    let Some(raw) = raw else {
        return Ok(SystemLanguageSettings::default());
    };

    serde_json::from_str::<SystemLanguageSettings>(&raw).map_err(|e| {
        AppCommandError::configuration_invalid("Failed to parse stored language settings")
            .with_detail(e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    fn enabled_proxy(url: &str) -> SystemProxySettings {
        SystemProxySettings {
            enabled: true,
            proxy_url: Some(url.to_string()),
            no_proxy: None,
        }
    }

    fn normalized_url(url: &str) -> String {
        normalize_proxy_settings(enabled_proxy(url))
            .expect("proxy url should be accepted")
            .proxy_url
            .expect("enabled proxy keeps its url")
    }

    /// A scheme-less address is what a user actually types, and what used to
    /// reach `HTTP_PROXY` verbatim — killing every npm-based agent install with
    /// `ERR_INVALID_URL` while codeg's own reqwest calls kept working.
    #[test]
    fn scheme_less_proxy_addresses_gain_an_http_scheme() {
        assert_eq!(normalized_url("127.0.0.1:7890"), "http://127.0.0.1:7890");
        // Parses as a URL whose *scheme* is `localhost` — so "did it parse" is
        // not a usable test; only the missing host gives it away.
        assert_eq!(normalized_url("localhost:7890"), "http://localhost:7890");
        assert_eq!(
            normalized_url("proxy.corp.com:8080"),
            "http://proxy.corp.com:8080"
        );
        assert_eq!(
            normalized_url("user:pass@127.0.0.1:7890"),
            "http://user:pass@127.0.0.1:7890"
        );
        // An IPv6 literal keeps its brackets — without them the address is
        // indistinguishable from a host and a port.
        assert_eq!(normalized_url("[::1]:7890"), "http://[::1]:7890");
        assert_eq!(normalized_url("  127.0.0.1:7890  "), "http://127.0.0.1:7890");
    }

    /// The repaired value is the user's own string with a prefix, never the
    /// `url` crate's re-serialization — which would append a trailing slash and
    /// churn what the settings field shows back.
    #[test]
    fn normalizing_does_not_reserialize_the_address() {
        assert_eq!(normalized_url("127.0.0.1:7890/"), "http://127.0.0.1:7890/");
        assert_eq!(
            normalized_url("proxy.corp.com:8080/gateway"),
            "http://proxy.corp.com:8080/gateway"
        );
        assert_eq!(normalized_url("http://127.0.0.1:7890"), "http://127.0.0.1:7890");
    }

    /// Re-running normalization over its own output must be a no-op: the value
    /// is normalized once on save and again on env export.
    #[test]
    fn normalizing_is_idempotent() {
        for url in ["127.0.0.1:7890", "[::1]:7890", "socks5://127.0.0.1:1080"] {
            let once = normalized_url(url);
            assert_eq!(normalized_url(&once), once, "{url} re-normalized");
        }
    }

    /// An address that already names a scheme must survive untouched — most of
    /// all a socks proxy, which would stop working if rewritten to `http://`.
    #[test]
    fn proxy_addresses_with_a_scheme_are_left_alone() {
        for url in [
            "http://127.0.0.1:7890",
            "https://proxy.corp.com:8443",
            "socks5://127.0.0.1:1080",
            "socks5h://127.0.0.1:1080",
        ] {
            assert_eq!(normalized_url(url), url);
        }
    }

    /// The repair must not launder a malformed address into a parseable one:
    /// `http://` has a scheme separator but no host, so prefixing it would
    /// produce `http://http://` and quietly accept it.
    #[test]
    fn malformed_addresses_are_still_rejected() {
        for url in ["http://", "socks5://", "http://:7890"] {
            assert!(
                normalize_proxy_settings(enabled_proxy(url)).is_err(),
                "{url} should not be accepted"
            );
        }
    }

    #[test]
    fn enabling_the_proxy_still_requires_an_address() {
        for settings in [
            SystemProxySettings {
                enabled: true,
                proxy_url: None,
                no_proxy: None,
            },
            enabled_proxy("   "),
        ] {
            assert!(normalize_proxy_settings(settings).is_err());
        }
    }

    /// Disabling keeps the stored address as typed: it is only a remembered
    /// value at that point, not something exported to a child process.
    #[test]
    fn disabled_proxy_keeps_its_address_unchanged() {
        let normalized = normalize_proxy_settings(SystemProxySettings {
            enabled: false,
            proxy_url: Some("  127.0.0.1:7890  ".to_string()),
            no_proxy: None,
        })
        .expect("disabled settings never validate the url");

        assert!(!normalized.enabled);
        assert_eq!(normalized.proxy_url.as_deref(), Some("127.0.0.1:7890"));
    }

    /// What actually reaches `HTTP_PROXY` and every spawned agent.
    #[test]
    fn exported_env_value_carries_the_scheme() {
        assert_eq!(
            proxy::proxy_env_value(&enabled_proxy("127.0.0.1:7890")).expect("normalizes"),
            Some("http://127.0.0.1:7890".to_string())
        );
        assert_eq!(
            proxy::proxy_env_value(&SystemProxySettings {
                enabled: false,
                proxy_url: Some("127.0.0.1:7890".to_string()),
                no_proxy: None,
            })
            .expect("disabled is not an error"),
            None
        );
    }

    fn enabled_proxy_bypassing(no_proxy: &str) -> SystemProxySettings {
        SystemProxySettings {
            no_proxy: Some(no_proxy.to_string()),
            ..enabled_proxy("http://10.0.0.2:3128")
        }
    }

    /// Commas, semicolons and line breaks all separate entries, so a list
    /// pasted from anywhere lands as one canonical list — comma-separated with
    /// no spaces, the format the settings page asks for; a repeat keeps its
    /// first spelling.
    #[test]
    fn bypass_list_is_canonicalized_when_the_proxy_is_on() {
        let raw = " corp.example.com;10.0.0.5\n\n.internal , CORP.example.com, ";
        let normalized =
            normalize_proxy_settings(enabled_proxy_bypassing(raw)).expect("a host list is valid");
        assert_eq!(
            normalized.no_proxy.as_deref(),
            Some("corp.example.com,10.0.0.5,.internal")
        );

        let once = normalized.no_proxy.expect("kept");
        let again = normalize_proxy_settings(enabled_proxy_bypassing(&once)).expect("valid");
        assert_eq!(again.no_proxy.as_deref(), Some(once.as_str()), "idempotent");

        for blank in ["", " , ;\n", "，、 "] {
            let normalized =
                normalize_proxy_settings(enabled_proxy_bypassing(blank)).expect("blank is valid");
            assert_eq!(normalized.no_proxy, None, "{blank:?} leaves nothing to store");
        }
    }

    /// The commas a Chinese, Japanese or Arabic keyboard types separate too:
    /// no host contains one, and kept inside an entry they would leave a list
    /// that bypasses nothing.
    #[test]
    fn bypass_list_takes_the_commas_other_keyboards_type() {
        let raw = "a.example，b.example、c.example；d.example،e.example";
        let normalized =
            normalize_proxy_settings(enabled_proxy_bypassing(raw)).expect("a host list is valid");
        assert_eq!(
            normalized.no_proxy.as_deref(),
            Some("a.example,b.example,c.example,d.example,e.example")
        );
    }

    /// Only the separators change; entries are stored and exported as written.
    /// `*.corp.example.com` stays distinct from `.corp.example.com`: most tools
    /// read the dot form as `corp.example.com` itself too, the one host the
    /// star form leaves on the proxy.
    #[test]
    fn a_star_dot_entry_is_kept_as_written() {
        let settings = enabled_proxy_bypassing("*.corp.example.com, .corp.example.com");
        assert_eq!(
            normalize_proxy_settings(settings.clone())
                .expect("valid")
                .no_proxy
                .as_deref(),
            Some("*.corp.example.com,.corp.example.com")
        );
        assert_eq!(
            proxy::no_proxy_env_value(&settings).expect("valid"),
            "localhost,127.0.0.1,::1,[::1],*.corp.example.com,.corp.example.com"
        );
    }

    /// The page shows back whatever the save returns, so a list typed before
    /// the proxy is switched on reads in the same canonical form. (That the
    /// disabled path still never validates is pinned by the control-character
    /// test above.)
    #[test]
    fn bypass_list_is_canonicalized_while_the_proxy_is_off_too() {
        let disabled = normalize_proxy_settings(SystemProxySettings {
            enabled: false,
            ..enabled_proxy_bypassing(" corp.example.com, 10.0.0.5；.internal ")
        })
        .expect("disabled is not an error");
        assert_eq!(
            disabled.no_proxy.as_deref(),
            Some("corp.example.com,10.0.0.5,.internal")
        );
    }

    /// A control character cannot name a host, and a NUL in the exported value
    /// would make the env write panic. Disabling still never validates, so a
    /// bad list can always be switched off, like a bad address.
    #[test]
    fn bypass_list_with_a_control_character_is_rejected_only_while_exported() {
        for bad in ["corp.example.com\u{0}", "a\u{1b}b"] {
            assert!(
                normalize_proxy_settings(enabled_proxy_bypassing(bad)).is_err(),
                "{bad:?} should not be accepted"
            );
            // Refused before anything is written, proxy variables included.
            assert!(proxy::proxy_env_writes(&enabled_proxy_bypassing(bad)).is_err());
        }

        let disabled = normalize_proxy_settings(SystemProxySettings {
            enabled: false,
            ..enabled_proxy_bypassing("  a\u{0}b  ")
        })
        .expect("disabled settings never validate the list");
        assert_eq!(disabled.no_proxy.as_deref(), Some("a\u{0}b"));
    }

    /// What reaches `NO_PROXY` next to the proxy: the loopback hosts first —
    /// always, so an agent's own local services stay reachable through a proxy
    /// on another machine — then the settings' list.
    #[test]
    fn exported_bypass_list_leads_with_the_loopback_hosts() {
        assert_eq!(
            proxy::no_proxy_env_value(&enabled_proxy("http://10.0.0.2:3128")).expect("valid"),
            "localhost,127.0.0.1,::1,[::1]"
        );
        let settings = enabled_proxy_bypassing("corp.example.com, 127.0.0.1, 10.0.0.5");
        assert_eq!(
            proxy::no_proxy_env_value(&settings).expect("valid"),
            "localhost,127.0.0.1,::1,[::1],corp.example.com,10.0.0.5"
        );
    }

    /// Enabling writes the bypass list next to the proxy, in both spellings —
    /// the child processes that read it disagree on which one comes first.
    #[test]
    fn enabling_the_proxy_exports_the_bypass_list() {
        let writes = proxy::proxy_env_writes(&enabled_proxy_bypassing("corp.example.com"))
            .expect("valid settings");
        let written = |key: &str| {
            writes
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, value)| value.as_deref())
        };
        for key in ["NO_PROXY", "no_proxy"] {
            assert_eq!(
                written(key),
                Some(Some("localhost,127.0.0.1,::1,[::1],corp.example.com")),
                "{key}"
            );
        }
        for key in ["HTTP_PROXY", "https_proxy", "ALL_PROXY"] {
            assert_eq!(written(key), Some(Some("http://10.0.0.2:3128")), "{key}");
        }
    }

    /// Disabling removes the bypass list along with the proxy it was written
    /// for, so a stale list cannot outlive its settings.
    #[test]
    fn disabling_the_proxy_removes_the_bypass_list_too() {
        let writes = proxy::proxy_env_writes(&SystemProxySettings {
            enabled: false,
            ..enabled_proxy_bypassing("corp.example.com")
        })
        .expect("disabled is not an error");
        for key in ["HTTP_PROXY", "all_proxy", "NO_PROXY", "no_proxy"] {
            assert!(
                writes.iter().any(|(k, value)| *k == key && value.is_none()),
                "{key} must be removed"
            );
        }
        assert!(writes.iter().all(|(_, value)| value.is_none()));
    }

    /// `*` bypasses everything, but Python and curl only honour it as the
    /// whole value, so it is never exported inside a list.
    #[test]
    fn a_wildcard_bypass_is_exported_alone() {
        let settings = enabled_proxy_bypassing("corp.example.com, *");
        assert_eq!(proxy::no_proxy_env_value(&settings).expect("valid"), "*");
    }

    /// Rows written by a build that stored the address verbatim must heal on
    /// read, so startup exports a usable value without a migration.
    #[tokio::test]
    async fn stored_scheme_less_proxy_heals_on_load() {
        let db = fresh_in_memory_db().await;
        app_metadata_service::upsert_value(
            &db.conn,
            SYSTEM_PROXY_SETTINGS_KEY,
            r#"{"enabled":true,"proxy_url":"127.0.0.1:7890"}"#,
        )
        .await
        .expect("seed legacy proxy row");

        let loaded = load_system_proxy_settings(&db.conn)
            .await
            .expect("load proxy settings");

        assert!(loaded.enabled);
        assert_eq!(
            loaded.proxy_url.as_deref(),
            Some("http://127.0.0.1:7890"),
            "a legacy bare host:port must be repaired on read"
        );
        assert_eq!(
            loaded.no_proxy, None,
            "a row stored before the bypass list existed still parses"
        );
    }
}
