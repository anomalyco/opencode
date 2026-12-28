//! Composer model-trigger chrome knobs.

use rune_knobs::{Group, Knob};

/// Composer chrome (`rune-chrome-live`): the model button's provider glyph and how it names the
/// model. Both defaults are `dev`'s look.
/// The provider's glyph before the model's name: none, bare, or in a 20 pt whisper box.
pub const PROVIDER_ICON: Knob = Knob::choice("Provider icon", &["None", "Bare", "Whisper"], 0)
    .about("Provider glyph before the model name")
    .hints(&["No glyph, as today", "The glyph alone, muted", "Quiet squircle box"]);
/// How the model button names the model.
pub const MODEL_PATH: Knob = Knob::choice("Model path", &["Provider / model", "Model only"], 0)
    .about("How the model button names it")
    .hints(&["Provider, slash, model, as today", "The model's name alone"]);
pub const CHROME: Group = Group::new("Composer chrome", "composer-dock", &[PROVIDER_ICON, MODEL_PATH]).under("Experimental");
