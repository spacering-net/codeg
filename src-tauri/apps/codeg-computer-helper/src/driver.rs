//! The pinned cua-driver release, and what the helper holds it to.
//!
//! cua-driver is downloaded into codeg's binary cache, a directory the user —
//! and so any agent running as the user — can write to. On macOS the helper
//! runs it as a child that inherits the helper's TCC grants, which makes that
//! file the attack surface: replace it, and your code runs with Screen
//! Recording. So nothing about it is taken on trust from where it came from:
//!
//! * **The digests are ours.** The upstream release publishes `checksums.txt`
//!   and `release-manifest.json` next to the archives, and since 0.32.0 a
//!   Sigstore bundle for each, signed by trycua's release workflow — what
//!   upstream says, which the helper does not take at runtime. The archive
//!   and executable digests below were computed from the v0.86.0 release
//!   assets, once their bundles checked out against that workflow
//!   (`cd-rust-cua-driver.yml` at the release's tag), and are reviewed and
//!   signed with codeg's own code.
//! * **On macOS the running image is checked, not the file.** The helper
//!   starts the driver suspended and checks the process that is about to run
//!   against the designated requirement, the per-architecture cdhash, the
//!   hardened-runtime flag and the entitlement list below, and only then lets
//!   it go (`helper::driver_proc`). A designated requirement alone pins the
//!   signer, not the build — every old or nightly build trycua ever signed
//!   satisfies it — which is what the cdhash is for.
//!
//! Upgrading the driver is a code change to this file: new digests, new
//! cdhashes, reviewed like any other. What a person can do from Settings is
//! fetch this pinned release and remove the driver altogether — never pick
//! another release. An older release left by an earlier codeg stays until
//! then: the cache is shared with any other codeg on the machine, which may
//! still run it.
//!
//! This part — the pins, and what the helper checks against them — is shared
//! by codeg and the helper. Fetching the release into the binary cache stays
//! in codeg (`computer::driver`), which hands the helper the resulting path.

use std::path::PathBuf;

/// The pinned release.
pub const DRIVER_VERSION: &str = "0.86.0";

/// The file name of the executable inside every archive, without `.exe`.
pub const DRIVER_COMMAND: &str = "cua-driver";

/// The key the driver is cached under in the binary cache: a sibling of the
/// agents' own directories, under a name no agent id can take (agent ids are
/// letters, digits, `-`, `_` and `.`), so clearing the driver's cache can
/// never clear an agent's.
pub const DRIVER_CACHE_ID: &str = "@cua-driver";

/// One platform's download, and the digests it must match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverArtifact {
    /// `registry::current_platform()` spelling.
    pub platform: &'static str,
    pub url: &'static str,
    /// Hex SHA-256 of the archive, checked before it is unpacked.
    pub archive_sha256: &'static str,
    /// Hex SHA-256 of the executable inside it, checked before every launch.
    pub executable_sha256: &'static str,
}

/// macOS ships one universal binary for both architectures: the archive
/// without `CuaDriver.app`, which codeg does not use (the helper, not a
/// LaunchServices-launched app, is the TCC principal here).
pub const DRIVER_ARTIFACTS: &[DriverArtifact] = &[
    DriverArtifact {
        platform: "darwin-aarch64",
        url: "https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.86.0/cua-driver-rs-0.86.0-darwin-universal-binary.tar.gz",
        archive_sha256: "f9dbfea98afb8c8dc15f2e3e4bb89b0eedcc1a55219f74e93090c773b8d85c3f",
        executable_sha256: "3d6d90a826bbe994db857ad04629ca082f9296acb8b42bd6781e7d143bea6594",
    },
    DriverArtifact {
        platform: "darwin-x86_64",
        url: "https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.86.0/cua-driver-rs-0.86.0-darwin-universal-binary.tar.gz",
        archive_sha256: "f9dbfea98afb8c8dc15f2e3e4bb89b0eedcc1a55219f74e93090c773b8d85c3f",
        executable_sha256: "3d6d90a826bbe994db857ad04629ca082f9296acb8b42bd6781e7d143bea6594",
    },
    DriverArtifact {
        platform: "linux-aarch64",
        url: "https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.86.0/cua-driver-rs-0.86.0-linux-arm64-binary.tar.gz",
        archive_sha256: "70e048c6a0a0c5e07e9f9f04b3f004ade752c41d5a428b51b09603c8c6290281",
        executable_sha256: "0e9d6799d2e6539ee277b5a103841ec79bd3942468bea43ed1358b5e0f1ba03b",
    },
    DriverArtifact {
        platform: "linux-x86_64",
        url: "https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.86.0/cua-driver-rs-0.86.0-linux-x86_64-binary.tar.gz",
        archive_sha256: "07b49e93c1b05f9f4d60f50ed25e01f0a8ef93ecffb65f255970075c3277afff",
        executable_sha256: "6b15c2266cb90866ac1ffca7080820efdc07813451ca956294d7b7da41efa21e",
    },
    DriverArtifact {
        platform: "windows-aarch64",
        url: "https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.86.0/cua-driver-rs-0.86.0-windows-arm64-binary.zip",
        archive_sha256: "f60a449a8c7791121a8b481a95d83299a314cff5da688bb2bff0dc72975a8af7",
        executable_sha256: "64ac984bf1b3742ab18aaf5007c3c20185e5b0dc0c6c333f553120bb29e974c2",
    },
    DriverArtifact {
        platform: "windows-x86_64",
        url: "https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.86.0/cua-driver-rs-0.86.0-windows-x86_64-binary.zip",
        archive_sha256: "f40bbc4763a54d5d490e80fd62fd775010c531621efe3be107e04d03a79a17cd",
        executable_sha256: "929b51c995f11e658d53dfe84a8b2ab1122f9ce7f037bd6661c270fd1e25dc6b",
    },
];

/// trycua's Team ID, which signs every macOS driver build.
pub const DRIVER_TEAM_ID: &str = "YCK386LBJ7";

/// The driver's signing identifier.
pub const DRIVER_SIGNING_ID: &str = "cua-driver";

/// The designated requirement every macOS driver build satisfies: trycua's
/// Developer ID, identifier `cua-driver`. Copied from
/// `codesign -d -r- cua-driver`.
pub const DRIVER_DESIGNATED_REQUIREMENT: &str = "identifier \"cua-driver\" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */ and certificate leaf[field.1.2.840.113635.100.6.1.13] /* exists */ and certificate leaf[subject.OU] = YCK386LBJ7";

/// The code-directory hashes of the pinned build, one per architecture of the
/// universal binary (`codesign -dv --arch <arch>`). The running image must be
/// one of these.
pub const DRIVER_CDHASHES: &[&str] = &[
    // arm64
    "175f3d8a9d43261412991e7b74243eea38507b1f",
    // x86_64
    "3799e91597ea8707dd8ef102747c30b8d4165247",
];

/// Exactly the entitlements the pinned build carries, and must carry: Apple
/// Events (its `osascript`-backed routes) and screen capture. A build that
/// adds anything is not the build that was reviewed.
pub const DRIVER_ENTITLEMENTS: &[&str] = &[
    "com.apple.security.automation.apple-events",
    "com.apple.security.device.screen-capture",
];

/// Entitlements none of codeg's executables — codeg, the helper, the driver —
/// may carry. Each one lets another process of the same user put code inside
/// the one that has it: a library it did not sign, a `DYLD_*` variable, a
/// debugger. On the driver or the helper that code would run with their TCC
/// grants; on codeg it would run as the process the helper trusts.
pub const DENIED_ENTITLEMENTS: &[&str] = &[
    "com.apple.security.cs.disable-library-validation",
    "com.apple.security.cs.allow-dyld-environment-variables",
    "com.apple.security.cs.allow-unsigned-executable-memory",
    "com.apple.security.cs.disable-executable-page-protection",
    "com.apple.security.cs.debugger",
    "com.apple.security.get-task-allow",
];

/// This platform's pinned download, or `None` where cua-driver ships none.
pub fn artifact_for_current_platform() -> Option<&'static DriverArtifact> {
    let platform = current_platform();
    DRIVER_ARTIFACTS.iter().find(|a| a.platform == platform)
}

/// This platform, spelled as [`DriverArtifact::platform`] is — the spelling of
/// codeg's `acp::registry::current_platform()`, which codeg checks this
/// against in its own tests.
pub fn current_platform() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "darwin-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "darwin-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-aarch64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
}

/// Whether `entitlements` (the keys set to `true`) are exactly the pinned
/// driver's: nothing denied, nothing missing, nothing extra.
pub fn driver_entitlements_ok<S: AsRef<str>>(entitlements: &[S]) -> Result<(), String> {
    let mut have: Vec<&str> = entitlements.iter().map(AsRef::as_ref).collect();
    have.sort_unstable();
    have.dedup();
    if let Some(denied) = have.iter().find(|e| DENIED_ENTITLEMENTS.contains(e)) {
        return Err(format!("the driver carries the entitlement {denied}"));
    }
    let mut want: Vec<&str> = DRIVER_ENTITLEMENTS.to_vec();
    want.sort_unstable();
    if have != want {
        return Err(format!(
            "the driver's entitlements are {have:?}, not the pinned {want:?}"
        ));
    }
    Ok(())
}

/// Where the helper keeps the driver's per-launch home directories.
///
/// Computed from the account database, not from `$HOME`: the helper's
/// decisions do not read the environment it inherited.
pub fn helper_data_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let home = account_home_dir()?;
        let base = if cfg!(target_os = "macos") {
            home.join("Library").join("Application Support")
        } else {
            home.join(".local").join("share")
        };
        Some(base.join("app.codeg").join("computer-helper"))
    }
    #[cfg(windows)]
    {
        dirs::data_local_dir().map(|d| d.join("app.codeg").join("computer-helper"))
    }
}

/// This user's home directory from `getpwuid_r`.
#[cfg(unix)]
fn account_home_dir() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: all out-parameters point at live, correctly sized storage.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: `pw_dir` points into `buf`, NUL-terminated by getpwuid_r.
    let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every platform codeg ships on has a pin, and every pin is a well-formed
    /// digest of the right release.
    #[test]
    fn every_shipping_platform_is_pinned() {
        for platform in [
            "darwin-aarch64",
            "darwin-x86_64",
            "linux-aarch64",
            "linux-x86_64",
            "windows-aarch64",
            "windows-x86_64",
        ] {
            let artifact = DRIVER_ARTIFACTS
                .iter()
                .find(|a| a.platform == platform)
                .unwrap_or_else(|| panic!("no pin for {platform}"));
            for digest in [artifact.archive_sha256, artifact.executable_sha256] {
                assert_eq!(digest.len(), 64, "{platform}");
                assert!(digest
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
            }
            assert!(artifact
                .url
                .contains(&format!("cua-driver-rs-v{DRIVER_VERSION}/")));
            assert!(
                artifact.url.contains("-binary."),
                "{platform}: the plain binary archive"
            );
        }
        assert!(artifact_for_current_platform().is_some());
        for cdhash in DRIVER_CDHASHES {
            assert_eq!(cdhash.len(), 40);
        }
        // The launch requirement and the designated requirement name the
        // same signer.
        assert!(DRIVER_DESIGNATED_REQUIREMENT
            .starts_with(&format!("identifier \"{DRIVER_SIGNING_ID}\" and ")));
        assert!(DRIVER_DESIGNATED_REQUIREMENT.ends_with(&format!("= {DRIVER_TEAM_ID}")));
        assert!(!codeg_protocol::models::agent::is_valid_custom_agent_id(DRIVER_CACHE_ID));
    }

    /// The entitlement check is an exact match: a denied one, a missing one
    /// and an extra one are each refused.
    #[test]
    fn the_driver_must_carry_exactly_its_own_entitlements() {
        assert!(driver_entitlements_ok(DRIVER_ENTITLEMENTS).is_ok());
        let mut reordered: Vec<&str> = DRIVER_ENTITLEMENTS.iter().rev().copied().collect();
        reordered.push(DRIVER_ENTITLEMENTS[0]);
        assert!(driver_entitlements_ok(&reordered).is_ok());

        let mut with_denied = DRIVER_ENTITLEMENTS.to_vec();
        with_denied.push("com.apple.security.cs.disable-library-validation");
        assert!(driver_entitlements_ok(&with_denied)
            .unwrap_err()
            .contains("disable-library-validation"));

        assert!(driver_entitlements_ok(&DRIVER_ENTITLEMENTS[..1]).is_err());

        let mut extra = DRIVER_ENTITLEMENTS.to_vec();
        extra.push("com.apple.security.device.camera");
        assert!(driver_entitlements_ok(&extra).is_err());
    }
}
