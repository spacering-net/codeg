//! Platform keys: which operating system and CPU a binary is built for.
//!
//! The spelling is the ACP registry's (`darwin-aarch64`, `linux-x86_64`, …),
//! used for `runtime.binary`, an agent's `binary` and `bundled` distributions
//! and the `bin/<platform>/` folder convention (plan §3.1). The list is closed:
//! a manifest naming another key is refused with "needs a newer Codeg".

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::capability::UnknownName;

/// An operating system and CPU pair, in the ACP registry's spelling.
///
/// Variants are declared in the byte order of their wire names, so the derived
/// `Ord` sorts the way any other implementation sorts the strings, and a
/// `BTreeMap<PlatformKey, _>` serializes its keys in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PlatformKey {
    /// `darwin-aarch64`: macOS on Apple silicon.
    DarwinAarch64,
    /// `darwin-x86_64`: macOS on Intel.
    DarwinX86_64,
    /// `linux-aarch64`: Linux on 64-bit ARM.
    LinuxAarch64,
    /// `linux-x86_64`: Linux on x86-64.
    LinuxX86_64,
    /// `windows-aarch64`: Windows on 64-bit ARM.
    WindowsAarch64,
    /// `windows-x86_64`: Windows on x86-64.
    WindowsX86_64,
}

impl PlatformKey {
    /// Every key, in wire-name order.
    pub const ALL: [PlatformKey; 6] = [
        PlatformKey::DarwinAarch64,
        PlatformKey::DarwinX86_64,
        PlatformKey::LinuxAarch64,
        PlatformKey::LinuxX86_64,
        PlatformKey::WindowsAarch64,
        PlatformKey::WindowsX86_64,
    ];

    /// The key as written in manifests.
    pub const fn as_str(self) -> &'static str {
        match self {
            PlatformKey::DarwinAarch64 => "darwin-aarch64",
            PlatformKey::DarwinX86_64 => "darwin-x86_64",
            PlatformKey::LinuxAarch64 => "linux-aarch64",
            PlatformKey::LinuxX86_64 => "linux-x86_64",
            PlatformKey::WindowsAarch64 => "windows-aarch64",
            PlatformKey::WindowsX86_64 => "windows-x86_64",
        }
    }

    /// Whether binaries for this platform are Windows executables (an
    /// entry like `bin/windows-x86_64/ext.exe`).
    pub const fn is_windows(self) -> bool {
        matches!(
            self,
            PlatformKey::WindowsAarch64 | PlatformKey::WindowsX86_64
        )
    }

    /// The platform this build of Codeg runs on, or `None` on a target the
    /// list does not name (then no platform-specific binary can run).
    pub fn current() -> Option<PlatformKey> {
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Some(PlatformKey::DarwinAarch64)
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            Some(PlatformKey::DarwinX86_64)
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            Some(PlatformKey::LinuxAarch64)
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Some(PlatformKey::LinuxX86_64)
        } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
            Some(PlatformKey::WindowsAarch64)
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            Some(PlatformKey::WindowsX86_64)
        } else {
            None
        }
    }
}

impl fmt::Display for PlatformKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PlatformKey {
    type Err = UnknownName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        PlatformKey::ALL
            .iter()
            .copied()
            .find(|key| key.as_str() == s)
            .ok_or_else(|| UnknownName {
                what: "platform",
                value: s.chars().take(128).collect(),
            })
    }
}

impl Serialize for PlatformKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PlatformKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse::<PlatformKey>().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for PlatformKey {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("PlatformKey")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::PlatformKey"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "enum": [
                "darwin-aarch64",
                "darwin-x86_64",
                "linux-aarch64",
                "linux-x86_64",
                "windows-aarch64",
                "windows-x86_64"
            ],
            "description": "Operating system and CPU, in the ACP registry's spelling."
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn platform_key_names_round_trip() {
        for key in PlatformKey::ALL {
            assert_eq!(key.as_str().parse::<PlatformKey>().expect("parse"), key);
            assert_eq!(key.to_string(), key.as_str());
            assert_eq!(
                serde_json::to_value(key).expect("serialize"),
                json!(key.as_str())
            );
        }
        assert!("darwin-arm64".parse::<PlatformKey>().is_err());
        assert!(serde_json::from_value::<PlatformKey>(json!("linux-riscv64")).is_err());
    }

    #[test]
    fn platform_key_order_is_the_wire_name_order() {
        let mut names: Vec<&str> = PlatformKey::ALL.iter().map(|k| k.as_str()).collect();
        let declared = names.clone();
        names.sort_unstable();
        assert_eq!(names, declared);
        let mut sorted = PlatformKey::ALL.to_vec();
        sorted.sort();
        assert_eq!(sorted, PlatformKey::ALL.to_vec());
    }

    #[test]
    fn platform_key_works_as_a_json_map_key() {
        let mut map = BTreeMap::new();
        map.insert(PlatformKey::WindowsX86_64, "bin/windows-x86_64/ext.exe");
        map.insert(PlatformKey::DarwinAarch64, "bin/darwin-aarch64/ext");
        let wire = serde_json::to_string(&map).expect("serialize");
        assert_eq!(
            wire,
            r#"{"darwin-aarch64":"bin/darwin-aarch64/ext","windows-x86_64":"bin/windows-x86_64/ext.exe"}"#
        );
        let back: BTreeMap<PlatformKey, String> = serde_json::from_str(&wire).expect("deserialize");
        assert_eq!(back.len(), 2);
        let via_value: BTreeMap<PlatformKey, String> =
            serde_json::from_value(serde_json::from_str(&wire).expect("value"))
                .expect("deserialize from value");
        assert_eq!(via_value.len(), 2);
    }

    #[test]
    fn platform_key_current_is_known_on_supported_targets() {
        if cfg!(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows"
        )) && cfg!(any(target_arch = "aarch64", target_arch = "x86_64"))
        {
            assert!(PlatformKey::current().is_some());
        }
        if let Some(current) = PlatformKey::current() {
            assert_eq!(current.is_windows(), cfg!(windows));
        }
    }
}
