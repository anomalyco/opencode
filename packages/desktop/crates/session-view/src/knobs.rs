//! Timeline and Working motion knobs and spring/curve helpers.

use rune::{Curve, Easing, Spring};
use rune_knobs::{Group, Knob, Knobs};


/// The subagent capsule's fill: 1 is Desktop's (the composer's surface), 0 a bare hairline.
pub const CAPSULE_FILL: Knob = Knob::new("Capsule fill", 0.0, 1.0, 1.0).about("How solid the subagent capsule fill is");
/// Its corner radius in points: 12 is Desktop's; 14 makes a full pill.
pub const CAPSULE_RADIUS: Knob = Knob::new("Capsule radius", 0.0, 14.0, 8.0).step(1.0).about("Corner radius of the subagent capsule");
/// Its hairline: 1 is Desktop's raised ring (the composer's), 0 the faint muted border.
pub const CAPSULE_RING: Knob = Knob::new("Capsule ring", 0.0, 1.0, 1.0).about("Strength of the subagent capsule hairline");

/// Visual surface and placement style for "Jump to latest" (`0`..=`8`), defaulting to today's look.
pub const JUMP_STYLE: Knob = Knob::choice(
    "Jump style",
    &[
        "Today",
        "Subagents pill",
        "Opaque circle",
        "Soft dome",
        "Slim squircle",
        "Wide capsule",
        "Latest pill",
        "Composer tab",
        "Frosted circle",
    ],
    0,
)
.label("Style")
.about("Surface and shape of Jump to latest")
.hints(&[
    "Semi-transparent 32×28 squircle, matching today's default",
    "28 pt composer-matched pill with muted arrow and Latest",
    "32×32 solid floating disc with crisp down arrow",
    "30×30 top-lit monochrome dome with subtle glaze",
    "28×28 solid continuous squircle with soft arrow",
    "44×26 low horizontal capsule over the composer",
    "28 pt rounded pill with Latest and live stream dot",
    "48×20 tab docked on the composer's top trailing rim",
    "32×32 backdrop-blur glass circle (opt-in GPU blur)",
]);

/// Where "Jump to latest" sits: centred above the composer as on Desktop (`virtualizer.tsx:1128`,
/// the default), or at the composer's trailing end. Key stays `"Jump to latest"` so saved overrides
/// persist seamlessly.
pub const JUMP_PLACE: Knob = Knob::choice("Jump to latest", &["Right", "Centre"], 1)
    .label("Position")
    .about("Where Jump to latest sits over composer")
    .hints(&["At the composer's trailing end", "Centred above the composer"]);
/// How far above the composer, and above the pills over it, the timeline fades out into the
/// composer's top edge (p248).
pub const COMPOSER_FADE: Knob = Knob::new("Composer fade", 0.0, 48.0, 16.0).step(1.0).about("Timeline fade reach above composer and pills");

/// A message from another client glows as it lands: a quick rise, then a fast decay with a
/// slower tail (half-lives in seconds), faded to nothing between "Glow fades at" and its length.
pub const GLOW_LENGTH: Knob = Knob::new("Glow length", 0.3, 2.0, 0.9).about("Total seconds an arriving message stays lit");
pub const GLOW_RISE: Knob = Knob::new("Glow rise", 0.0, 0.3, 0.07).about("Seconds an arriving message takes to brighten");
pub const GLOW_DECAY: Knob = Knob::new("Glow decay", 0.02, 0.5, 0.11).about("Fast half-life of the arrival lift");
pub const GLOW_TAIL: Knob = Knob::new("Glow tail", 0.02, 0.8, 0.2).about("Slow tail half-life of arrival lift");
pub const GLOW_FADE: Knob = Knob::new("Glow fades at", 0.1, 1.9, 0.7).about("When the arrival lift finishes fading out");
/// Rows growing in and finished content gliding open, as a spring's duration.
pub const ROW_GROWTH: Knob = Knob::new("Row growth", 0.1, 0.8, 0.32).about("Spring duration for rows growing in");
/// The tail under a turn, where Working hands over to the turn's actions, as a spring.
pub const ACTIONS_TAIL: Knob = Knob::new("Actions tail", 0.1, 0.8, 0.34).about("Spring duration for the turn tail");
/// Jump to latest showing and hiding (tweens, seconds) and how far it rises as it shows.
pub const JUMP_IN: Knob = Knob::new("Jump in", 0.05, 0.5, 0.15).about("Seconds Jump to latest takes to show");
pub const JUMP_OUT: Knob = Knob::new("Jump out", 0.05, 0.5, 0.11).about("Seconds Jump to latest takes to hide");
pub const JUMP_RISE: Knob = Knob::new("Jump rise", 0.0, 12.0, 4.0).step(1.0).about("Points Jump to latest rises on enter");
/// An image flying out of its thumbnail into the viewer and back, as a spring.
pub const IMAGE_FLIGHT: Knob = Knob::new("Image flight", 0.1, 0.8, 0.20).about("Spring duration for opening image viewer");
/// How 22 pt timeline icon tiles frame their glyph when Settings › Experimental › Timeline icon
/// tiles is enabled.
pub const TILE_STYLE: Knob = Knob::choice("Tile style", &["Whisper outline", "Border outline"], 0)
    .about("Frame style for 22 pt timeline icon tiles")
    .hints(&["Quiet whisper surface fill without a ring", "Hairline 1 pt border ring without a fill"]);

/// Monochrome running indicator for 22 pt timeline icon tiles.
pub const TILE_RUNNING: Knob = Knob::choice(
    "Tile running",
    &[
        "Corner spinner",
        "Sheen sweep",
        "Border breath",
        "Soft dot",
        "Micro grid",
        "Calm",
        "Corner ping",
        "Corner orbit",
        "Corner cross",
        "Four corners",
    ],
    0,
)
.about("How running timeline icon tiles show activity")
.hints(&[
    "Spinning monochrome arc on the bottom-right corner",
    "Soft light sweep across the tile face",
    "Hairline 1 pt outline breathes in brightness",
    "Quiet 5 pt corner dot gently breathes",
    "Tiny 2×2 corner grid pulses clockwise",
    "No tile badge; elapsed timer carries liveness",
    "One grid dot pings into opposite corners",
    "Four grid corners traced with a faint afterglow",
    "Grid diagonals trade brightness against each other",
    "Hairline ticks on the tile corners breathe inward",
]);

/// How running subagent elapsed times update in the trailing metadata column.
pub const SUBAGENT_TIMER: Knob = Knob::choice(
    "Subagent timer",
    &["Snap", "Rolling", "Coarse", "Hidden"],
    0,
)
.about("How running subagent elapsed times update")
.hints(&[
    "Jump directly on every whole second",
    "Roll only changing digits with tabular odometer",
    "Update every 10 s under a minute",
    "Hide while running; show on hover",
]);

/// How settled and updated subagent tile lifecycle states read (monochrome; amber/red stay semantic).
pub const TILE_STATUS: Knob = Knob::choice(
    "Tile status",
    &["Today", "Right label", "Inline verb", "Check pip"],
    0,
)
.about("How settled subagent tile states read")
.hints(&[
    "Bare tile and title without extra words",
    "Muted state label in the right column",
    "Muted verb before the row title",
    "Monochrome corner check or update pip",
]);

pub const TILES: Group = Group::new(
    "Tiles",
    "timeline",
    &[TILE_STYLE, TILE_RUNNING, SUBAGENT_TIMER, TILE_STATUS],
)
.under("Timeline");

/// Desktop's Sources experiment (`sources/experiment.ts`, Knobs › Experiments › Sources): a
/// "N sources" chip under a reply that searched the web, opening the turn's searches in a tab.
pub const SOURCES_ENABLED: Knob = Knob::choice("Sources", &["Off", "On"], 0).about("Pages a turn searched and read")
    .hints(&["Hide sources", "Show pages the turn consulted"]);
/// A site's own icon is fetched from that site, which tells it the page was looked at; letters
/// stay on this device.
pub const SOURCES_ICONS: Knob = Knob::choice("Site icons", &["Letters", "Site icon"], 0).about("How a source's site shows")
    .hints(&["Show initials without contacting the site", "Fetch the icon from the site"]);
pub const EXPERIMENTS: Group = Group::new("Experiments", "sources-chip", &[SOURCES_ENABLED, SOURCES_ICONS]);

/// Render Markdown syntax in user message bubbles while leaving plain human prompts unchanged.
pub const USER_MARKDOWN: Knob = Knob::choice("User message Markdown", &["Off", "On"], 1)
    .about("Render Markdown in user message bubbles")
    .hints(&[
        "Plain text user bubbles as typed",
        "Render Markdown syntax in user bubbles",
    ]);

pub const TIMELINE: &[Knob] = &[
    USER_MARKDOWN, GLOW_LENGTH, GLOW_RISE, GLOW_DECAY, GLOW_TAIL, GLOW_FADE, ROW_GROWTH,
    ACTIONS_TAIL, IMAGE_FLIGHT,
];

pub const TIMELINE_GROUP: Group = Group::new("Timeline", "timeline", TIMELINE);

/// Markdown table card surface in assistant replies (`opencode_ui::style::markdown_style`).
/// Defaults to `Console Tray v2` (`1`), matching current `dev` (`#2695`).
pub const TABLE_SURFACE: Knob = Knob::choice(
    "Surface",
    &["Flat card", "Console Tray v2", "Tonal tray", "Hairline"],
    1,
)
.about("Card chrome around reply Markdown tables")
.hints(&[
    "Single bordered card with tinted header",
    "Tinted bezel with one inner wall",
    "Pure tonal bezel with zero strokes",
    "Floating horizontal rules with no card",
]);

/// How a squeezed Markdown table's columns share its width.
pub const TABLE_COLUMNS: Knob = Knob::choice("Columns", &["Proportional", "Widest first"], 0)
    .about("How wide columns share table width")
    .hints(&[
        "Share space proportionally so long text breathes",
        "Shrink the widest column first, keeping short headers flat",
    ]);

/// Horizontal breakout width for top-level reply Markdown tables.
pub const TABLE_WIDTH: Knob = Knob::choice(
    "Width",
    &["In column", "Bleed right", "Bleed symmetric"],
    0,
)
.about("How wide reply tables expand horizontally")
.hints(&[
    "Stay inside the reply prose column",
    "Extend from column into right gutter",
    "Break out evenly on both sides",
]);

/// Whether narrow Markdown tables hug their content width instead of stretching across the column.
pub const TABLE_HUG: Knob = Knob::choice("Hug short tables", &["Off", "On"], 1)
    .about("Shrink narrow tables to fit content")
    .hints(&[
        "Stretch every table across the column",
        "Size narrow tables to their columns",
    ]);

/// Horizontal scroll edge-fade width on overflowing Markdown tables.
pub const TABLE_FADE: Knob = Knob::choice("Edge fade", &["16 pt", "36 pt", "56 pt"], 2)
    .about("Soft fade width on scrolling edges")
    .hints(&[
        "Tight 16 pt horizontal scroll fade",
        "Medium 36 pt horizontal scroll fade",
        "Wide 56 pt horizontal scroll fade",
    ]);

pub const TABLES: Group = Group::new(
    "Tables",
    "timeline",
    &[TABLE_SURFACE, TABLE_COLUMNS, TABLE_WIDTH, TABLE_HUG, TABLE_FADE],
)
.under("Timeline");

/// Pushes the 5 `Tables` knobs into [`opencode_ui::readability`] for this frame's Markdown builds
/// and row memo stamps.
pub fn sync_tables(k: &Knobs) {
    use opencode_ui::readability::{
        TableColumns, TableFade, TableLook, TableWidth, sync_table_knobs,
    };
    let look = match k.get(&TABLE_SURFACE).round() as usize {
        0 => TableLook::Flat,
        2 => TableLook::TonalTray,
        3 => TableLook::Hairline,
        _ => TableLook::ConsoleV2,
    };
    let columns = match k.get(&TABLE_COLUMNS).round() as usize {
        1 => TableColumns::WidestFirst,
        _ => TableColumns::Proportional,
    };
    let width = match k.get(&TABLE_WIDTH).round() as usize {
        1 => TableWidth::BleedRight,
        2 => TableWidth::BleedSymmetric,
        _ => TableWidth::Column,
    };
    let hug = k.get(&TABLE_HUG) > 0.5;
    let fade = match k.get(&TABLE_FADE).round() as usize {
        0 => TableFade::Pt16,
        1 => TableFade::Pt36,
        _ => TableFade::Pt56,
    };
    sync_table_knobs(look, width, hug, fade, columns);
    opencode_ui::readability::set_user_markdown(k.get(&USER_MARKDOWN) > 0.5);
}

/// Composer chrome (`rune-chrome-live`): the model button's provider icon, path, caret and Go
/// badge, the session header's crumb and the context ring's spacing to its cost. Every default
/// but the Go badge is `dev`'s look.
/// The provider's glyph before the model's name: none (C0), bare (C1), or in a 20 pt box (C2–C7).
pub const PROVIDER_ICON: Knob = Knob::choice("Provider icon", &["None", "Bare", "Whisper", "Hairline", "Dome", "Well", "Chip", "Tint"], 0)
    .about("Provider glyph before the model name")
    .hints(&[
        "No glyph, as today (C0)",
        "The glyph alone, muted (C1)",
        "Quiet squircle box (C2)",
        "Hairline outline box, as timeline tiles (C3)",
        "Soft candy dome, as sidebar tiles (C4)",
        "Recessed inset well (C5)",
        "Inverted monochrome chip (C6)",
        "Box tinted in the maker's hue (C7)",
    ]);
/// How the model button names the model.
pub const MODEL_PATH: Knob = Knob::choice("Model path", &["Provider / model", "Model only", "Provider after", "Provider › model"], 0)
    .about("How the model button names it")
    .hints(&[
        "Provider, slash, model, as today",
        "The model's name alone",
        "The model, then its maker faint (C8)",
        "Maker, chevron, model (C9)",
    ]);
/// What sits between the session header's project and title.
pub const HEADER_CRUMB: Knob = Knob::choice("Header crumb", &["Slash", "Chevron", "Chevron, title menu", "Middle dot", "Badge"], 0)
    .about("What joins the header's project and title")
    .hints(&[
        "A slash, and ••• after the title (H0)",
        "A chevron, keeping ••• (H1)",
        "A chevron; the title opens the menu (H2)",
        "A middle dot (H4)",
        "The project in a whisper badge (H5)",
    ]);
/// The context ring, its token count and its cost in the header.
pub const USAGE_SPACING: Knob = Knob::choice("Ring and cost", &["Dot", "Airy", "Hairline", "Wide", "Pill"], 0)
    .about("Spacing between context count and cost")
    .hints(&[
        "A faint dot between, as today (X0)",
        "Tight count, 10 pt to the cost (X1)",
        "A hairline rule between (X2)",
        "12 pt of breathing room (X3)",
        "The cost in a faint pill (X4)",
    ]);
/// How the down chevron after the composer's agent, model and effort picker labels shows.
pub const CARET: Knob = Knob::choice("Caret", &["Always", "On hover", "Never"], 0)
    .about("Down chevron on composer pickers")
    .hints(&[
        "Always shown after the label, as today",
        "Hidden at rest; appears on hover without shifting",
        "No chevron; width collapses",
    ]);

/// Choice for [`CARET`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caret {
    Always,
    Hover,
    Never,
}

impl Caret {
    pub fn from_knob(v: f32) -> Self {
        match v.round() as u8 {
            1 => Self::Hover,
            2 => Self::Never,
            _ => Self::Always,
        }
    }

    /// Whether the trigger reserves the chevron's width (`Always` and `Hover`).
    pub const fn takes_room(self) -> bool {
        !matches!(self, Self::Never)
    }
}

/// The OpenCode Go nameplate after a Go model's name (`pickers::go_badge`), on by default.
pub const GO_BADGE: Knob = Knob::choice("Go badge", &["Off", "On"], 1)
    .about("GO nameplate after Go model names")
    .hints(&["Name alone for Go models", "GO nameplate after the model name"]);
/// Kit's lean from the artifact: C2 with the model alone, H2 and X1.
const CHROME_LEAN: rune_knobs::Preset = rune_knobs::Preset {
    name: "C2 H2 X1",
    values: &[("Provider icon", 2.0), ("Model path", 1.0), ("Header crumb", 2.0), ("Ring and cost", 1.0)],
};
pub const CHROME: Group = Group::new("Composer chrome", "composer-dock", &[PROVIDER_ICON, MODEL_PATH, CARET, GO_BADGE, HEADER_CRUMB, USAGE_SPACING]).presets(&[CHROME_LEAN]);

/// The Working row's sweep (`working.rs`): a wide soft band at a steady speed.
/// Seconds per pass in "Fixed period".
pub const WORKING_PERIOD: Knob = Knob::new("Period", 0.4, 4.0, 0.9).step(0.05).about("Seconds per sweep in fixed-period mode");
/// One pass per period whatever the label's width, or a steady speed.
pub const WORKING_PACE: Knob = Knob::choice("Pace", &["Fixed period", "pt/s"], 1)
    .about("Whether Working sweeps by period or speed")
    .hints(&["Same pass time for any width", "Constant speed in points per second"]);
pub const WORKING_SPEED: Knob = Knob::new("Speed (pt/s)", 20.0, 400.0, 145.0).step(5.0).about("Sweep speed in points per second");
/// The band's width, in points or as a percentage of the label's.
pub const WORKING_BAND: Knob = Knob::new("Band width", 8.0, 240.0, 140.0).step(1.0).about("Width of the moving highlight band");
pub const WORKING_UNIT: Knob = Knob::choice("Band unit", &["pt", "% of label"], 0)
    .about("Units for the Working highlight band width")
    .hints(&["Fixed width in window points", "Percentage of the label width"]);
/// How far the highlight goes from the weak colour to the strong one.
pub const WORKING_INTENSITY: Knob = Knob::new("Intensity", 0.0, 1.0, 0.85).about("Peak brightness of the Working sweep");
/// How much of the band's half-width is a soft edge.
pub const WORKING_SOFTNESS: Knob = Knob::new("Softness", 0.0, 1.0, 1.0).about("Softness of the sweep band's edges");
pub const WORKING_DIRECTION: Knob = Knob::choice("Direction", &["Left to right", "Right to left"], 0)
    .about("Direction the Working highlight sweeps across")
    .hints(&["Sweeps from left to right", "Sweeps from right to left"]);
/// Seconds of rest between passes.
pub const WORKING_PAUSE: Knob = Knob::new("Pause", 0.0, 3.0, 0.0).step(0.05).about("Seconds of rest between Working sweeps");

/// The status line's steadiness (`working::steady`): a new activity shows once it has read steady
/// this long, so a 10 ms thought between two calls never flashes Thinking.
pub const STATUS_SETTLE: Knob = Knob::new("Status settle", 0.0, 1.0, 0.25).step(0.05).about("Seconds a new status must hold first");
/// The least a status shows before the next replaces it.
pub const STATUS_DWELL: Knob = Knob::new("Status dwell", 0.0, 1.5, 0.5).step(0.05).about("Least seconds a status stays shown");

pub const WORKING: Group = Group::new(
    "Working",
    "working",
    &[WORKING_PACE, WORKING_SPEED, WORKING_PERIOD, WORKING_BAND, WORKING_UNIT, WORKING_INTENSITY, WORKING_SOFTNESS, WORKING_DIRECTION, WORKING_PAUSE, STATUS_SETTLE, STATUS_DWELL],
);

/// Bit-exact stamp of all 9 `WORKING_*` shimmer knobs for `TurnTail` memo invalidation.
pub fn working_knobs_stamp(k: &Knobs) -> [u64; 9] {
    [
        u64::from(k.get(&WORKING_PACE).to_bits()),
        u64::from(k.get(&WORKING_SPEED).to_bits()),
        secs(k, &WORKING_PERIOD).to_bits(),
        u64::from(k.get(&WORKING_BAND).to_bits()),
        u64::from(k.get(&WORKING_UNIT).to_bits()),
        u64::from(k.get(&WORKING_INTENSITY).to_bits()),
        u64::from(k.get(&WORKING_SOFTNESS).to_bits()),
        u64::from(k.get(&WORKING_DIRECTION).to_bits()),
        secs(k, &WORKING_PAUSE).to_bits(),
    ]
}

/// Compact hashed stamp of all 9 `WORKING_*` shimmer knobs for row and tool memo invalidation.
pub fn working_shimmer_knobs(k: &Knobs) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    working_knobs_stamp(k).hash(&mut h);
    h.finish()
}

/// A knob in seconds as an `f64`, to the microsecond: the decimal it was written as, not its
/// nearest `f32`.
pub fn secs(k: &Knobs, knob: &Knob) -> f64 {
    (f64::from(k.get(knob)) * 1e6).round() / 1e6
}

/// The arrival glow `t` seconds in (the iOS app's message reveal, shortened).
pub fn glow(k: &Knobs, t: f64) -> f32 {
    let (rise, fade, end) = (secs(k, &GLOW_RISE), secs(k, &GLOW_FADE), secs(k, &GLOW_LENGTH));
    let g = if t < rise {
        let rem = 1.0 - t.max(0.0) / rise;
        1.0 - rem * rem * rem
    } else {
        let d = t - rise;
        0.78 * 0.5f64.powf(d / secs(k, &GLOW_DECAY)) + 0.22 * 0.5f64.powf(d / secs(k, &GLOW_TAIL))
    };
    let out = ((t - fade) / (end - fade).max(1e-3)).clamp(0.0, 1.0);
    (g * (1.0 - out * out * (3.0 - 2.0 * out))) as f32
}

/// How long a glow lasts.
pub fn glow_secs(k: &Knobs) -> f64 {
    secs(k, &GLOW_LENGTH)
}

pub fn growth(k: &Knobs) -> Spring {
    Spring::new(k.get(&ROW_GROWTH), 0.0)
}

pub fn actions_tail(k: &Knobs) -> Spring {
    Spring::new(k.get(&ACTIONS_TAIL), 0.0)
}

/// Bit-exact stamp of all knobs read by `jump::over_scroll` for `timeline-area` memo invalidation.
pub fn jump_knobs_stamp(k: &Knobs) -> [u32; 8] {
    [
        k.get(&JUMP_STYLE).to_bits(),
        k.get(&JUMP_PLACE).to_bits(),
        k.get(&JUMP_IN).to_bits(),
        k.get(&JUMP_OUT).to_bits(),
        k.get(&JUMP_RISE).to_bits(),
        k.get(&CAPSULE_RADIUS).to_bits(),
        k.get(&CAPSULE_FILL).to_bits(),
        k.get(&CAPSULE_RING).to_bits(),
    ]
}

/// Jump to latest's fade and rise: a quick ease out as it shows, a quicker ease in as it hides.
pub fn jump(k: &Knobs, shown: bool) -> Curve {
    if shown {
        Curve::tween(k.get(&JUMP_IN), Easing::cubic(0.2, 0.8, 0.2, 1.0))
    } else {
        Curve::tween(k.get(&JUMP_OUT), Easing::cubic(0.4, 0.0, 1.0, 1.0))
    }
}
