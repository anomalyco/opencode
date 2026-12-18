#![forbid(unsafe_code)]
//! Fail-closed restricted-icon SVG admission for plugin-declared icons (`icons/<name>.svg`).
//!
//! Delegates directly to Rune's canonical [`rune::admit_icon_svg`] (`SvgLimits::DEFAULT_ICON`) so
//! `opencode-plugin-runtime` maintains zero duplicated XML/SVG parsing or limit tables.

pub use rune::{SanitizedSvg as SanitizedIcon, SvgDiagnostic, SvgDiagnosticKind, SvgLimits};

/// Validates and canonicalizes an untrusted restricted plain-geometry icon SVG via
/// [`rune::admit_icon_svg`], mapping structured diagnostics to display strings for plugin console
/// logging.
pub fn sanitize(svg: &str) -> Result<SanitizedIcon, String> {
    rune::admit_icon_svg(svg).map_err(|diag| diag.to_string())
}
