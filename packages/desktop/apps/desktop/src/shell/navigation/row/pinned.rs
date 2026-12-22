//! Show on row's details and inline hover actions on pinned rows, which side tabs' pinned area
//! draws in both sorts (`view/sidebar/pinned_area.rs`), so they match every other row.

use opencode_feature_settings::new_navigation::RowAction;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::{Color, El, col, el, row, text};

use super::super::row_actions::{
    ACTION_BTN, ActionRow, ArchiveAction, ROW_END_PAD, STATUS_OVERHANG, action_bar, actions_clear, visible_action_count,
};
use super::{AgeBucket, Design, LINE_GAP, Shown, slot_age_el, slot_age_width};
use crate::App;
use crate::view::sidebar::section_head::{self, FADE, fade};

const ROW_H: f32 = 28.0;
const SLOT_W: f32 = 20.0;
/// How far a 16 pt icon centred in the status slot sits from the slot's end.
const AGE_INSET: f32 = (SLOT_W - 16.0) * 0.5;
const DRAFT_W: f32 = 16.0;
const ROW_GAP: f32 = 8.0;
const ROW_PR: f32 = 4.0;
const ACTIONS_END: f32 = ROW_END_PAD - STATUS_OVERHANG;

/// Either a pinned row's displayed label or its active inline rename field.
pub(crate) enum PinTitle<'a> {
    Text(&'a str, Color),
    Edit(El),
}

/// Hover actions wired onto a vertical pinned row via the shared [`action_bar`].
pub(crate) struct PinActions<'a> {
    pub(crate) server: &'a ServerKey,
    pub(crate) id: &'a str,
    pub(crate) uid: &'a str,
    pub(crate) unread: bool,
    pub(crate) actions: &'a [RowAction],
    pub(crate) always_show: bool,
    pub(crate) hover_none: bool,
}

/// One pinned row's details: its design under no project or server heading, what its second line
/// shows, and the session facts needed by its Hide and Archive actions when enabled in Recent.
#[derive(Hash)]
pub(crate) struct PinDetails<'a> {
    pub(crate) design: Design,
    pub(crate) age: Option<AgeBucket>,
    pub(crate) project: &'a str,
    pub(crate) server: Option<String>,
    pub(crate) activity: i64,
    pub(crate) hideable: bool,
    pub(crate) archivable: bool,
}

fn fade_for_actions(e: El, always_show: bool, hover_actions: bool) -> El {
    if always_show {
        e.opacity(0.0)
    } else if hover_actions {
        e.group_opacity(1.0, 0.0)
    } else {
        e
    }
}

impl<'a> PinDetails<'a> {
    pub(crate) fn of(
        s: &App,
        server: &ServerKey,
        id: &str,
        project: Option<&'a str>,
        recent: bool,
        has_hide: bool,
        has_archive: bool,
    ) -> Self {
        let shown = Shown::of(&s.settings.new_navigation, crate::servers::registry::visible(s).len());
        let design = Design::of(shown, false, false);
        let wants_hide = recent && has_hide;
        let wants_archive = recent && has_archive;
        let facts = if design.shows_time() || wants_hide || wants_archive {
            crate::view::sidebar::sections::session_facts(s, server, id)
        } else {
            None
        };
        let activity = facts.map_or(0, |(activity, _)| activity);
        Self {
            design,
            age: design.shows_time().then(|| AgeBucket::of(s.now_minute_ms(), activity)),
            project: project.filter(|_| design.shows_project()).unwrap_or(""),
            server: design.shows_server().then(|| crate::servers::registry::label_of(s, server)),
            activity: if wants_hide { activity } else { 0 },
            hideable: wants_hide && facts.is_some_and(|(_, archived)| !archived),
            archivable: wants_archive && facts.is_some_and(|(_, archived)| !archived),
        }
    }

    /// Lays out a pinned row `item` (its tile already in): one 28 pt line, or two as the list's
    /// rows (`navigation/row.rs`), the tile and status hanging from the title's line and Show on
    /// row's details below it. Enabled `actions` pin over the trailing status column on hover or
    /// focus (or stay visible when `always_show`), fading trailing marks and the title's end out
    /// from under them without shifting layout.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lay_out(
        &self,
        p: &Pal,
        item: El,
        title: PinTitle<'_>,
        draft: Option<El>,
        mark: Option<El>,
        highlighted: bool,
        actions: Option<&PinActions<'_>>,
    ) -> El {
        let built = actions.filter(|a| !matches!(title, PinTitle::Edit(_)) && !a.actions.is_empty()).and_then(|a| {
            let target = ActionRow {
                server: a.server,
                id: a.id,
                uid: a.uid,
                activity: self.activity,
                pinned: true,
                unread: a.unread,
                hideable: self.hideable,
                unhide: false,
                archive: if self.archivable { ArchiveAction::Archive } else { ArchiveAction::None },
            };
            let count = visible_action_count(&target, a.actions);
            if count == 0 {
                return None;
            }
            Some((action_bar(p, &target, a.actions)?, count, a.always_show, a.hover_none))
        });
        let (bar_el, act_count, always_show, hover_none) =
            built.map_or((None, 0, false, false), |(bar, count, always, touch)| (Some(bar), count, always, touch));
        let hover_actions = act_count > 0 && !always_show;
        let meta = if highlighted { p.muted } else { p.faint };
        let age = self.age.map(AgeBucket::format);
        // Time alone on row: with nothing else at the end the age takes the status slot, ending
        // where a 16 pt icon centred in it would, as on Recent's rows.
        let slot_age = self.design.slot_age(age.as_deref(), mark.is_some() || draft.is_some());
        let age_w = slot_age.map_or(0.0, |a| slot_age_width(a).max(16.0) + AGE_INSET);
        // On touch (`hover_none`), inline actions stay visible; keep the status mark beside them
        // instead of hiding it, since inactive titles share `p.muted`.
        let keep_status = hover_none && act_count > 0 && (mark.is_some() || slot_age.is_some());
        let actions_in = if keep_status { (ACTIONS_END + actions_clear(act_count) - ROW_PR).max(0.0) } else { 0.0 };
        let trail = ROW_PR
            + if draft.is_some() { DRAFT_W + ROW_GAP } else { 0.0 }
            + if mark.is_some() { SLOT_W + ROW_GAP } else { 0.0 }
            + if slot_age.is_some() { age_w + ROW_GAP } else { 0.0 };
        let end_clear = if act_count > 0 && !keep_status { (ACTIONS_END + actions_clear(act_count) - trail).max(0.0) } else { 0.0 };
        let title_el = match title {
            PinTitle::Edit(field) => field,
            PinTitle::Text(label_text, ink) => {
                let font = section_head::row_font(p, highlighted);
                let make_label = || {
                    let t = text(label_text.to_owned()).font(font).color(ink);
                    let t = if !highlighted { t.group_color(p.text) } else { t };
                    t.grow(1.0).shrink().min_w(0.0).dir(rune::Direction::Auto)
                };
                if end_clear > 0.0 {
                    let layer = |key: &'static str, clear: f32| {
                        let lane = row().key(key).pin(Some(0.0), Some(0.0), Some(clear), Some(0.0)).center_y();
                        if clear > 0.0 {
                            lane.clip_fade_x_linear(0.0, FADE).child(make_label().truncate_fade_width(0.0).mr(-clear))
                        } else {
                            lane.child(fade(make_label(), font))
                        }
                    };
                    let space = el().key("space").grow(1.0).shrink().min_w(0.0).h(16.0);
                    if always_show {
                        space.child(layer("hovered", end_clear))
                    } else {
                        space
                            .child(layer("rest", 0.0).group_opacity(1.0, 0.0))
                            .child(layer("hovered", end_clear).a11y_hidden().group_opacity(0.0, 1.0))
                    }
                } else {
                    fade(make_label(), font)
                }
            }
        };
        let draft = draft.filter(|_| !keep_status).map(|d| fade_for_actions(d, always_show, hover_actions));
        let status_slot = |m: El, h: f32| {
            let slot = el().key("status").size(SLOT_W, h).center().child(m);
            if keep_status { slot.mr(actions_in) } else { fade_for_actions(slot, always_show, hover_actions) }
        };
        let age_slot = |a: &str| {
            let slot = slot_age_el(a, 16.0, meta).key("status");
            if keep_status { slot.mr(AGE_INSET + actions_in) } else { fade_for_actions(slot.mr(AGE_INSET), always_show, hover_actions) }
        };
        let inline = bar_el.map(|bar| {
            let pinned = bar.pin(None, Some((ROW_H - ACTION_BTN) * 0.5), Some(ACTIONS_END), None);
            if always_show { pinned } else { pinned.group_opacity(0.0, 1.0) }
        });
        match self.design.second_line(p, self.project, self.server.as_deref(), age.as_deref(), meta) {
            // Matches `TabNavItem` (`pinned-area.tsx:545-565`, `tab-nav.css:1-8`): 20×20 slot 4 pt from end.
            None => item
                .h(ROW_H)
                .center_y()
                .child(title_el)
                .children(draft)
                .children(mark.map(|m| status_slot(m, SLOT_W)))
                .children(slot_age.map(|a| age_slot(a)))
                .children(inline),
            Some(line2) => {
                let line1 = row()
                    .key("line1")
                    .w_full()
                    .h(16.0)
                    .gap(ROW_GAP)
                    .center_y()
                    .child(title_el)
                    .children(draft)
                    .children(mark.map(|m| status_slot(m, 16.0)));
                item.min_h(self.design.height())
                    .pt(6.0)
                    .pb(6.0)
                    .items_start()
                    .child(col().grow(1.0).shrink().min_w(0.0).gap(LINE_GAP).child(line1).child(line2))
                    .children(inline)
            }
        }
    }
}
