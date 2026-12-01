//! Timeline and terminal quoting, composer comment cards, floating quote-comment editor, and
//! inline code/diff line comments for OpenCode (Rune).
//!
//! Both [`quote`] and [`line_comments`] share the compact comment field machine
//! (`quote::comment::Field`), `@` path search, and the composer's pending comment cards inside
//! one cohesive feature crate with object-safe host boundaries ([`quote::QuoteHost`] and
//! [`line_comments::LineCommentsHost`]).

#![forbid(unsafe_code)]

pub mod line_comments;
pub mod quote;

pub use line_comments::{LineComments, LineCommentsHost, Range, Spot, Surface};
pub use quote::{FollowUp, OUTLINE_QUOTE, Pending, QuoteHost, Quotes, SendResult};

/// Snaps shell-relative coordinate `v` (inside a container at window point `origin`) onto the
/// device-pixel grid at `scale`, matching Rune's half-up rounding (`(x + 0.5).floor()`).
///
/// Floating toolbars and cards that follow scrolled content live outside the scroll container and
/// therefore carry no inherited `rigid` scroll translation. Snapping their placement onto whole
/// device pixels and pairing it with `El::paint_contained` keeps the outer frame, icons, and text
/// baselines locked in phase across fractional scales and zoom levels instead of jittering ±1 px.
pub(crate) fn snap_device_px(v: f32, origin: f32, scale: f32) -> f32 {
    if scale > 0.0 && scale.is_finite() && v.is_finite() && origin.is_finite() {
        ((origin + v) * scale + 0.5).floor() / scale - origin
    } else {
        v
    }
}
