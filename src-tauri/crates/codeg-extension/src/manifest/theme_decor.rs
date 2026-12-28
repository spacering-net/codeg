//! A theme's decor: what it adds to its colors ([`ThemeDecor`]).
//!
//! A theme pack is content from anyone, shown in every window. So its decor
//! holds no CSS: it names a part of the interface ([`DECOR_PARTS`]) and gives
//! numbers, colors ([`is_paintable_color`]) and SVG path data,
//! and the frontend writes the CSS with its own selectors
//! (`src/lib/theme-decor/compile.ts`). A pack therefore cannot load a URL,
//! select an element it was not given, cover content or take a click.
//!
//! What of a decor this Codeg does not know, a field or a part, is left out
//! and told ([`ThemeDecor::ignored`]), so a pack made for a newer Codeg still
//! shows the rest of its look. What it does know has to be right: a value of
//! the wrong kind or out of range, a missing field or the name of a drawing
//! there is not refuses the decor.
//!
//! In a manifest `art` names the file of each drawing; the file holds the
//! drawing as JSON ([`drawing_schema`]). [`ThemeDecor::read_drawings`] reads
//! them when a package is checked and when its contributions are loaded, and
//! the frontend puts them in their places (`lookupExtensionTheme`).
//!
//! That whole, a decor with its drawings in `art`, is what
//! [`check_theme_decor`] checks here and `src/lib/theme-decor/sanitize.ts`
//! again before it is used. The two follow the same rules;
//! `schema/theme-decor-vectors.json` holds cases for both. The schemas are in
//! `theme_decor.schema.json` next to this file.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use super::theme::is_paintable_color;
use super::PackagePath;

/// The parts of the interface a theme can style.
pub const DECOR_PARTS: [&str; 19] = [
    "island",
    "tab",
    "composer",
    "notice",
    "message",
    "buttonPrimary",
    "button",
    "field",
    "menu",
    "menuItem",
    "dialog",
    "toggle",
    "tabs",
    "row",
    "card",
    "toast",
    "tooltip",
    "scrollbar",
    "progress",
];

/// The largest decor with its drawings, as compact JSON in UTF-8 bytes. No
/// file of a drawing is larger either.
pub const MAX_DECOR_BYTES: usize = 384 * 1024;
/// The most drawings in one decor.
pub const MAX_DECOR_DRAWINGS: usize = 128;
/// The most shapes in one drawing.
pub const MAX_DECOR_SHAPES: usize = 48;
/// The longest path data of one shape, in bytes.
pub const MAX_DECOR_PATH_LEN: usize = 8192;
/// The most backgrounds of one part's state or one scene layer.
pub const MAX_DECOR_PAINTS: usize = 8;
/// The most stops of one gradient.
pub const MAX_DECOR_STOPS: usize = 8;
/// The most shadows of one part's state.
pub const MAX_DECOR_SHADOWS: usize = 5;
/// The most layers of one scene.
pub const MAX_DECOR_SCENE_LAYERS: usize = 10;
/// The most groups of particles in one scene.
pub const MAX_DECOR_PARTICLE_GROUPS: usize = 4;
/// The most particles in one scene, all groups together.
pub const MAX_DECOR_PARTICLES: f64 = 160.0;
/// The most backdrops of the new conversation page.
pub const MAX_DECOR_BACKDROPS: usize = 10;
/// The most parts of its figure.
pub const MAX_DECOR_FIGURE_PARTS: usize = 32;

/// How many of the fields nobody knows are told.
pub const MAX_DECOR_IGNORED: usize = 32;

/// The largest drawing on a part, in pixels.
const PART_ART_SIZE: f64 = 320.0;
/// The largest drawing in a scene, in pixels.
const SCENE_ART_SIZE: f64 = 3200.0;

/// The first value of a decor outside the rules.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("decor{pointer}: {reason}")]
pub struct ThemeDecorError {
    /// Where, as a JSON pointer into the decor; empty for the whole of it.
    pub pointer: String,
    /// The rule.
    pub reason: String,
}

type Checked<T = ()> = Result<T, ThemeDecorError>;

fn refuse<T>(at: &str, reason: impl Into<String>) -> Checked<T> {
    Err(ThemeDecorError {
        pointer: at.to_owned(),
        reason: reason.into(),
    })
}

fn object<'a>(value: &'a Value, at: &str) -> Checked<&'a Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => refuse(at, "expected an object"),
    }
}

/// Runs `check` on the field `key`, when it is there.
fn field(
    map: &Map<String, Value>,
    at: &str,
    key: &str,
    check: impl FnOnce(&Value, &str) -> Checked,
) -> Checked {
    match map.get(key) {
        Some(value) => check(value, &format!("{at}/{key}")),
        None => Ok(()),
    }
}

fn number(value: &Value, at: &str, min: f64, max: f64) -> Checked<f64> {
    match value.as_f64() {
        Some(number) if number >= min && number <= max => Ok(number),
        _ => refuse(at, format!("expected a number from {min} to {max}")),
    }
}

/// A check for a number from `min` to `max`.
fn between(min: f64, max: f64) -> impl Fn(&Value, &str) -> Checked {
    move |value, at| number(value, at, min, max).map(|_| ())
}

fn one_of(value: &Value, at: &str, allowed: &[&str]) -> Checked {
    match value.as_str() {
        Some(text) if allowed.contains(&text) => Ok(()),
        _ => refuse(at, format!("expected one of {}", allowed.join(", "))),
    }
}

fn color(value: &Value, at: &str) -> Checked {
    match value.as_str() {
        Some(text) if is_paintable_color(text) => Ok(()),
        _ => refuse(
            at,
            "expected a color: #rgb, #rrggbb, #rrggbbaa, or a complete rgb(), hsl() or oklch() of numbers",
        ),
    }
}

fn flag(value: &Value, at: &str) -> Checked {
    if value.is_boolean() {
        Ok(())
    } else {
        refuse(at, "expected true or false")
    }
}

/// Whether `value` is SVG path data: commands, numbers and separators,
/// starting with a move. Nothing in it could end the attribute the frontend
/// writes it into.
pub fn is_decor_path(value: &str) -> bool {
    value.len() <= MAX_DECOR_PATH_LEN
        && matches!(value.as_bytes().first(), Some(b'M' | b'm'))
        && value.bytes().all(|b| {
            b.is_ascii_digit()
                || matches!(b, b'.' | b',' | b' ' | b'+' | b'-')
                || matches!(
                    b.to_ascii_uppercase(),
                    b'M' | b'L' | b'H' | b'V' | b'C' | b'S' | b'Q' | b'T' | b'A' | b'Z'
                )
        })
}

fn path_data(value: &Value, at: &str) -> Checked {
    match value.as_str() {
        Some(text) if is_decor_path(text) => Ok(()),
        _ => refuse(at, "expected SVG path data"),
    }
}

/// Whether `value` names a drawing: 1 to 64 lower-case ASCII letters, digits
/// or `-`, starting with a letter or digit.
fn is_drawing_name(value: &str) -> bool {
    value.len() <= 64
        && !value.is_empty()
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn list(
    value: &Value,
    at: &str,
    min: usize,
    max: usize,
    check: impl Fn(&Value, &str) -> Checked,
) -> Checked {
    match value.as_array() {
        Some(items) if items.len() >= min && items.len() <= max => {
            for (index, item) in items.iter().enumerate() {
                check(item, &format!("{at}/{index}"))?;
            }
            Ok(())
        }
        _ => refuse(at, format!("expected a list of {min} to {max} items")),
    }
}

/// Two numbers, the first from `x.0` to `x.1`, the second from `y.0` to `y.1`.
fn pair(value: &Value, at: &str, x: (f64, f64), y: (f64, f64)) -> Checked<(f64, f64)> {
    match value.as_array().map(Vec::as_slice) {
        Some([first, second]) => Ok((
            number(first, &format!("{at}/0"), x.0, x.1)?,
            number(second, &format!("{at}/1"), y.0, y.1)?,
        )),
        _ => refuse(at, "expected a list of 2 items"),
    }
}

/// The smallest and the largest of something, in this order.
fn range(value: &Value, at: &str, min: f64, max: f64) -> Checked {
    let (low, high) = pair(value, at, (min, max), (min, max))?;
    if low > high {
        return refuse(at, "expected the smaller number first");
    }
    Ok(())
}

/// One check of a decor.
struct Check<'a> {
    /// The drawings there are.
    drawings: Option<&'a Map<String, Value>>,
    /// The places of the fields nobody knows.
    ignored: RefCell<Vec<String>>,
}

impl Check<'_> {
    /// `value` as an object with every field of `required`. One that is
    /// neither there nor in `optional` is noted and otherwise left alone.
    fn fields<'v>(
        &self,
        value: &'v Value,
        at: &str,
        required: &[&str],
        optional: &[&str],
    ) -> Checked<&'v Map<String, Value>> {
        let map = object(value, at)?;
        for key in map.keys() {
            if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
                self.ignore(at, key);
            }
        }
        for key in required {
            if !map.contains_key(*key) {
                return refuse(&format!("{at}/{key}"), "missing field");
            }
        }
        Ok(map)
    }

    fn ignore(&self, at: &str, key: &str) {
        let mut ignored = self.ignored.borrow_mut();
        if ignored.len() < MAX_DECOR_IGNORED {
            let key: String = key.chars().take(64).collect();
            ignored.push(format!(
                "{at}/{}",
                key.replace('~', "~0").replace('/', "~1")
            ));
        }
    }

    fn stops(&self, value: &Value, at: &str) -> Checked {
        list(value, at, 2, MAX_DECOR_STOPS, |value, at| {
            let map = self.fields(value, at, &["color", "at"], &[])?;
            field(map, at, "color", color)?;
            field(map, at, "at", between(0.0, 100.0))
        })
    }

    /// A color, or a gradient in the drawing's own units.
    fn ink(&self, value: &Value, at: &str) -> Checked {
        let Value::Object(map) = value else {
            return color(value, at);
        };
        let unit = |value: &Value, at: &str| {
            pair(value, at, (-4096.0, 8192.0), (-4096.0, 8192.0)).map(|_| ())
        };
        let map = match map.get("type").and_then(Value::as_str) {
            Some("linear") => self.fields(value, at, &["type", "from", "to", "stops"], &[])?,
            Some("radial") => self.fields(value, at, &["type", "at", "radius", "stops"], &[])?,
            _ => return refuse(&format!("{at}/type"), "expected one of linear, radial"),
        };
        for key in ["from", "to", "at"] {
            field(map, at, key, unit)?;
        }
        field(map, at, "radius", between(0.1, 8192.0))?;
        field(map, at, "stops", |value, at| self.stops(value, at))
    }

    fn drawing(&self, value: &Value, at: &str) -> Checked {
        let map = self.fields(value, at, &["box", "shapes"], &[])?;
        field(map, at, "box", |value, at| {
            pair(value, at, (1.0, 4096.0), (1.0, 4096.0)).map(|_| ())
        })?;
        field(map, at, "shapes", |value, at| {
            list(value, at, 1, MAX_DECOR_SHAPES, |value, at| {
                let optional = ["fill", "stroke", "strokeWidth", "opacity"];
                let map = self.fields(value, at, &["d"], &optional)?;
                field(map, at, "d", path_data)?;
                field(map, at, "fill", |value, at| self.ink(value, at))?;
                field(map, at, "stroke", color)?;
                field(map, at, "strokeWidth", between(0.0, 64.0))?;
                field(map, at, "opacity", between(0.0, 1.0))
            })
        })
    }

    fn art_name(&self, value: &Value, at: &str) -> Checked {
        let known = value
            .as_str()
            .is_some_and(|name| self.drawings.is_some_and(|all| all.contains_key(name)));
        if known {
            Ok(())
        } else {
            refuse(at, "expected the name of a drawing in art")
        }
    }

    fn linear(&self, value: &Value, at: &str) -> Checked {
        let map = self.fields(value, at, &["type", "angle", "stops"], &[])?;
        field(map, at, "type", |value, at| one_of(value, at, &["linear"]))?;
        field(map, at, "angle", between(0.0, 360.0))?;
        field(map, at, "stops", |value, at| self.stops(value, at))
    }

    fn paint(&self, value: &Value, at: &str, max_size: f64) -> Checked {
        match object(value, at)?.get("type").and_then(Value::as_str) {
            Some("linear") => self.linear(value, at),
            Some("radial") => {
                let map = self.fields(value, at, &["type", "at", "size", "stops"], &[])?;
                field(map, at, "at", |value, at| {
                    pair(value, at, (-50.0, 150.0), (-50.0, 150.0)).map(|_| ())
                })?;
                field(map, at, "size", |value, at| {
                    pair(value, at, (1.0, 200.0), (1.0, 200.0)).map(|_| ())
                })?;
                field(map, at, "stops", |value, at| self.stops(value, at))
            }
            Some("art") => {
                let required = ["type", "art", "at", "size"];
                let map = self.fields(value, at, &required, &["color", "repeat", "flip"])?;
                field(map, at, "art", |value, at| self.art_name(value, at))?;
                field(map, at, "at", |value, at| {
                    pair(value, at, (0.0, 100.0), (0.0, 100.0)).map(|_| ())
                })?;
                field(map, at, "size", |value, at| {
                    pair(value, at, (1.0, max_size), (1.0, max_size)).map(|_| ())
                })?;
                field(map, at, "color", color)?;
                for key in ["repeat", "flip"] {
                    field(map, at, key, |value, at| {
                        one_of(value, at, &["x", "y", "both"])
                    })?;
                }
                Ok(())
            }
            _ => refuse(&format!("{at}/type"), "expected one of linear, radial, art"),
        }
    }

    /// The paint and shadows of one state, out of `map`.
    fn look(&self, map: &Map<String, Value>, at: &str) -> Checked {
        field(map, at, "paint", |value, at| {
            list(value, at, 0, MAX_DECOR_PAINTS, |value, at| {
                self.paint(value, at, PART_ART_SIZE)
            })
        })?;
        field(map, at, "shadow", |value, at| {
            list(value, at, 0, MAX_DECOR_SHADOWS, |value, at| {
                let optional = ["x", "y", "blur", "spread", "inset"];
                let map = self.fields(value, at, &["color"], &optional)?;
                field(map, at, "color", color)?;
                field(map, at, "x", between(-24.0, 24.0))?;
                field(map, at, "y", between(-24.0, 24.0))?;
                field(map, at, "blur", between(0.0, 64.0))?;
                field(map, at, "spread", between(-24.0, 12.0))?;
                field(map, at, "inset", flag)
            })
        })
    }

    fn part(&self, name: &str, value: &Value, at: &str) -> Checked {
        let optional: &[&str] = match name {
            "composer" | "island" => &["paint", "shadow", "hover", "active", "edge", "cap"],
            _ => &["paint", "shadow", "hover", "active"],
        };
        let map = self.fields(value, at, &[], optional)?;
        self.look(map, at)?;
        for state in ["hover", "active"] {
            field(map, at, state, |value, at| {
                self.look(self.fields(value, at, &[], &["paint", "shadow"])?, at)
            })?;
        }
        field(map, at, "edge", |value, at| {
            let map = self.fields(value, at, &["color"], &["gradient", "width"])?;
            field(map, at, "color", color)?;
            field(map, at, "gradient", |value, at| self.linear(value, at))?;
            field(map, at, "width", between(0.5, 3.0))
        })?;
        field(map, at, "cap", |value, at| {
            let map = self.fields(
                value,
                at,
                &["art", "size"],
                &["color", "overlap", "behind", "end"],
            )?;
            field(map, at, "art", |value, at| self.art_name(value, at))?;
            field(map, at, "color", color)?;
            field(map, at, "size", |value, at| {
                pair(value, at, (8.0, 1280.0), (2.0, 24.0)).map(|_| ())
            })?;
            field(map, at, "overlap", between(0.0, 12.0))?;
            for (key, min, max) in [("behind", 8.0, 1280.0), ("end", 4.0, 160.0)] {
                field(map, at, key, |value, at| {
                    let map = self.fields(value, at, &["art", "width"], &[])?;
                    field(map, at, "art", |value, at| self.art_name(value, at))?;
                    field(map, at, "width", between(min, max))
                })?;
            }
            Ok(())
        })
    }

    /// One group of particles; answers how many there are.
    fn particles(&self, value: &Value, at: &str) -> Checked<f64> {
        let required = ["art", "count", "size", "speed", "opacity"];
        let map = self.fields(value, at, &required, &["color", "sway", "spin"])?;
        field(map, at, "art", |value, at| {
            list(value, at, 1, 8, |value, at| self.art_name(value, at))
        })?;
        field(map, at, "color", color)?;
        field(map, at, "count", between(1.0, MAX_DECOR_PARTICLES))?;
        field(map, at, "size", |value, at| range(value, at, 1.0, 48.0))?;
        field(map, at, "speed", |value, at| range(value, at, 2.0, 160.0))?;
        field(map, at, "sway", between(0.0, 80.0))?;
        field(map, at, "spin", between(0.0, 120.0))?;
        field(map, at, "opacity", |value, at| range(value, at, 0.0, 1.0))?;
        Ok(map.get("count").and_then(Value::as_f64).unwrap_or(0.0))
    }

    fn scene(&self, value: &Value, at: &str) -> Checked {
        let map = self.fields(value, at, &["layers"], &["particles", "islandOpacity"])?;
        field(map, at, "layers", |value, at| {
            list(value, at, 0, MAX_DECOR_SCENE_LAYERS, |value, at| {
                let map = self.fields(value, at, &["paint"], &["opacity", "motion", "period"])?;
                field(map, at, "paint", |value, at| {
                    list(value, at, 1, MAX_DECOR_PAINTS, |value, at| {
                        self.paint(value, at, SCENE_ART_SIZE)
                    })
                })?;
                field(map, at, "opacity", between(0.0, 1.0))?;
                field(map, at, "motion", |value, at| {
                    one_of(value, at, &["sway", "glow"])
                })?;
                field(map, at, "period", between(4.0, 120.0))
            })
        })?;
        field(map, at, "islandOpacity", between(0.6, 1.0))?;
        field(map, at, "particles", |value, at| {
            self.particle_groups(value, at)
        })
    }

    fn particle_groups(&self, value: &Value, at: &str) -> Checked {
        list(value, at, 0, MAX_DECOR_PARTICLE_GROUPS, |value, at| {
            self.particles(value, at).map(|_| ())
        })?;
        let mut total = 0.0;
        for group in value.as_array().into_iter().flatten() {
            total += group.get("count").and_then(Value::as_f64).unwrap_or(0.0);
        }
        if total > MAX_DECOR_PARTICLES {
            return refuse(at, format!("more than {MAX_DECOR_PARTICLES} particles"));
        }
        Ok(())
    }

    /// The new conversation page.
    fn welcome(&self, value: &Value, at: &str) -> Checked {
        let optional = ["sky", "backdrop", "pile", "particles", "figure"];
        let map = self.fields(value, at, &[], &optional)?;
        field(map, at, "sky", |value, at| {
            list(value, at, 0, MAX_DECOR_PAINTS, |value, at| {
                self.paint(value, at, SCENE_ART_SIZE)
            })
        })?;
        field(map, at, "backdrop", |value, at| {
            list(value, at, 0, MAX_DECOR_BACKDROPS, |value, at| {
                let optional = ["color", "bottom", "opacity"];
                let map = self.fields(value, at, &["art", "height"], &optional)?;
                field(map, at, "art", |value, at| self.art_name(value, at))?;
                field(map, at, "color", color)?;
                field(map, at, "height", between(8.0, 800.0))?;
                field(map, at, "bottom", between(-200.0, 400.0))?;
                field(map, at, "opacity", between(0.0, 1.0))
            })
        })?;
        field(map, at, "pile", |value, at| {
            let required = ["color", "shade", "ground", "ledge", "text", "seconds"];
            let map = self.fields(value, at, &required, &["light"])?;
            for key in ["color", "shade", "light"] {
                field(map, at, key, color)?;
            }
            field(map, at, "ground", |value, at| range(value, at, 0.0, 160.0))?;
            field(map, at, "ledge", between(0.0, 24.0))?;
            field(map, at, "text", between(0.0, 12.0))?;
            field(map, at, "seconds", between(5.0, 180.0))
        })?;
        field(map, at, "particles", |value, at| {
            self.particle_groups(value, at)
        })?;
        field(map, at, "figure", |value, at| {
            let map = self.fields(value, at, &["size", "at", "parts"], &[])?;
            field(map, at, "size", |value, at| {
                pair(value, at, (16.0, 480.0), (16.0, 480.0)).map(|_| ())
            })?;
            field(map, at, "at", between(0.0, 100.0))?;
            field(map, at, "parts", |value, at| {
                list(value, at, 1, MAX_DECOR_FIGURE_PARTS, |value, at| {
                    self.figure_part(value, at)
                })
            })
        })
    }

    fn figure_part(&self, value: &Value, at: &str) -> Checked {
        let optional = ["after", "enter", "seconds", "marks", "idle", "follow"];
        let map = self.fields(value, at, &["art", "box"], &optional)?;
        field(map, at, "art", |value, at| self.art_name(value, at))?;
        field(map, at, "box", |value, at| match value.as_array() {
            Some(items) if items.len() == 4 => {
                for (index, item) in items.iter().enumerate() {
                    let min = if index < 2 { -480.0 } else { 1.0 };
                    number(item, &format!("{at}/{index}"), min, 480.0)?;
                }
                Ok(())
            }
            _ => refuse(at, "expected a list of 4 items"),
        })?;
        field(map, at, "after", between(0.0, 120.0))?;
        field(map, at, "enter", |value, at| {
            one_of(value, at, &["roll", "drop", "grow", "fade"])
        })?;
        field(map, at, "seconds", between(0.1, 20.0))?;
        field(map, at, "marks", |value, at| self.art_name(value, at))?;
        field(map, at, "idle", |value, at| {
            one_of(value, at, &["blink", "puff", "hop", "swing"])
        })?;
        field(map, at, "follow", between(0.0, 12.0))
    }

    fn mode(&self, value: &Value, at: &str) -> Checked {
        let map = self.fields(value, at, &[], &["scene", "welcome", "parts"])?;
        field(map, at, "scene", |value, at| self.scene(value, at))?;
        field(map, at, "welcome", |value, at| self.welcome(value, at))?;
        field(map, at, "parts", |value, at| {
            let map = self.fields(value, at, &[], &DECOR_PARTS)?;
            for name in DECOR_PARTS {
                field(map, at, name, |value, at| self.part(name, value, at))?;
            }
            Ok(())
        })
    }
}

/// Checks a decor with its drawings in `art`. Answers the places of what it
/// holds that this Codeg does not know, at most [`MAX_DECOR_IGNORED`] of them.
///
/// # Errors
///
/// The first value outside the rules.
pub fn check_theme_decor(value: &Value) -> Result<Vec<String>, ThemeDecorError> {
    check_decor(value, |check, _name, drawing, at| {
        check.drawing(drawing, at)
    })
}

/// Checks a decor, what stands under each name of `art` with `art_entry`.
fn check_decor(
    value: &Value,
    mut art_entry: impl FnMut(&Check, &str, &Value, &str) -> Checked,
) -> Result<Vec<String>, ThemeDecorError> {
    let mut check = Check {
        drawings: None,
        ignored: RefCell::default(),
    };
    let map = check.fields(value, "", &[], &["art", "light", "dark"])?;
    if value.to_string().len() > MAX_DECOR_BYTES {
        return refuse("", format!("larger than {MAX_DECOR_BYTES} bytes"));
    }
    if let Some(art) = map.get("art") {
        let drawings = object(art, "/art")?;
        if drawings.len() > MAX_DECOR_DRAWINGS {
            return refuse("/art", format!("more than {MAX_DECOR_DRAWINGS} drawings"));
        }
        for (name, art) in drawings {
            let at = format!("/art/{name}");
            if !is_drawing_name(name) {
                return refuse(&at, "expected a name like snow-flake");
            }
            art_entry(&check, name, art, &at)?;
        }
        check.drawings = Some(drawings);
    }
    field(map, "", "light", |value, at| check.mode(value, at))?;
    field(map, "", "dark", |value, at| check.mode(value, at))?;
    Ok(check.ignored.into_inner())
}

/// A scene behind the workspace, component looks and the files of the
/// drawings both use, all checked but for what is in the files. Kept as it was
/// written: only the frontend reads into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeDecor {
    value: Value,
    art: BTreeMap<String, PackagePath>,
    ignored: Vec<String>,
}

/// The drawings of a decor, read and checked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DecorDrawings {
    /// By the file each came from.
    pub files: BTreeMap<String, Value>,
    /// What they hold that this Codeg does not know and leaves out: the
    /// drawing as a JSON pointer into the decor, and the place in its file.
    pub ignored: Vec<(String, String)>,
}

impl ThemeDecor {
    /// Checks `value`.
    ///
    /// # Errors
    ///
    /// The first value outside the rules.
    pub fn new(value: Value) -> Result<Self, ThemeDecorError> {
        let mut art = BTreeMap::new();
        let ignored = check_decor(&value, |_check, name, file, at| {
            let path = file
                .as_str()
                .and_then(|file| PackagePath::new(file).ok())
                .filter(|path| path.extension().as_deref() == Some("json"));
            match path {
                Some(path) => {
                    art.insert(name.to_owned(), path);
                    Ok(())
                }
                None => refuse(at, "expected the path of a .json file in the package"),
            }
        })?;
        Ok(Self {
            value,
            art,
            ignored,
        })
    }

    /// The file of each drawing, by its name.
    pub fn art(&self) -> &BTreeMap<String, PackagePath> {
        &self.art
    }

    /// Reads the drawings from the package at `root` and checks the decor with
    /// them in it. Blocking file I/O.
    ///
    /// # Errors
    ///
    /// The first file that could not be read or the first value outside the
    /// rules, at the name of the drawing.
    pub fn read_drawings(&self, root: &Path) -> Result<DecorDrawings, ThemeDecorError> {
        if self.art.is_empty() {
            return Ok(DecorDrawings::default());
        }
        let mut files = BTreeMap::new();
        let mut art = Map::new();
        for (name, path) in &self.art {
            let drawing = read_drawing(root, path)
                .or_else(|reason| refuse(&format!("/art/{name}"), format!("{path}: {reason}")))?;
            files.insert(path.as_str().to_owned(), drawing.clone());
            art.insert(name.clone(), drawing);
        }
        let mut whole = self.value.clone();
        whole["art"] = Value::Object(art);
        let ignored = check_theme_decor(&whole).map_err(|error| {
            match self.place_in_file(&error.pointer) {
                Some((pointer, place)) => ThemeDecorError {
                    pointer,
                    reason: format!("{place}: {}", error.reason),
                },
                None => error,
            }
        })?;
        Ok(DecorDrawings {
            files,
            ignored: ignored
                .iter()
                .filter_map(|pointer| self.place_in_file(pointer))
                .collect(),
        })
    }

    /// `/art/snow/shapes/0` as `/art/snow` and `drawings/snow.json/shapes/0`;
    /// `None` for a place that is in no drawing.
    fn place_in_file(&self, pointer: &str) -> Option<(String, String)> {
        let rest = pointer.strip_prefix("/art/")?;
        let (name, place) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let path = self.art.get(name)?;
        Some((format!("/art/{name}"), format!("{path}{place}")))
    }

    /// What it holds that this Codeg does not know and leaves out, as JSON
    /// pointers into it.
    pub fn ignored(&self) -> &[String] {
        &self.ignored
    }

    /// The decor as JSON.
    pub fn as_value(&self) -> &Value {
        &self.value
    }
}

/// The drawing in the file at `path`, not checked. A `$schema` in it is for
/// the author's editor.
fn read_drawing(root: &Path, path: &PackagePath) -> Result<Value, String> {
    let bytes = path.read(root, MAX_DECOR_BYTES as u64)?;
    let mut drawing: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if let Value::Object(map) = &mut drawing {
        map.remove("$schema");
    }
    Ok(drawing)
}

impl Serialize for ThemeDecor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ThemeDecor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ThemeDecor::new(Value::deserialize(deserializer)?)
            .map_err(<D::Error as serde::de::Error>::custom)
    }
}

/// The schemas of [`ThemeDecor`], of a drawing and of the types they refer to,
/// by name.
fn schemas() -> Map<String, Value> {
    serde_json::from_str(include_str!("theme_decor.schema.json"))
        .expect("theme_decor.schema.json is an object")
}

/// Takes the schema `name` and those it refers to out of [`schemas`].
fn schema_with_definitions(name: &str) -> (Value, Map<String, Value>) {
    fn refer(value: &Value, all: &Map<String, Value>, used: &mut Map<String, Value>) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    let name = value
                        .as_str()
                        .filter(|_| key == "$ref")
                        .and_then(|target| target.strip_prefix("#/$defs/"));
                    match name {
                        Some(name) if !used.contains_key(name) => {
                            let schema = all.get(name).expect("theme_decor.schema.json has it");
                            used.insert(name.to_owned(), schema.clone());
                            refer(schema, all, used);
                        }
                        Some(_) => {}
                        None => refer(value, all, used),
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    refer(item, all, used);
                }
            }
            _ => {}
        }
    }
    let all = schemas();
    let root = all
        .get(name)
        .cloned()
        .expect("theme_decor.schema.json has it");
    let mut used = Map::new();
    refer(&root, &all, &mut used);
    (root, used)
}

/// The schema of the file of a drawing, with the types it refers to.
pub fn drawing_schema() -> (Value, Map<String, Value>) {
    schema_with_definitions("ThemeDecorArt")
}

impl JsonSchema for ThemeDecor {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ThemeDecor")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::ThemeDecor"))
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (own, definitions) = schema_with_definitions("ThemeDecor");
        generator.definitions_mut().extend(definitions);
        Schema::try_from(own).expect("ThemeDecor's schema is an object")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The cases the frontend's `theme-decor.test.ts` reads too.
    #[test]
    fn theme_decor_vectors() {
        let vectors: Value =
            serde_json::from_str(include_str!("../../schema/theme-decor-vectors.json"))
                .expect("vectors");
        for case in vectors["valid"].as_array().expect("valid") {
            let mut ignored = check_theme_decor(&case["decor"])
                .unwrap_or_else(|error| panic!("{}: {error}", case["name"]));
            ignored.sort();
            let expected = case.get("ignored").cloned().unwrap_or_else(|| json!([]));
            assert_eq!(json!(ignored), expected, "{}", case["name"]);
        }
        for case in vectors["invalid"].as_array().expect("invalid") {
            let error =
                check_theme_decor(&case["decor"]).expect_err(case["name"].as_str().expect("name"));
            assert_eq!(
                Some(error.pointer.as_str()),
                case["pointer"].as_str(),
                "{}: {error}",
                case["name"]
            );
        }
    }

    #[test]
    fn theme_decor_too_large() {
        let path = format!("M0 0{}", "L1 1".repeat(2000));
        let shapes: Vec<Value> = (0..25).map(|_| json!({ "d": path })).collect();
        let big = json!({ "box": [8, 8], "shapes": shapes });
        assert!(check_theme_decor(&json!({ "art": { "a": big } })).is_ok());
        let decor = json!({ "art": { "a": big, "b": big } });
        let error = check_theme_decor(&decor).expect_err("too large");
        assert_eq!(error.pointer, "");
    }

    /// Every part a theme can style is one the schema knows.
    #[test]
    fn theme_decor_parts_are_in_the_schema() {
        let schemas = schemas();
        let parts = schemas["ThemeDecorMode"]["properties"]["parts"]["properties"]
            .as_object()
            .expect("parts");
        assert_eq!(
            parts.keys().map(String::as_str).collect::<Vec<_>>(),
            DECOR_PARTS
        );
    }

    #[test]
    fn theme_decor_is_kept_as_written() {
        let value = json!({ "dark": { "parts": { "menu": { "shadow": [{ "color": "#fff" }] } } } });
        let decor: ThemeDecor = serde_json::from_value(value.clone()).expect("decor");
        assert_eq!(serde_json::to_value(&decor).expect("write"), value);
        assert!(serde_json::from_value::<ThemeDecor>(json!({ "light": [] })).is_err());
    }

    /// A package with the decor `{ art: { a: "art/a.json" } }` and `files`.
    fn package(files: &[(&str, String)]) -> (tempfile::TempDir, ThemeDecor) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("art")).expect("mkdir");
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).expect("write");
        }
        let decor = ThemeDecor::new(json!({ "art": { "a": "art/a.json" } })).expect("decor");
        (dir, decor)
    }

    #[test]
    fn theme_decor_drawings_are_read_from_their_files() {
        let drawing = json!({ "box": [8, 8], "shapes": [{ "d": "M0 0L8 8" }] });
        let mut written = drawing.clone();
        written["$schema"] = json!("https://codeg.example/theme-drawing.schema.json");
        let (dir, decor) = package(&[("art/a.json", written.to_string())]);
        let read = decor.read_drawings(dir.path()).expect("drawings");
        assert_eq!(
            read.files,
            BTreeMap::from([("art/a.json".to_owned(), drawing.clone())])
        );
        assert!(read.ignored.is_empty());

        let mut newer = drawing;
        newer["shapes"][0]["glow"] = json!(3);
        let (dir, decor) = package(&[("art/a.json", newer.to_string())]);
        let read = decor.read_drawings(dir.path()).expect("drawings");
        assert_eq!(
            read.ignored,
            [("/art/a".to_owned(), "art/a.json/shapes/0/glow".to_owned())]
        );
    }

    #[test]
    fn theme_decor_drawings_that_are_not_right() {
        let too_large = format!("{{{}}}", " ".repeat(MAX_DECOR_BYTES));
        let cases = [
            ("{".to_owned(), "EOF"),
            (json!([]).to_string(), "expected an object"),
            (
                json!({ "box": [8, 8], "shapes": [{ "d": "url(x)" }] }).to_string(),
                "art/a.json/shapes/0/d: expected SVG path data",
            ),
            (too_large, "more than"),
        ];
        for (text, expected) in cases {
            let (dir, decor) = package(&[("art/a.json", text)]);
            let error = decor.read_drawings(dir.path()).expect_err(expected);
            assert_eq!(error.pointer, "/art/a");
            assert!(error.reason.contains(expected), "{error}");
            assert!(error.reason.contains("art/a.json"), "{error}");
        }
        let (dir, decor) = package(&[]);
        assert!(decor.read_drawings(dir.path()).is_err());
    }

    /// Only files of the package: no way up, no address, no picture.
    #[test]
    fn theme_decor_art_is_paths_in_the_package() {
        for path in [
            json!("../a.json"),
            json!("/etc/a.json"),
            json!("C:/a.json"),
            json!("https://example.com/a.json"),
            json!("art/a.svg"),
            json!(""),
            json!({ "box": [8, 8], "shapes": [{ "d": "M0 0" }] }),
        ] {
            let error = ThemeDecor::new(json!({ "art": { "a": path } })).expect_err("refused");
            assert_eq!(error.pointer, "/art/a", "{path}");
        }
    }

    /// A link inside the package may not lead out of it.
    #[cfg(unix)]
    #[test]
    fn theme_decor_drawing_behind_a_link_out() {
        let outside = tempfile::NamedTempFile::new().expect("file");
        let (dir, decor) = package(&[]);
        std::os::unix::fs::symlink(outside.path(), dir.path().join("art/a.json")).expect("link");
        let error = decor.read_drawings(dir.path()).expect_err("outside");
        assert!(error.reason.contains("outside the package"), "{error}");
    }
}
