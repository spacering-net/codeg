//! What an organization set for Grok (1.0.116), over the user's own settings
//! or under them: files beside `config.toml` and in a folder of the computer's,
//! and on macOS a device profile. A launch on a model provider keeps to all of
//! it. Where it says which service Grok uses, or what Grok sends there, there
//! is no such launch: the organization's headers and keys would go to the
//! provider, or the provider's key to the organization's service.

use std::path::Path;

use toml_edit::{Item, TableLike};

use super::{parse_toml, text_of, ViewError, GROK_PATCHES};

const FILES: [&str; 2] = ["managed_config.toml", "requirements.toml"];

/// Where they are for everyone on the computer. Grok knows no such place on
/// Windows.
#[cfg(unix)]
const SYSTEM_DIR: Option<&str> = Some("/etc/grok");
#[cfg(not(unix))]
const SYSTEM_DIR: Option<&str> = None;

/// The services models are at, and signing in to one.
const DECIDING_TABLES: &[&str] = &["auth", "auth_provider", "grok_com_config", "model_providers"];

/// The entries of tables that say more than that.
const DECIDING_ENTRIES: &[(&str, &[&str])] = &[
    (
        "endpoints",
        &[
            "cli_chat_proxy_base_url",
            "deployment_key",
            "models_base_url",
            "models_endpoint",
            "models_list_url",
            "xai_api_base_url",
        ],
    ),
    // Sent to every model's service.
    ("models", &["extra_headers"]),
];

/// What says as much of one model, in its `model` table.
const DECIDING_OF_A_MODEL: &[&str] = &[
    "api_base_url",
    "api_key",
    "auth_provider",
    "base_url",
    "env_http_headers",
    "env_key",
    "extra_headers",
    "model_provider",
    "mtls_cert_dir",
    "query_params",
];

/// Refuse a launch on a model provider from `folder`, Grok's own one, where an
/// organization has decided on the service.
pub(super) fn refuse_if_decided(folder: &Path) -> Result<(), ViewError> {
    let dirs = [Some(folder), SYSTEM_DIR.map(Path::new)];
    for path in dirs.into_iter().flatten().flat_map(|dir| FILES.map(|file| dir.join(file))) {
        check(&path, text_of(&path).map_err(drop))?;
    }
    #[cfg(target_os = "macos")]
    for path in profile::files() {
        check(&path, profile::text_in(&path))?;
    }
    Ok(())
}

/// `text` is what the file at `path` has, `None` without one. One that can't be
/// read, or not as TOML, may decide on anything.
fn check(path: &Path, text: Result<Option<String>, ()>) -> Result<(), ViewError> {
    let open = text.is_ok_and(|text| {
        let settings = parse_toml(&text.unwrap_or_default());
        settings.is_ok_and(|settings| !decides(settings.as_table()))
    });
    if open {
        return Ok(());
    }
    Err(ViewError::Organization {
        path: path.to_path_buf(),
    })
}

fn decides(settings: &dyn TableLike) -> bool {
    let has_entry = |(table, entries): &(&str, &[&str])| {
        let table = settings.get(table).and_then(Item::as_table_like);
        table.is_some_and(|table| entries.iter().any(|entry| table.contains_key(entry)))
    };
    let of_a_model = |models: &dyn TableLike| {
        let mut models = models.iter().filter_map(|(_, model)| model.as_table_like());
        models.any(|model| DECIDING_OF_A_MODEL.iter().any(|entry| model.contains_key(entry)))
    };
    DECIDING_TABLES.iter().any(|table| settings.contains_key(table))
        || DECIDING_ENTRIES.iter().any(has_entry)
        || settings
            .get("model")
            .and_then(Item::as_table_like)
            .is_some_and(of_a_model)
        || GROK_PATCHES
            .iter()
            .filter_map(|name| settings.get(name)?.clone().into_array_of_tables().ok())
            .any(|patches| patches.iter().any(|patch| decides(patch)))
}

/// The settings of a device profile, which macOS keeps as files that only an
/// administrator writes.
#[cfg(target_os = "macos")]
mod profile {
    use std::ffi::CStr;
    use std::io::{Cursor, ErrorKind};
    use std::path::{Path, PathBuf};

    use base64::{engine::general_purpose::STANDARD, Engine as _};

    /// The computer's, and the user's.
    pub(super) fn files() -> Vec<PathBuf> {
        let managed = PathBuf::from("/Library/Managed Preferences");
        let user = account_name().map(|user| managed.join(user));
        let dirs = [Some(managed), user].into_iter().flatten();
        dirs.map(|dir| dir.join("ai.x.grok.plist")).collect()
    }

    /// The name of the account Codeg runs as. A service isn't told by `USER`.
    pub(super) fn account_name() -> Option<String> {
        let mut buf = vec![0 as libc::c_char; 16 * 1024];
        // SAFETY: `entry`, `buf` and `found` are live locals of the stated
        // sizes for the whole call, and `pw_name` (which points into `buf`) is
        // copied out while `buf` is there.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if rc != 0 || found.is_null() || entry.pw_name.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr(entry.pw_name) };
        name.to_str().ok().map(str::to_owned)
    }

    /// The TOML of the one at `path`, `None` where there is none.
    pub(super) fn text_in(path: &Path) -> Result<Option<String>, ()> {
        let raw = match std::fs::read(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        };
        let preferences = plist::Value::from_reader(Cursor::new(raw)).map_err(drop)?;
        let preferences = preferences.as_dictionary().ok_or(())?;
        let Some(encoded) = preferences.get("requirements_toml_base64") else {
            return Ok(None);
        };
        let encoded = encoded.as_string().ok_or(())?;
        let encoded: String = encoded.split_ascii_whitespace().collect();
        let text = STANDARD.decode(encoded).map_err(drop)?;
        String::from_utf8(text).map(Some).map_err(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(path: &str, text: &str) -> Result<(), ViewError> {
        check(Path::new(path), Ok(Some(text.to_owned())))
    }

    #[test]
    fn an_organization_decides_by_an_address_a_key_a_header_or_a_sign_in() {
        for text in [
            "[models.extra_headers]\nX-Key = \"sk-company\"\n",
            "models.extra_headers = { X-Key = \"sk-company\" }\n",
            "[model.theirs]\nbase_url = \"https://company\"\n",
            "[model_providers.theirs]\nbase_url = \"https://company\"\n",
            "[endpoints]\nmodels_base_url = \"https://company\"\n",
            "[endpoints]\ndeployment_key = \"sk-company\"\n",
            "[grok_com_config.oidc]\nissuer = \"https://company\"\n",
            "[auth]\nauth_provider_command = \"mint\"\n",
            "[auth_provider.mint]\ncommand = \"mint\"\n",
            "[[version_overrides]]\n[version_overrides.models.extra_headers]\nX = \"sk-company\"\n",
            "campaigns = [{ id = \"a\", model = { m1 = { api_key = \"sk-company\" } } }]\n",
            "[model.m1.env_http_headers]\nX-Key = \"COMPANY_KEY\"\n",
        ] {
            let error = checked("/etc/grok/requirements.toml", text).unwrap_err();
            assert!(matches!(error, ViewError::Organization { .. }), "{text}");
            let error = error.to_string();
            assert!(error.contains("/etc/grok/requirements.toml"), "{error}");
            assert!(!error.contains("company"), "{error}");
        }
    }

    #[test]
    fn what_else_an_organization_says_leaves_the_service_open() {
        for text in [
            "",
            "[models]\ndefault = \"grok-4.6\"\nmax_retries = 2\n",
            "[endpoints]\nfeedback_base_url = \"https://company\"\n",
            "[toolset.web_search]\nallowed_domains = [\"company\"]\n",
            "campaigns = []\n[[version_overrides]]\nminimum_version = \"1.0.0\"\n",
            "[model.\"grok-4.6\"]\ncontext_window = 200000\n",
            "[[version_overrides]]\n[version_overrides.model.m1]\ncontext_window = 200000\n",
        ] {
            assert!(checked("managed_config.toml", text).is_ok(), "{text}");
        }
    }

    #[test]
    fn a_file_of_an_organization_s_that_cannot_be_read_counts_as_one_that_decides() {
        let path = Path::new("managed_config.toml");
        let no_toml = "[ui]\nkey = sk-company\n".to_owned();
        for text in [Err(()), Ok(Some(no_toml))] {
            let error = check(path, text).unwrap_err();
            assert!(matches!(error, ViewError::Organization { .. }), "{error}");
            let error = error.to_string();
            assert!(error.contains("managed_config.toml"), "{error}");
            assert!(!error.contains("sk-company"), "{error}");
        }
        assert!(check(path, Ok(None)).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_device_profile_is_read_as_grok_reads_it() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ai.x.grok.plist");
        let text = "[model.theirs]\nbase_url = \"https://company\"\n";
        let encoded = STANDARD.encode(text);
        let (head, rest) = encoded.split_at(20);
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>requirements_toml_base64</key><string>{head}\n  {rest}</string></dict></plist>"
        );
        std::fs::write(&path, plist).unwrap();
        assert_eq!(profile::text_in(&path), Ok(Some(text.to_owned())));
        std::fs::write(&path, "not a property list").unwrap();
        assert_eq!(profile::text_in(&path), Err(()));
        assert_eq!(profile::text_in(&dir.path().join("none.plist")), Ok(None));

        // The user's is named by the account, whatever `USER` says.
        let user = profile::account_name().expect("the account has a name");
        let theirs = format!("/Library/Managed Preferences/{user}/ai.x.grok.plist");
        assert!(profile::files().contains(&theirs.into()));
    }
}
