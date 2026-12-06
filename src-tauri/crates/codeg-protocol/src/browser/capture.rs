//! What an agent asks a page screenshot for and what it gets back. The
//! pipeline that produces one (crop, scale, encode) is the app's
//! `browser::capture`.

use serde::{Deserialize, Serialize};

/// Output width when the caller names none: the widest a screenshot needs to
/// be to read its text, and about as large as a vision model takes in before
/// scaling it down itself.
pub const DEFAULT_CAPTURE_MAX_WIDTH: u32 = 1568;

/// The most a caller may ask for. A capture is a viewport; a larger number
/// only upsamples.
pub const CAPTURE_MAX_WIDTH_CEILING: u32 = 4096;

/// JPEG quality when that format is asked for. Text stays legible; a page of
/// photographs drops to a fraction of the PNG.
pub const CAPTURE_JPEG_QUALITY: u8 = 85;

/// The most a capture may weigh once encoded. Base64 adds a third and the
/// JSON around it adds little, so this keeps the answer well inside the
/// broker's 16 MiB frame and under what a vision model accepts for one image
/// (5 MB with the base64). A screenshot of a page is far below it; a canvas
/// full of noise at 4096 wide is not, and is scaled down until it is —
/// `max_width` is a ceiling, not a promise.
pub const CAPTURE_MAX_ENCODED_BYTES: usize = 3_500_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CaptureFormat {
    #[default]
    Png,
    Jpeg,
}

impl CaptureFormat {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpeg" => Some(Self::Jpeg),
            _ => None,
        }
    }
}

/// What an agent asks a capture for. `generation` and `ref` name an element
/// from a snapshot to crop to; both or neither.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Output width in pixels; the height follows. Absent or `0` is
    /// [`DEFAULT_CAPTURE_MAX_WIDTH`]; capped at [`CAPTURE_MAX_WIDTH_CEILING`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub format: CaptureFormat,
}

impl CaptureRequest {
    /// The element to crop to, when the request names one.
    pub fn clip_target(&self) -> Option<(&str, &str)> {
        match (self.generation.as_deref(), self.target.as_deref()) {
            (Some(generation), Some(target)) => Some((generation, target)),
            _ => None,
        }
    }
}

/// A rectangle of the page in viewport CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// What an agent gets back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureOutcome {
    pub mime: String,
    /// The image, base64.
    pub data: String,
    /// Pixel size of the image as delivered.
    pub width: u32,
    pub height: u32,
    /// Where the page was when the pixels were taken.
    pub url: String,
    /// The part of the viewport the image shows, in CSS pixels — the whole
    /// viewport, or the element's visible box — so the agent can relate it
    /// to a snapshot's coordinates.
    pub region: CaptureRegion,
    /// Whether `region` is an element rather than the viewport.
    pub clipped: bool,
}
