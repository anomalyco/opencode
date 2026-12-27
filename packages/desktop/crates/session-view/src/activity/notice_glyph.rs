//! What a notice's glyph says and how a non-divider notice row draws (`tile` and `classic`),
//! shared by the `22 pt` tile a standalone notice leads with and the bare mark a tool group's row
//! draws (`event_row::notice_mark`), so the same notice never changes icon or loses its failure
//! state when it groups (Hex annotation `1796927034837`).

use opencode_kit::model::{Notice, NoticeKind, Outcome};
use rune::{El, Icon, Transition, col, row, text};

use super::event_row;
use super::script_notice;
use super::tiles::{self, RightWord, TileKind, TileOpts, TileState};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{UI, UI_MED};

/// The one answer both renderers ask for a notice's icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeGlyph {
    /// Instruction files changed: the shield with a check.
    Instructions,
    /// A finished background Code Mode script: the filled bolt.
    Script,
    /// A generated image's report.
    Image,
    /// A generated video's report.
    Video,
    /// A notice that only tells: a restart, a background job's report, a plain line.
    Info,
}

fn media_label(s: &str) -> Option<NoticeGlyph> {
    if matches!(s, "Image generation" | "image") || s.starts_with("image · ") {
        Some(NoticeGlyph::Image)
    } else if matches!(s, "Video generation" | "video") || s.starts_with("video · ") {
        Some(NoticeGlyph::Video)
    } else {
        None
    }
}

impl NoticeGlyph {
    pub fn of(n: &Notice) -> Self {
        match &n.kind {
            NoticeKind::Instructions { .. } => Self::Instructions,
            NoticeKind::Job { script: Some(_), .. } => Self::Script,
            // The server tags a generated image's job `image_…` and a video's `video_…`, and
            // names their notices "Image generation" / "Video generation"
            // (`packages/core/src/tool/plugin/{image,video}-generate.ts`), falling back to
            // `"image"` / `"image · <id>"` and `"video"` / `"video · <id>"` on sparse
            // `<background-result>` or legacy `<image>`/`<video>` blocks
            // (`BackgroundResult::fallback_description`).
            NoticeKind::Job { id, description, script: None, .. } => {
                if id.starts_with("image_") {
                    Self::Image
                } else if id.starts_with("video_") {
                    Self::Video
                } else {
                    media_label(description).unwrap_or(Self::Info)
                }
            }
            NoticeKind::Event(_) => Self::Info,
            NoticeKind::Text(t) => media_label(t).unwrap_or(Self::Info),
            _ => Self::Info,
        }
    }

    /// The tile kind whose glyph both renderers draw.
    pub fn tile(self) -> TileKind {
        match self {
            Self::Instructions => TileKind::Rule,
            Self::Script => TileKind::Script,
            Self::Image => TileKind::Image,
            Self::Video => TileKind::Video,
            Self::Info => TileKind::Info,
        }
    }

    /// At the same `14 pt` and `1 pt` stroke whether a tile frames it or a grouped row does not.
    pub fn icon(self) -> &'static Icon {
        tiles::glyph_of(self.tile())
    }
}

fn instructions_updated() -> &'static str {
    opencode_i18n::t!("ui.sessionTimeline.notice.instructionsUpdated")
}

fn restart() -> &'static str {
    opencode_i18n::t!("ui.sessionTimeline.notice.restart")
}

fn failed_job(title: &str) -> (&'static str, String) {
    let failed = opencode_i18n::t!("ui.toolErrorCard.failed");
    let words = if title.is_empty() { failed.to_owned() } else { format!("{title}, {failed}") };
    (failed, words)
}

pub(super) fn outcome_ink(p: &Pal, outcome: Outcome) -> rune::Color {
    match outcome {
        Outcome::Error => p.danger,
        Outcome::Cancelled => p.cancelled,
        Outcome::Completed => p.v2.text_code_accent,
    }
}

enum HeadingStyle {
    Plain,
    FailedJob,
    Script(Outcome),
}

/// A single notice names its group with its icon and first line. The row owns the full text and output.
pub(crate) struct NoticeHeading {
    pub(crate) title: Box<str>,
    style: HeadingStyle,
    glyph: NoticeGlyph,
}

impl NoticeHeading {
    pub(crate) fn new(n: &Notice) -> Option<Self> {
        let (title, style) = match &n.kind {
            NoticeKind::Text(t) | NoticeKind::Event(t) => (first_line(t)?, HeadingStyle::Plain),
            NoticeKind::Instructions { .. } => (instructions_updated().into(), HeadingStyle::Plain),
            NoticeKind::Restart => (restart().into(), HeadingStyle::Plain),
            NoticeKind::Job { id, description, script: Some(outcome), .. } => {
                let mut title = script_notice::outcome_label(*outcome);
                let detail = description.trim();
                if detail != "Script" && detail != id && let Some(line) = first_line(detail) {
                    title.push_str(": ");
                    title.push_str(&line);
                }
                (title, HeadingStyle::Script(*outcome))
            }
            NoticeKind::Job { description, required, .. } => {
                let style = if *required { HeadingStyle::FailedJob } else { HeadingStyle::Plain };
                (first_line(description)?, style)
            }
            _ => return None,
        };
        Some(Self { title: title.into_boxed_str(), style, glyph: NoticeGlyph::of(n) })
    }

    pub(crate) fn text(&self) -> String {
        match self.style {
            HeadingStyle::FailedJob => failed_job(&self.title).1,
            _ => self.title.to_string(),
        }
    }

    pub(crate) fn words<S: TimelineHost>(&self, s: &S, p: &Pal) -> El {
        let mark = if s.timeline_tiles() {
            let opts = tile_opts(s);
            let state = match self.style {
                HeadingStyle::Plain => TileState::Done,
                HeadingStyle::FailedJob => TileState::Failed,
                HeadingStyle::Script(outcome) => tiles::present_script(p, outcome, opts.status).tile_state,
            };
            tiles::slot(p, opts, self.glyph.tile(), state)
        } else {
            let failed = matches!(self.style, HeadingStyle::FailedJob | HeadingStyle::Script(Outcome::Error));
            event_row::notice_mark(p, self.glyph.icon(), failed, &self.title)
        };
        let ink = match self.style {
            HeadingStyle::Script(outcome) => outcome_ink(p, outcome),
            HeadingStyle::FailedJob => p.text,
            HeadingStyle::Plain => p.muted,
        };
        let title = text(&*self.title).key("title").font(UI).color(ink).truncate_fade().shrink().min_w(0.0);
        let words = row().key("words").gap(tiles::TILE_GAP).center_y().shrink().min_w(0.0).child(mark.a11y_hidden()).child(title);
        if matches!(self.style, HeadingStyle::FailedJob) {
            let failed = opencode_i18n::t!("ui.toolErrorCard.failed");
            return words.child(text(failed).key("failed").font(UI).color(p.danger));
        }
        words
    }
}

fn first_line(text: &str) -> Option<String> {
    let line = text.trim_start().split(['\r', '\n']).next()?;
    let (title, _) = crate::tools::plain::one_line_prefix(line, 200);
    let visible = title.chars().any(|c| {
        !c.is_whitespace() && !c.is_control() && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}')
    });
    visible.then_some(title)
}

fn tile_opts(s: &impl TimelineHost) -> TileOpts {
    TileOpts::from_knobs(s.knobs(), 0, s.reduced_motion() || s.software_decorative_reduced())
}

#[inline]
pub(crate) fn tile<S: TimelineHost>(s: &S, p: &Pal, session: &str, n: &Notice, row_key: &str) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { tile_impl(s, p, session, n, row_key) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::diagram::DetailsSplitBridge::activity_rows_notice_tile(s, p, session, n, row_key) }
}

#[inline]
pub(super) fn tile_impl<S: TimelineHost>(s: &S, p: &Pal, session: &str, n: &Notice, row_key: &str) -> El {
    let opts = tile_opts(s);
    if let NoticeKind::Job { id, script: Some(outcome), body, .. } = &n.kind {
        return script_notice::tile(s, p, opts, session, row_key, n, id, *outcome, body.as_deref());
    }
    tile_plain(p, opts, n)
}

#[inline(never)]
fn tile_plain(p: &Pal, opts: TileOpts, n: &Notice) -> El {
    let kind = NoticeGlyph::of(n).tile();
    let notice_row = |st: TileState, left: El, right: Option<El>| {
        let slot_el = tiles::slot(p, opts, kind, st).a11y_hidden();
        tiles::row_line("notice-tile", slot_el, left, right).role("status")
    };
    match &n.kind {
        NoticeKind::Instructions { sources } => {
            let label = instructions_updated();
            let mut left = row()
                .key("left")
                .gap(6.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .child(text(label).key("label").font(UI).color(p.muted).truncate_fade().shrink().min_w(0.0));
            if !sources.is_empty() {
                left = left.child(text(sources.join(", ")).key("sources").font(UI).color(p.faint).truncate_fade().shrink().min_w(0.0));
            }
            notice_row(TileState::Done, left, None).label_static(label)
        }
        NoticeKind::Restart => {
            let label = restart();
            let left = text(label).key("label").font(UI).color(p.muted).truncate_fade().shrink().min_w(0.0);
            notice_row(TileState::Done, left, None).label_static(label)
        }
        NoticeKind::Job { description: t, script: None, required, .. } => {
            let left = text(t.as_str()).key("label").font(UI).color(if *required { p.text } else { p.muted }).truncate_fade().shrink().min_w(0.0);
            if *required {
                let (failed, said) = failed_job(t);
                notice_row(TileState::Failed, left, tiles::right_meta(p, Some(RightWord::Alert(failed, p.danger)), None, None)).label(said)
            } else {
                notice_row(TileState::Done, left, tiles::right_meta(p, None, None, None)).label(t.as_str())
            }
        }
        NoticeKind::Text(t) | NoticeKind::Event(t) => {
            let left = text(t.as_str()).key("label").font(UI).color(p.muted).truncate_fade().shrink().min_w(0.0);
            notice_row(TileState::Done, left, None).label(t.as_str())
        }
        _ => col(),
    }
}

#[inline]
pub(crate) fn classic<S: TimelineHost>(s: &S, p: &Pal, session: &str, n: &Notice, row_key: &str) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { classic_impl(s, p, session, n, row_key) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::diagram::DetailsSplitBridge::activity_rows_notice_classic(s, p, session, n, row_key) }
}

#[inline]
pub(super) fn classic_impl<S: TimelineHost>(s: &S, p: &Pal, session: &str, n: &Notice, row_key: &str) -> El {
    // Finished background Code Mode script (`timeline-next/row.tsx`, anomalyco/opencode#64741):
    // "Script finished" (or failed / cancelled) in its outcome's ink (`p.cancelled` maps to
    // `yellow-900` in light and `state-fg-warning` in dark, matching `outcomeNoticeColor`),
    // then the script's first line as the activity list names it. Official shows the job's
    // `cm_…` id there, which tells a reader nothing; the id stays out of the row.
    if let NoticeKind::Job { id, script: Some(outcome), body, .. } = &n.kind {
        return script_notice::classic(s, p, session, row_key, n, id, *outcome, body.as_deref());
    }
    classic_plain(p, n)
}

#[inline(never)]
fn classic_plain(p: &Pal, n: &Notice) -> El {
    let faint_med = |key: &'static str, words: &str| text(words).key(key).font(UI_MED).color(p.faint).truncate_fade().shrink().min_w(0.0);
    let faint = |key: &'static str, words: String| text(words).key(key).font(UI).color(p.faint).truncate_fade().shrink().min_w(0.0);
    // A notice that only tells leads with a faint bare mark, as the timeline's events do (t1582);
    // its words stay its name. The mark is the glyph its `22 pt` tile shows, tinted `p.danger`
    // with a trailing `Failed` label when the job failed, so grouping a notice into a tool group
    // never swaps its icon or hides an error (Hex annotation `1796927034837`).
    let glyph = NoticeGlyph::of(n).icon();
    let line = |failed: bool, said: &str, kids: Vec<El>| {
        // `min-h-4` (`timeline-next/row.tsx:1098`, `opencode#67760`): 16 pt line height with 0 overhang.
        row()
            .key("notice")
            .w_full()
            .gap(8.0)
            .center_y()
            .min_h(16.0)
            .transition(Transition::none())
            .role("status")
            .child(event_row::notice_mark(p, glyph, failed, said).a11y_hidden())
            .children(kids)
    };
    match &n.kind {
        NoticeKind::Instructions { sources } => {
            let label = instructions_updated();
            let mut kids = vec![faint_med("label", label)];
            if !sources.is_empty() {
                kids.push(faint("sources", sources.join(", ")));
            }
            line(false, label, kids).label_static(label)
        }
        NoticeKind::Restart => {
            let label = restart();
            line(false, label, vec![faint_med("label", label)]).label_static(label)
        }
        NoticeKind::Job { description: t, script: None, required: true, .. } => {
            let (failed, said) = failed_job(t);
            let kids = vec![
                text(t.as_str()).key("label").help(t.as_str()).font(UI_MED).color(p.text).truncate_fade().shrink().min_w(0.0),
                text(failed).key("failed").font(UI_MED).color(p.danger),
            ];
            line(true, &said, kids).label(said)
        }
        NoticeKind::Text(t) | NoticeKind::Event(t) | NoticeKind::Job { description: t, script: None, required: false, .. } => {
            line(false, t.as_str(), vec![faint_med("label", t.as_str()).help(t.as_str())]).label(t.as_str())
        }
        _ => col(),
    }
}
