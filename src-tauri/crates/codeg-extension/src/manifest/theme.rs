//! Interface themes and terminal color schemes (plan §3.2, the strict value
//! syntax of plan v2.2 §3.2).
//!
//! Theme values reach the first-paint cache and are applied as CSS custom
//! properties, on every backend a client connects to. So they are limited to
//! literals that cannot carry anything else:
//!
//! - **interface theme tokens**: the keys are Codeg's custom-theme tokens
//!   ([`THEME_TOKENS`], the frontend's `CUSTOM_THEME_TOKENS`); `radius` is a
//!   length `<number>(rem|px)`; every other token is a color: `#rgb`,
//!   `#rrggbb`, `#rrggbbaa`, or `rgb(…)`, `hsl(…)`, `oklch(…)` whose
//!   parentheses hold only digits, `.`, `%`, `deg`, spaces and `/`;
//! - **terminal colors**: the keys are xterm's `ITheme` color fields
//!   ([`TERMINAL_COLOR_KEYS`]); every value is a hex color (`#rgb`, `#rrggbb`,
//!   `#rrggbbaa`), the form xterm parses itself.
//!
//! What a theme adds beyond colors is its decor ([`super::theme_decor`]), as
//! strict in its own way.
//!
//! Values are at most 64 characters. The frontend checks them again before
//! applying them.

use std::borrow::Cow;
use std::collections::BTreeMap;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::text::LocalizedText;

use super::theme_decor::ThemeDecor;
use super::ContributionId;

/// The interface theme tokens, in the frontend's order (`CUSTOM_THEME_TOKENS`
/// in `src/lib/custom-style.ts`): shadcn's semantic colors plus `radius`.
pub const THEME_TOKENS: [&str; 32] = [
    "primary",
    "primary-foreground",
    "background",
    "foreground",
    "accent",
    "border",
    "sidebar",
    "radius",
    "card",
    "card-foreground",
    "popover",
    "popover-foreground",
    "secondary",
    "secondary-foreground",
    "muted",
    "muted-foreground",
    "accent-foreground",
    "destructive",
    "input",
    "ring",
    "chart-1",
    "chart-2",
    "chart-3",
    "chart-4",
    "chart-5",
    "sidebar-foreground",
    "sidebar-primary",
    "sidebar-primary-foreground",
    "sidebar-accent",
    "sidebar-accent-foreground",
    "sidebar-border",
    "sidebar-ring",
];

/// The terminal color keys: xterm's `ITheme` color fields.
pub const TERMINAL_COLOR_KEYS: [&str; 27] = [
    "foreground",
    "background",
    "cursor",
    "cursorAccent",
    "selectionBackground",
    "selectionForeground",
    "selectionInactiveBackground",
    "scrollbarSliderBackground",
    "scrollbarSliderHoverBackground",
    "scrollbarSliderActiveBackground",
    "overviewRulerBorder",
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "brightBlack",
    "brightRed",
    "brightGreen",
    "brightYellow",
    "brightBlue",
    "brightMagenta",
    "brightCyan",
    "brightWhite",
];

/// The longest theme or terminal color value.
pub const MAX_THEME_VALUE_LEN: usize = 64;

/// A theme key or value outside the strict syntax.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{key:?}: {reason}")]
pub struct ThemeValueError {
    /// The token or color key.
    pub key: String,
    /// Why it is refused.
    pub reason: &'static str,
}

/// Whether `value` is `#rgb`, `#rrggbb` or `#rrggbbaa`.
pub fn is_hex_color(value: &str) -> bool {
    let Some(digits) = value.strip_prefix('#') else {
        return false;
    };
    matches!(digits.len(), 3 | 6 | 8) && digits.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `value` is an interface theme color literal: a hex color, or
/// `rgb(…)`, `hsl(…)`, `oklch(…)` holding only digits, `.`, `%`, `deg`,
/// spaces and `/`.
pub fn is_theme_color_literal(value: &str) -> bool {
    if value.len() > MAX_THEME_VALUE_LEN {
        return false;
    }
    if is_hex_color(value) {
        return true;
    }
    let inner = ["rgb(", "hsl(", "oklch("]
        .iter()
        .find_map(|prefix| value.strip_prefix(*prefix))
        .and_then(|rest| rest.strip_suffix(')'));
    let Some(inner) = inner else {
        return false;
    };
    let without_units = inner.replace("deg", "");
    without_units.bytes().any(|b| b.is_ascii_digit())
        && without_units
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'%' | b'/' | b' '))
}

/// Whether `value` is a theme color literal ([`is_theme_color_literal`]) that
/// is a color, too. The syntax above also lets through what no browser can
/// paint, `rgb(0)` say: as a custom property that is a color missing, but a
/// canvas throws on it. So: three channels, each of its function's kind, and
/// at most one alpha.
///
/// The pattern the frontend and the schema use for the same is
/// `DECOR_COLOR_SOURCE` in `src/lib/theme-decor/types.ts`.
pub fn is_paintable_color(value: &str) -> bool {
    if !is_theme_color_literal(value) {
        return false;
    }
    let Some((function, inner)) = value
        .strip_suffix(')')
        .and_then(|value| value.split_once('('))
    else {
        return true;
    };
    let (channels, alpha) = match inner.split_once('/') {
        Some((channels, alpha)) => (channels, Some(alpha)),
        None => (inner, None),
    };
    let number = |value: &str| {
        let (whole, fraction) = value.split_once('.').unwrap_or((value, "0"));
        !fraction.is_empty()
            && (value.starts_with('.') || !whole.is_empty())
            && whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
    };
    let percent = |value: &str| value.strip_suffix('%').is_some_and(number);
    let either = |value: &str| number(value) || percent(value);
    let hue = |value: &str| number(value.strip_suffix("deg").unwrap_or(value));
    if alpha.is_some_and(|alpha| !either(alpha.trim_matches(' '))) {
        return false;
    }
    let channels: Vec<&str> = channels.split(' ').filter(|c| !c.is_empty()).collect();
    let &[a, b, c] = channels.as_slice() else {
        return false;
    };
    match function {
        "rgb" => [a, b, c].into_iter().all(number) || [a, b, c].into_iter().all(percent),
        "hsl" => hue(a) && percent(b) && percent(c),
        _ => either(a) && either(b) && hue(c),
    }
}

/// Whether `value` is a radius literal: `<digits>[.<digits>](rem|px)`.
pub fn is_theme_radius_literal(value: &str) -> bool {
    let number = match value
        .strip_suffix("rem")
        .or_else(|| value.strip_suffix("px"))
    {
        Some(number) => number,
        None => return false,
    };
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (number, None),
    };
    !whole.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

/// Checks one interface theme entry.
pub fn check_theme_value(token: &str, value: &str) -> Result<(), ThemeValueError> {
    let error = |reason: &'static str| ThemeValueError {
        key: token.to_owned(),
        reason,
    };
    if !THEME_TOKENS.contains(&token) {
        return Err(error("not a theme token"));
    }
    let ok = if token == "radius" {
        is_theme_radius_literal(value)
    } else {
        is_theme_color_literal(value)
    };
    if ok {
        Ok(())
    } else if token == "radius" {
        Err(error("`radius` must be a length like `0.625rem` or `10px`"))
    } else {
        Err(error(
            "a color must be #rgb, #rrggbb, #rrggbbaa, or rgb(), hsl(), oklch() with numbers only",
        ))
    }
}

/// Checks one terminal color entry.
pub fn check_terminal_color(key: &str, value: &str) -> Result<(), ThemeValueError> {
    let error = |reason: &'static str| ThemeValueError {
        key: key.to_owned(),
        reason,
    };
    if !TERMINAL_COLOR_KEYS.contains(&key) {
        return Err(error("not a terminal color key"));
    }
    if is_hex_color(value) {
        Ok(())
    } else {
        Err(error("a terminal color must be #rgb, #rrggbb or #rrggbbaa"))
    }
}

/// Interface theme token values, all checked ([`check_theme_value`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeTokens(BTreeMap<String, String>);

impl ThemeTokens {
    /// Checks every entry.
    pub fn new(tokens: BTreeMap<String, String>) -> Result<Self, ThemeValueError> {
        for (token, value) in &tokens {
            check_theme_value(token, value)?;
        }
        Ok(Self(tokens))
    }

    /// The value of `token`.
    pub fn get(&self, token: &str) -> Option<&str> {
        self.0.get(token).map(String::as_str)
    }

    /// `(token, value)` pairs, by token.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.0
            .iter()
            .map(|(token, value)| (token.as_str(), value.as_str()))
    }

    /// Whether no token is set.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many tokens are set.
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl Serialize for ThemeTokens {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ThemeTokens {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = BTreeMap::<String, String>::deserialize(deserializer)?;
        ThemeTokens::new(map).map_err(<D::Error as serde::de::Error>::custom)
    }
}

impl JsonSchema for ThemeTokens {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ThemeTokens")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::ThemeTokens"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "propertyNames": { "enum": THEME_TOKENS },
            "additionalProperties": { "type": "string", "minLength": 1, "maxLength": MAX_THEME_VALUE_LEN },
            "description": "Theme token values. `radius` is a length like `0.625rem`; every other token is a color: #rgb, #rrggbb, #rrggbbaa, or rgb(), hsl(), oklch() holding only numbers, %, deg, spaces and /."
        })
    }
}

/// Terminal colors, all checked ([`check_terminal_color`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalColors(BTreeMap<String, String>);

impl TerminalColors {
    /// Checks every entry.
    pub fn new(colors: BTreeMap<String, String>) -> Result<Self, ThemeValueError> {
        for (key, value) in &colors {
            check_terminal_color(key, value)?;
        }
        Ok(Self(colors))
    }

    /// The value of `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    /// `(key, value)` pairs, by key.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.0
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }

    /// Whether no color is set.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many colors are set.
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl Serialize for TerminalColors {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TerminalColors {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = BTreeMap::<String, String>::deserialize(deserializer)?;
        TerminalColors::new(map).map_err(<D::Error as serde::de::Error>::custom)
    }
}

impl JsonSchema for TerminalColors {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("TerminalColors")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::TerminalColors"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "propertyNames": { "enum": TERMINAL_COLOR_KEYS },
            "additionalProperties": { "type": "string", "pattern": "^#(?:[0-9A-Fa-f]{3}|[0-9A-Fa-f]{6}|[0-9A-Fa-f]{8})$" },
            "description": "xterm theme colors as hex: #rgb, #rrggbb or #rrggbbaa."
        })
    }
}

/// An interface theme: token values for light mode, dark mode, or both, and optionally a decor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThemeContribution {
    /// Theme id, unique in this extension.
    pub id: ContributionId,
    /// Name in the theme picker.
    pub title: LocalizedText,
    /// Values in light mode.
    #[serde(default, skip_serializing_if = "ThemeTokens::is_empty")]
    pub light: ThemeTokens,
    /// Values in dark mode.
    #[serde(default, skip_serializing_if = "ThemeTokens::is_empty")]
    pub dark: ThemeTokens,
    /// Drawings, a scene behind the workspace and component looks, beyond the colors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decor: Option<ThemeDecor>,
}

/// A terminal color scheme for light mode, dark mode, or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerminalThemeContribution {
    /// Scheme id, unique in this extension.
    pub id: ContributionId,
    /// Name in the terminal color setting.
    pub title: LocalizedText,
    /// Colors in light mode.
    #[serde(default, skip_serializing_if = "TerminalColors::is_empty")]
    pub light: TerminalColors,
    /// Colors in dark mode.
    #[serde(default, skip_serializing_if = "TerminalColors::is_empty")]
    pub dark: TerminalColors,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn theme_color_literals() {
        for ok in [
            "#fff",
            "#1b1d2b",
            "#1b1d2bcc",
            "oklch(0.55 0.2 260)",
            "oklch(0.55 0.2 260deg / 50%)",
            "rgb(255 0 0)",
            "hsl(210deg 40% 50%)",
        ] {
            assert!(is_theme_color_literal(ok), "{ok}");
        }
        for bad in [
            "",
            "red",
            "#ffff",
            "#ggg",
            "url(x)",
            "rgb(255, 0, 0)",
            "RGB(1 2 3)",
            "oklch(var(--x))",
            "color-mix(in oklch, #fff 40%, transparent)",
            "oklch(0.5 0.2 260",
            "rgb()",
            "rgb(1 2 3) ",
        ] {
            assert!(!is_theme_color_literal(bad), "{bad}");
        }
    }

    /// The cases the frontend and the decor's schema are held to as well.
    #[test]
    fn theme_paintable_colors() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../../schema/theme-decor-vectors.json"))
                .expect("vectors");
        let cases = |key: &str| {
            vectors["colors"][key]
                .as_array()
                .expect("cases")
                .iter()
                .map(|value| value.as_str().expect("text").to_owned())
                .collect::<Vec<_>>()
        };
        for ok in cases("valid") {
            assert!(is_paintable_color(&ok), "{ok}");
        }
        for bad in cases("invalid") {
            assert!(!is_paintable_color(&bad), "{bad}");
        }
    }

    #[test]
    fn theme_radius_literals() {
        for ok in ["0.625rem", "10px", "0rem", "12.5px"] {
            assert!(is_theme_radius_literal(ok), "{ok}");
        }
        for bad in ["", "10", ".5rem", "1.rem", "10em", "-1px", "1 px"] {
            assert!(!is_theme_radius_literal(bad), "{bad}");
        }
    }

    #[test]
    fn theme_tokens_validate_keys_and_values() {
        let theme: ThemeContribution = serde_json::from_value(json!({
            "id": "dusk", "title": { "en": "Dusk" },
            "light": { "primary": "oklch(0.55 0.2 260)", "radius": "0.5rem" },
            "dark": { "background": "#1b1d2b" }
        }))
        .expect("theme");
        assert_eq!(theme.light.get("radius"), Some("0.5rem"));
        assert_eq!(theme.dark.len(), 1);
        assert!(theme.decor.is_none());
        assert!(serde_json::from_value::<ThemeTokens>(json!({ "primary": "url(x)" })).is_err());
        assert!(serde_json::from_value::<ThemeTokens>(json!({ "font": "#fff" })).is_err());
        assert!(serde_json::from_value::<ThemeTokens>(json!({ "radius": "#fff" })).is_err());
    }

    #[test]
    fn theme_terminal_colors_are_hex_only() {
        let scheme: TerminalThemeContribution = serde_json::from_value(json!({
            "id": "dusk", "title": { "en": "Dusk" },
            "dark": { "background": "#1b1d2b", "brightBlue": "#93c5fd" }
        }))
        .expect("terminal theme");
        assert_eq!(scheme.dark.get("brightBlue"), Some("#93c5fd"));
        assert!(scheme.light.is_empty());
        assert!(serde_json::from_value::<TerminalColors>(json!({ "red": "rgb(1 2 3)" })).is_err());
        assert!(
            serde_json::from_value::<TerminalColors>(json!({ "extendedAnsi": "#fff" })).is_err()
        );
    }
}
