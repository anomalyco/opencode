//! Tuning knobs for the experimental timeline media galleries
//! (`packages/session-ui/src/media/experiment.ts`, `opencode#68464`).

use std::hash::{DefaultHasher, Hash, Hasher};

use rune_knobs::{Group, Knob, Knobs};

/// Where a reply's inline-code media galleries sit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Placement {
    Line,
    Reply,
}

/// Which surface keeps a file that both a tool call and a reply mention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dedupe {
    Tools,
    Reply,
    Off,
}

/// Settled tile size for a tool call's image strip when the experiment is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Strip {
    Small,
}

pub const PLACEMENT: Knob = Knob::choice("Placement", &["Under its line", "End of the reply"], 0)
    .about("Images, video and audio a reply names. Switched on in Settings > Experimental")
    .hints(&["Under the line that names each file", "All at the end of the reply"]);

pub const TURN: Knob = Knob::choice("Gallery at the end of the turn", &["Off", "On"], 1)
    .about("Show a gallery of all files the turn named above its footer")
    .hints(&["Off", "On"]);

pub const LIMIT: Knob = Knob::choice("Files shown", &["2", "3", "4", "6", "All"], 2)
    .about("Maximum files a gallery shows before folding the rest behind +N")
    .hints(&["2", "3", "4", "6", "All"]);

pub const DEDUPE: Knob = Knob::choice(
    "A file shown twice",
    &["Stays with the tool call", "Stays with the reply", "Shows twice"],
    0,
)
.about("Where a file both a tool call and a reply name stays")
.hints(&["Stays with the tool call", "Stays with the reply", "Shows twice"]);

/// Settled tile size for tool call images while Media in the timeline is on.
pub const STRIP: Strip = Strip::Small;
/// Also try project-relative and deduplicated folder forms when a path is missing.
pub const LOOKUP: bool = true;
/// Gap between bento gallery tiles in points.
pub const GAP: f32 = 4.0;
/// Tallest height a single-file gallery stands in points.
pub const LONE_HEIGHT: f32 = 360.0;

pub const GROUP: Group = Group::new("Media", "timeline", &[PLACEMENT, TURN, LIMIT, DEDUPE])
    .under("Experimental");

/// Effective runtime configuration for the media experiment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub placement: Placement,
    pub turn: bool,
    pub limit: Option<usize>,
    pub dedupe: Dedupe,
    pub strip: Strip,
    pub lookup: bool,
    pub gap: f32,
    pub lone_height: f32,
}

impl Config {
    pub fn read(enabled: bool, k: &Knobs) -> Self {
        let placement = if k.get(&PLACEMENT).round() as usize == 1 {
            Placement::Reply
        } else {
            Placement::Line
        };
        let turn = k.get(&TURN) > 0.5;
        let limit = match k.get(&LIMIT).round() as usize {
            0 => Some(2),
            1 => Some(3),
            2 => Some(4),
            3 => Some(6),
            _ => None,
        };
        let dedupe = match k.get(&DEDUPE).round() as usize {
            1 => Dedupe::Reply,
            2 => Dedupe::Off,
            _ => Dedupe::Tools,
        };
        Self {
            enabled,
            placement,
            turn,
            limit,
            dedupe,
            strip: STRIP,
            lookup: LOOKUP,
            gap: GAP,
            lone_height: LONE_HEIGHT,
        }
    }

    pub fn stamp(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.enabled.hash(&mut h);
        if self.enabled {
            (
                self.placement,
                self.turn,
                self.limit,
                self.dedupe,
                self.strip,
                self.lookup,
                self.gap.to_bits(),
                self.lone_height.to_bits(),
            )
                .hash(&mut h);
        }
        h.finish()
    }
}
