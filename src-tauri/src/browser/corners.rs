//! Rounded corners for an embedded surface.
//!
//! The workspace's panels ("islands") are rounded rectangles that clip their
//! DOM to those corners. An embedded page is a native view painted above the
//! DOM, which CSS cannot clip: where a page fills a panel to its edge, its own
//! square corners would poke out of the panel's rounded ones. The frontend
//! says which corners of the surface meet a rounded panel corner
//! ([`Bounds::radii`]); each platform then does what it can about it — macOS
//! rounds the view's layer, Windows gives the host window a region, and Linux
//! (whose GTK widgets cannot be rounded reliably) stops the view short of the
//! bottom curve instead.
//!
//! Everything here is pure geometry; the platform calls live in the shims.

use super::types::{Bounds, CornerRadii};

/// What a platform applies: one radius — neither CALayer nor a round-rect
/// region takes a radius per corner — and the corners it goes on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rounding {
    pub radius: f64,
    pub top_left: bool,
    pub top_right: bool,
    pub bottom_right: bool,
    pub bottom_left: bool,
}

/// A radius worth applying: finite and positive, anything else square.
fn usable(radius: f64) -> f64 {
    if radius.is_finite() && radius > 0.0 {
        radius
    } else {
        0.0
    }
}

/// The rounding `bounds` asks for, or `None` for a square surface. The radius
/// is the largest of the corners that asked for one (in practice they are all
/// the panel's one radius), no more than half the shorter side — what CSS
/// does to a radius that does not fit either.
pub fn rounding(bounds: &Bounds) -> Option<Rounding> {
    let CornerRadii {
        top_left,
        top_right,
        bottom_right,
        bottom_left,
    } = bounds.radii;
    let [top_left, top_right, bottom_right, bottom_left] =
        [top_left, top_right, bottom_right, bottom_left].map(usable);
    let largest = top_left.max(top_right).max(bottom_right).max(bottom_left);
    let fits = (bounds.width.max(0.0) / 2.0).min(bounds.height.max(0.0) / 2.0);
    let radius = largest.min(fits);
    // Under half a pixel rounds nothing anyone can see.
    if radius < 0.5 {
        return None;
    }
    Some(Rounding {
        radius,
        top_left: top_left > 0.0,
        top_right: top_right > 0.0,
        bottom_right: bottom_right > 0.0,
        bottom_left: bottom_left > 0.0,
    })
}

/// Linux: where the surface's own placement has to stop for the panel's
/// rounded bottom to show. A GTK widget cannot be rounded reliably, so a page
/// reaching a rounded bottom corner is cut short by the radius instead, and
/// the panel's fill (the placeholder under it) shows in the strip below. The
/// top is left alone: a panel's header always sits above a page.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn clear_of_rounded_bottom(bounds: Bounds) -> Bounds {
    let Some(rounding) = rounding(&bounds) else {
        return bounds;
    };
    if !(rounding.bottom_left || rounding.bottom_right) {
        return bounds;
    }
    Bounds {
        height: (bounds.height - rounding.radius.ceil()).max(0.0),
        ..bounds
    }
}

/// `CACornerMask` bits (`kCALayerMinXMinYCorner` …), in the layer's own
/// coordinates.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod ca_corner {
    pub const MIN_X_MIN_Y: usize = 1 << 0;
    pub const MAX_X_MIN_Y: usize = 1 << 1;
    pub const MIN_X_MAX_Y: usize = 1 << 2;
    pub const MAX_X_MAX_Y: usize = 1 << 3;
}

/// macOS: the `maskedCorners` of a layer for `rounding`. Which edge is MinY
/// depends on whether the layer's geometry ends up flipped on screen
/// (`-[CALayer contentsAreFlipped]`): flipped — as a `WKWebView`'s layer is,
/// the view being flipped — MinY is the top edge; otherwise it is the bottom.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn ca_corner_mask(rounding: &Rounding, min_y_is_top: bool) -> usize {
    let (top, bottom) = if min_y_is_top {
        (
            (ca_corner::MIN_X_MIN_Y, ca_corner::MAX_X_MIN_Y),
            (ca_corner::MIN_X_MAX_Y, ca_corner::MAX_X_MAX_Y),
        )
    } else {
        (
            (ca_corner::MIN_X_MAX_Y, ca_corner::MAX_X_MAX_Y),
            (ca_corner::MIN_X_MIN_Y, ca_corner::MAX_X_MIN_Y),
        )
    };
    let mut mask = 0;
    if rounding.top_left {
        mask |= top.0;
    }
    if rounding.top_right {
        mask |= top.1;
    }
    if rounding.bottom_left {
        mask |= bottom.0;
    }
    if rounding.bottom_right {
        mask |= bottom.1;
    }
    mask
}

/// Windows: the window region of a surface `width` × `height` device pixels
/// in size. A round rectangle over the whole window (`CreateRoundRectRgn` with
/// an ellipse of `diameter`), with a square patch OR-ed back over each corner
/// that stays square. Rectangles are `[left, top, right, bottom]`, right and
/// bottom exclusive, as GDI takes them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub struct RegionPlan {
    pub width: i32,
    pub height: i32,
    pub diameter: i32,
    pub square_patches: Vec<[i32; 4]>,
}

/// The region for `rounding` on a window of `width` × `height` device pixels
/// at `scale` device pixels per logical one; `None` = no region (the whole
/// window), which is also the answer for a window too small to round.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn region_plan(
    rounding: Option<Rounding>,
    width: i32,
    height: i32,
    scale: f64,
) -> Option<RegionPlan> {
    let rounding = rounding?;
    if width <= 0 || height <= 0 {
        return None;
    }
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let radius = (rounding.radius * scale)
        .min(f64::from(width) / 2.0)
        .min(f64::from(height) / 2.0);
    let diameter = (radius * 2.0).round() as i32;
    if diameter < 1 {
        return None;
    }
    // The patch covers the whole curve of its corner, so it is the radius
    // rounded up.
    let side = (radius.ceil() as i32).clamp(1, width.min(height));
    let mut square_patches = Vec::new();
    if !rounding.top_left {
        square_patches.push([0, 0, side, side]);
    }
    if !rounding.top_right {
        square_patches.push([width - side, 0, width, side]);
    }
    if !rounding.bottom_right {
        square_patches.push([width - side, height - side, width, height]);
    }
    if !rounding.bottom_left {
        square_patches.push([0, height - side, side, height]);
    }
    Some(RegionPlan {
        width,
        height,
        diameter,
        square_patches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(width: f64, height: f64, radii: [f64; 4]) -> Bounds {
        Bounds {
            x: 10.0,
            y: 20.0,
            width,
            height,
            radii: CornerRadii {
                top_left: radii[0],
                top_right: radii[1],
                bottom_right: radii[2],
                bottom_left: radii[3],
            },
        }
    }

    #[test]
    fn a_square_surface_has_no_rounding() {
        assert_eq!(rounding(&bounds(300.0, 200.0, [0.0; 4])), None);
        // Nothing a platform should be handed: not a number, negative,
        // infinite, or too small to see.
        assert_eq!(
            rounding(&bounds(300.0, 200.0, [f64::NAN, -4.0, f64::INFINITY, 0.3])),
            None
        );
        // And nothing to round on a surface with no area.
        assert_eq!(rounding(&bounds(0.0, 200.0, [14.0; 4])), None);
    }

    #[test]
    fn the_bottom_of_an_island_rounds_its_bottom_corners() {
        let r = rounding(&bounds(300.0, 200.0, [0.0, 0.0, 14.0, 14.0])).unwrap();
        assert_eq!(r.radius, 14.0);
        assert!(!r.top_left && !r.top_right);
        assert!(r.bottom_left && r.bottom_right);
    }

    #[test]
    fn one_radius_the_largest_and_no_more_than_fits() {
        let r = rounding(&bounds(300.0, 200.0, [0.0, 0.0, 10.0, 14.0])).unwrap();
        assert_eq!(r.radius, 14.0);
        assert!(r.bottom_right && r.bottom_left);
        let r = rounding(&bounds(300.0, 20.0, [0.0, 0.0, 33.6, 33.6])).unwrap();
        assert_eq!(r.radius, 10.0);
    }

    #[test]
    fn linux_stops_short_of_a_rounded_bottom_only() {
        let rounded = bounds(300.0, 200.0, [0.0, 0.0, 14.0, 14.0]);
        let placed = clear_of_rounded_bottom(rounded);
        assert_eq!(placed.height, 186.0);
        assert_eq!((placed.x, placed.y, placed.width), (10.0, 20.0, 300.0));
        // A fractional radius takes the whole pixel it reaches into.
        assert_eq!(
            clear_of_rounded_bottom(bounds(300.0, 200.0, [0.0, 0.0, 0.0, 13.2])).height,
            186.0
        );
        // Square, or rounded only at the top: placed as asked.
        let square = bounds(300.0, 200.0, [0.0; 4]);
        assert_eq!(clear_of_rounded_bottom(square), square);
        let top = bounds(300.0, 200.0, [14.0, 14.0, 0.0, 0.0]);
        assert_eq!(clear_of_rounded_bottom(top), top);
    }

    #[test]
    fn ca_mask_follows_the_layer_orientation() {
        let bottom = Rounding {
            radius: 14.0,
            top_left: false,
            top_right: false,
            bottom_right: true,
            bottom_left: true,
        };
        // A flipped layer (a WKWebView's): MinY is the top edge, so the
        // bottom corners are the MaxY ones.
        assert_eq!(
            ca_corner_mask(&bottom, true),
            ca_corner::MIN_X_MAX_Y | ca_corner::MAX_X_MAX_Y
        );
        // Unflipped: MinY is the bottom edge.
        assert_eq!(
            ca_corner_mask(&bottom, false),
            ca_corner::MIN_X_MIN_Y | ca_corner::MAX_X_MIN_Y
        );
        let top_right = Rounding {
            top_right: true,
            bottom_right: false,
            bottom_left: false,
            ..bottom
        };
        assert_eq!(ca_corner_mask(&top_right, true), ca_corner::MAX_X_MIN_Y);
        assert_eq!(ca_corner_mask(&top_right, false), ca_corner::MAX_X_MAX_Y);
    }

    #[test]
    fn a_region_keeps_the_square_corners_square() {
        let r = rounding(&bounds(300.0, 200.0, [0.0, 0.0, 14.0, 14.0]));
        // 150% scaling: the window is 450 × 300 device pixels, the radius 21.
        let plan = region_plan(r, 450, 300, 1.5).unwrap();
        assert_eq!(plan.diameter, 42);
        assert_eq!(
            plan.square_patches,
            vec![[0, 0, 21, 21], [429, 0, 450, 21]],
            "the top corners are patched back square"
        );
        // Every corner rounded: no patches.
        let all = rounding(&bounds(300.0, 200.0, [8.0; 4]));
        assert!(region_plan(all, 300, 200, 1.0)
            .unwrap()
            .square_patches
            .is_empty());
    }

    #[test]
    fn no_region_when_there_is_nothing_to_round() {
        assert_eq!(region_plan(None, 300, 200, 1.0), None);
        let r = rounding(&bounds(300.0, 200.0, [0.0, 0.0, 14.0, 14.0]));
        assert_eq!(region_plan(r, 0, 200, 1.0), None);
        // A bad scale is read as 1, not as a reason to skip.
        assert_eq!(region_plan(r, 300, 200, f64::NAN).unwrap().diameter, 28);
        // A radius bigger than the window fits is cut to half its side.
        let plan = region_plan(r, 300, 10, 2.0).unwrap();
        assert_eq!(plan.diameter, 10);
        assert_eq!(plan.square_patches, vec![[0, 0, 5, 5], [295, 0, 300, 5]]);
    }
}
