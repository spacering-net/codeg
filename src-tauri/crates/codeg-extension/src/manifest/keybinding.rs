//! The keyboard shortcut syntax of `contributes.commands[].keybinding`
//! (plan §8.2).
//!
//! The grammar is the one Codeg's own shortcut settings use
//! (`src/lib/keyboard-shortcuts.ts`), so an extension's shortcut registers as
//! a dynamic entry without translation. Case does not matter:
//!
//! ```text
//! keybinding := (modifier "+")* key        e.g. "Mod+Shift+L", "alt+f5", "mod++"
//! modifier   := "mod" | "cmd" | "command" | "meta" | "ctrl" | "control"
//!                                          (all mean Mod: ⌘ on macOS, Ctrl elsewhere)
//!             | "alt" | "option"
//!             | "shift"
//! key        := one printable ASCII character other than space
//!             | "f1" … "f24"
//!             | "space" | "enter" | "return" | "escape" | "esc" | "tab"
//!             | "backspace" | "delete"
//!             | "arrowup" | "up" | "arrowdown" | "down"
//!             | "arrowleft" | "left" | "arrowright" | "right"
//! ```
//!
//! A trailing `++` is the `+` key (`Mod++`). An extension's shortcut is
//! global, so it needs Mod or Alt. The normalized form is
//! `mod+alt+shift+<key>` in lowercase, with aliases resolved (`esc` →
//! `escape`, `up` → `arrowup`, `return` → `enter`).

use std::fmt;
use std::str::FromStr;

/// A keybinding that does not follow the grammar.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid keybinding {value:?}: {reason}")]
pub struct KeybindingError {
    /// The rejected text, cut to 128 characters.
    pub value: String,
    /// Which rule it breaks.
    pub reason: &'static str,
}

/// A parsed keyboard shortcut, kept as written.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Keybinding {
    raw: String,
    mod_key: bool,
    alt: bool,
    shift: bool,
    key: String,
}

impl Keybinding {
    /// Parses a shortcut.
    pub fn parse(text: &str) -> Result<Self, KeybindingError> {
        text.parse()
    }

    /// The shortcut as written in the manifest.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// The normalized form, `mod+alt+shift+<key>` (absent modifiers left
    /// out), as Codeg's shortcut settings store shortcuts.
    pub fn normalized(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(4);
        if self.mod_key {
            parts.push("mod");
        }
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        parts.push(&self.key);
        parts.join("+")
    }

    /// The key, normalized (`l`, `f5`, `arrowup`, `+`).
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Whether Mod (⌘ or Ctrl) is part of the shortcut.
    pub fn has_mod(&self) -> bool {
        self.mod_key
    }

    /// Whether Alt (Option) is part of the shortcut.
    pub fn has_alt(&self) -> bool {
        self.alt
    }

    /// Whether Shift is part of the shortcut.
    pub fn has_shift(&self) -> bool {
        self.shift
    }
}

fn normalize_key(raw: &str) -> Option<String> {
    let key = raw.trim();
    if key.is_empty() {
        return None;
    }
    let mut chars = key.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        return if only.is_ascii_graphic() {
            Some(only.to_string())
        } else {
            None
        };
    }
    if let Some(number) = key.strip_prefix('f') {
        if let Ok(n) = number.parse::<u8>() {
            if (1..=24).contains(&n) && !number.starts_with('0') {
                return Some(format!("f{n}"));
            }
        }
        return None;
    }
    let named = match key {
        "space" | "spacebar" => "space",
        "enter" | "return" => "enter",
        "escape" | "esc" => "escape",
        "tab" => "tab",
        "backspace" => "backspace",
        "delete" => "delete",
        "arrowup" | "up" => "arrowup",
        "arrowdown" | "down" => "arrowdown",
        "arrowleft" | "left" => "arrowleft",
        "arrowright" | "right" => "arrowright",
        _ => return None,
    };
    Some(named.to_owned())
}

impl fmt::Display for Keybinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl FromStr for Keybinding {
    type Err = KeybindingError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let error = |reason: &'static str| KeybindingError {
            value: s.chars().take(128).collect(),
            reason,
        };
        let raw = s.trim();
        let lowered = raw.to_ascii_lowercase();
        if lowered.is_empty() {
            return Err(error("it is empty"));
        }
        let (prefix, key_raw) = if lowered == "+" {
            ("", "+")
        } else if let Some(prefix) = lowered.strip_suffix("++") {
            (prefix, "+")
        } else {
            match lowered.rfind('+') {
                Some(at) => (&lowered[..at], &lowered[at + 1..]),
                None => ("", lowered.as_str()),
            }
        };
        if matches!(
            key_raw.trim(),
            "shift" | "meta" | "control" | "ctrl" | "alt" | "option" | "mod" | "cmd" | "command"
        ) {
            return Err(error("the last part must be a key, not a modifier"));
        }
        let key = normalize_key(key_raw).ok_or_else(|| error("unknown key"))?;
        let mut mod_key = false;
        let mut alt = false;
        let mut shift = false;
        for part in prefix
            .split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            match part {
                "mod" | "cmd" | "command" | "meta" | "ctrl" | "control" => mod_key = true,
                "alt" | "option" => alt = true,
                "shift" => shift = true,
                _ => return Err(error("unknown modifier")),
            }
        }
        if !mod_key && !alt {
            return Err(error("an extension's shortcut needs Mod or Alt"));
        }
        Ok(Self {
            raw: raw.to_owned(),
            mod_key,
            alt,
            shift,
            key,
        })
    }
}

crate::manifest::string_wire!(
    Keybinding,
    ::schemars::json_schema!({
        "type": "string",
        "minLength": 1,
        "description": "A keyboard shortcut such as `Mod+Shift+L`: modifiers (`Mod`, `Alt`, `Shift`) and one key joined by `+`. `Mod` is ⌘ on macOS and Ctrl elsewhere; Mod or Alt is required."
    })
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keybinding_parses_and_normalizes() {
        let cases = [
            ("Mod+Shift+L", "mod+shift+l"),
            ("ctrl+alt+K", "mod+alt+k"),
            ("Cmd+,", "mod+,"),
            ("alt+F5", "alt+f5"),
            ("Mod++", "mod++"),
            ("mod+shift++", "mod+shift++"),
            ("Option+Up", "alt+arrowup"),
            ("mod+Esc", "mod+escape"),
            ("mod+return", "mod+enter"),
            ("shift+alt+mod+9", "mod+alt+shift+9"),
        ];
        for (raw, normalized) in cases {
            let binding = Keybinding::parse(raw).expect(raw);
            assert_eq!(binding.normalized(), normalized, "{raw}");
            assert_eq!(binding.as_str(), raw);
        }
    }

    #[test]
    fn keybinding_rejects_malformed_shortcuts() {
        for bad in [
            "",
            "L",
            "shift+l",
            "mod+",
            "mod+shift",
            "mod+hyper+l",
            "mod+f25",
            "mod+f0",
            "mod+pageup",
            "mod+é",
        ] {
            assert!(Keybinding::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn keybinding_serde_is_the_text_as_written() {
        let binding: Keybinding =
            serde_json::from_value(serde_json::json!("Mod+Shift+L")).expect("deserialize");
        assert_eq!(binding.normalized(), "mod+shift+l");
        assert_eq!(
            serde_json::to_value(&binding).expect("serialize"),
            serde_json::json!("Mod+Shift+L")
        );
        assert!(serde_json::from_value::<Keybinding>(serde_json::json!("nope")).is_err());
    }
}
