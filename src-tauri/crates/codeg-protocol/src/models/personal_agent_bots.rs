//! An assistant's face (a shape and a colour, 10.6) as its row stores it and
//! as the delegation wire carries it. The rest of 1.6's assistant models are
//! the app's `models::personal_agent_bots`.

use serde::{Deserialize, Serialize};

/// The thirteen things codeg draws an assistant as (`bot-shapes.ts`): the
/// ring — the SpaceRing mark, the primary's — and twelve things a coder
/// works with.
pub const BOT_SHAPES: [&str; 13] = [
    "ring",
    "terminal",
    "braces",
    "shield",
    "chip",
    "bug",
    "cursor",
    "gear",
    "file",
    "magnifier",
    "package",
    "rocket",
    "mug",
];
/// The shapes a new assistant is given by default: all but the ring, which
/// is the primary's.
pub const DEFAULT_SHAPES: [&str; 12] = [
    "terminal",
    "braces",
    "shield",
    "chip",
    "bug",
    "cursor",
    "gear",
    "file",
    "magnifier",
    "package",
    "rocket",
    "mug",
];
/// The shapes the assistants had before these, each to the one it is read
/// as now (as `bot-shapes.ts`' `RENAMED`).
pub const RENAMED_SHAPES: [(&str, &str); 10] = [
    ("stand", "terminal"),
    ("donut", "braces"),
    ("gummy", "shield"),
    ("tape", "chip"),
    ("nut", "bug"),
    ("magnet", "cursor"),
    ("set_square", "file"),
    ("cookie", "magnifier"),
    ("frame", "package"),
    ("watch", "rocket"),
];
/// The eleven colours.
pub const BOT_COLORS: [&str; 11] = [
    "black", "brown", "red", "orange", "yellow", "green", "teal", "blue", "purple", "magenta",
    "gray",
];
/// The colours a new assistant is given by default: all but black, which is
/// the primary's.
pub const DEFAULT_COLORS: [&str; 10] = [
    "brown", "red", "orange", "yellow", "green", "teal", "blue", "purple", "magenta", "gray",
];

/// An assistant's avatar as its row stores it: a face (shape and colour), or
/// one of the avatars the assistants of the collaboration settings had,
/// which the rows made before 1.6 carry and which the owner may still pick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotAvatar {
    Face { shape: String, color: String },
    Monogram { color: String },
    Emoji { emoji: String, color: String },
    Image { data_url: String },
}

impl BotAvatar {
    /// The default face for an assistant: by its uid, the same on every
    /// machine and in the page that previews it (FNV-1a over the uid).
    pub fn default_for(uid: &str) -> Self {
        let h = fnv1a(uid);
        BotAvatar::Face {
            shape: DEFAULT_SHAPES
                [((h / DEFAULT_COLORS.len() as u32) % DEFAULT_SHAPES.len() as u32) as usize]
                .to_string(),
            color: DEFAULT_COLORS[(h % DEFAULT_COLORS.len() as u32) as usize].to_string(),
        }
    }

    /// Read a stored avatar; anything unreadable is a monogram. A face of
    /// a shape since renamed reads as the shape it became.
    pub fn parse(raw: &str) -> Self {
        let mut avatar = serde_json::from_str(raw).unwrap_or(BotAvatar::Monogram {
            color: "violet".into(),
        });
        if let BotAvatar::Face { shape, .. } = &mut avatar {
            if let Some((_, now)) = RENAMED_SHAPES
                .iter()
                .find(|(was, _)| *was == shape.as_str())
            {
                *shape = (*now).to_string();
            }
        }
        avatar
    }
}

/// FNV-1a 32 over `s`'s bytes: how a default face is picked from a uid,
/// here and in the page that previews it.
pub fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}
