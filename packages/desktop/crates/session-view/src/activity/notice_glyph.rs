//! What a notice's glyph says and how a non-divider notice row draws (`tile` and `classic`),
//! shared by the `22 pt` tile a standalone notice leads with and the bare mark a tool group's row
//! draws (`event_row::notice_mark`), so the same notice never changes icon or loses its failure
//! state when it groups (Hex annotation `1796927034837`).

use opencode_kit::model::{Notice, NoticeKind};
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

pub(crate) fn tile<S: TimelineHost>(s: &S, p: &Pal, session: &str, n: &Notice, row_key: &str) -> El {
    let opts = TileOpts::from_knobs(s.knobs(), 0, s.reduced_motion() || s.software_decorative_reduced());
    if let NoticeKind::Job { id, script: Some(outcome), body, .. } = &n.kind {
        return script_notice::tile(s, p, opts, session, row_key, n, id, *outcome, body.as_deref());
    }
    let kind = NoticeGlyph::of(n).tile();
    let notice_row = |st: TileState, left: El, right: Option<El>, said: String| {
        let slot_el = tiles::slot(p, opts, kind, st);
        tiles::row_line("notice-tile", slot_el, left, right).role("status").label(said)
    };
    match &n.kind {
        NoticeKind::Instructions { sources } => {
            let label = opencode_i18n::t!("ui.sessionTimeline.notice.instructionsUpdated");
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
            notice_row(TileState::Done, left, None, label.to_owned())
        }
        NoticeKind::Restart => {
            let label = opencode_i18n::t!("ui.sessionTimeline.notice.restart");
            let left = text(label).key("label").font(UI).color(p.muted).truncate_fade().shrink().min_w(0.0);
            notice_row(TileState::Done, left, None, label.to_owned())
        }
        NoticeKind::Job { description: t, script: None, required, .. } => {
            let (st, word, ink, said) = if *required {
                let failed = opencode_i18n::t!("ui.toolErrorCard.failed");
                (TileState::Failed, Some(RightWord::Alert(failed, p.danger)), p.text, format!("{t}, {failed}"))
            } else {
                (TileState::Done, None, p.muted, t.clone())
            };
            let left = text(t.clone()).key("label").font(UI).color(ink).truncate_fade().shrink().min_w(0.0);
            notice_row(st, left, tiles::right_meta(p, word, None, None), said)
        }
        NoticeKind::Text(t) => {
            let left = text(t.clone()).key("label").font(UI).color(p.muted).truncate_fade().shrink().min_w(0.0);
            notice_row(TileState::Done, left, None, t.clone())
        }
        _ => col(),
    }
}

pub(crate) fn classic<S: TimelineHost>(s: &S, p: &Pal, session: &str, n: &Notice, row_key: &str) -> El {
    // Finished background Code Mode script (`timeline-next/row.tsx`, anomalyco/opencode#64741):
    // "Script finished" (or failed / cancelled) in its outcome's ink (`p.cancelled` maps to
    // `yellow-900` in light and `state-fg-warning` in dark, matching `outcomeNoticeColor`),
    // then the script's first line as the activity list names it. Official shows the job's
    // `cm_…` id there, which tells a reader nothing; the id stays out of the row.
    if let NoticeKind::Job { id, script: Some(outcome), body, .. } = &n.kind {
        return script_notice::classic(s, p, session, row_key, n, id, *outcome, body.as_deref());
    }
    let faint_med = |key: &'static str, words: String| text(words).key(key).font(UI_MED).color(p.faint).truncate_fade().shrink().min_w(0.0);
    let faint = |key: &'static str, words: String| text(words).key(key).font(UI).color(p.faint).truncate_fade().shrink().min_w(0.0);
    // A notice that only tells leads with a faint bare mark, as the timeline's events do (t1582);
    // its words stay its name. The mark is the glyph its `22 pt` tile shows, tinted `p.danger`
    // with a trailing `Failed` label when the job failed, so grouping a notice into a tool group
    // never swaps its icon or hides an error (Hex annotation `1796927034837`).
    let glyph = NoticeGlyph::of(n).icon();
    let line = |failed: bool, said: String, kids: Vec<El>| {
        // `min-h-4` (`timeline-next/row.tsx:1098`, `opencode#67760`): 16 pt line height with 0 overhang.
        row()
            .key("notice")
            .w_full()
            .gap(8.0)
            .center_y()
            .min_h(16.0)
            .transition(Transition::none())
            .role("status")
            .label(said.clone())
            .child(event_row::notice_mark(p, glyph, failed, &said))
            .children(kids)
    };
    match &n.kind {
        NoticeKind::Instructions { sources } => {
            let label = opencode_i18n::t!("ui.sessionTimeline.notice.instructionsUpdated");
            let mut kids = vec![faint_med("label", label.into())];
            if !sources.is_empty() {
                kids.push(faint("sources", sources.join(", ")));
            }
            line(false, label.to_owned(), kids)
        }
        NoticeKind::Restart => {
            let label = opencode_i18n::t!("ui.sessionTimeline.notice.restart");
            line(false, label.to_owned(), vec![faint_med("label", label.into())])
        }
        NoticeKind::Job { description: t, script: None, required: true, .. } => {
            let failed = opencode_i18n::t!("ui.toolErrorCard.failed");
            let kids = vec![
                text(t.clone()).key("label").font(UI_MED).color(p.text).truncate_fade().shrink().min_w(0.0),
                text(failed).key("failed").font(UI_MED).color(p.danger),
            ];
            line(true, format!("{t}, {failed}"), kids)
        }
        NoticeKind::Text(t) | NoticeKind::Job { description: t, script: None, required: false, .. } => {
            line(false, t.clone(), vec![faint_med("label", t.clone())])
        }
        _ => col(),
    }
}
