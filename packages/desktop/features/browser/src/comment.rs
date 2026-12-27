//! Floating element-comment spotlight + editor (`Comment on part of the page`) and whole-page
//! note editor (`Add page to session`), matching official `packages/gui-plugins/src/browser/`
//! (`panel.tsx:1525-1665`, `comment.ts`, `comment.css`, `overlay-machine.ts`).

mod input;

use std::cell::Cell;

use browser_pane::PickedElement;
use opencode_ui::compact_comment::{
    CompactAction, Field, FollowUp, compact_action_shell, compact_input_field, preview_bar,
};
use opencode_ui::palette::{Elevate as _, Pal, kit};
use rune::machine::{Attempt, Seq};
use rune::{
    Cursor, El, Spring, TextEdit, TextStyle, Transition, Tx, Waker, col, el,
    icon, row, text,
};
use rune_theme_opencode::icons as ic;

use super::host::BrowserSurfaceHost;

pub use input::{
    browser_overlay_accent, browser_overlay_active, close_browser_overlay, modifiers,
    open_browser_element_comment, open_browser_page_note, poll, reveal_browser_note_href,
};
use input::{
    close_browser_overlay_tx, on_action_press, on_backdrop_press, on_edit_draft, on_input_change,
    on_input_key, step_field,
};

const GAP: f32 = 8.0;
const ELEMENT_EDITOR_W: f32 = 320.0;
const PAGE_EDITOR_W: f32 = 400.0;
const FIELD: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const NOTE_FIELD: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const META: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).tracking(0.05);
const MONO: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).mono();

pub enum Overlay {
    Idle,
    Commenting {
        tab_id: u64,
        url: String,
        element: PickedElement,
        draft: TextEdit,
        field: Field,
        editor_h: Cell<f32>,
        editor_initial_h: Cell<f32>,
    },
    Noting {
        tab_id: u64,
        url: String,
        title: String,
        draft: TextEdit,
        field: Field,
    },
}

impl Default for Overlay {
    fn default() -> Self {
        Self::Idle
    }
}

#[derive(Default)]
pub struct BrowserOverlay {
    pub state: Overlay,
    pub(super) describe: super::comment_describe::PendingDescribe,
    seq: Seq,
    mention_fetch: opencode_kit::async_task::AsyncLatest<(Attempt, Option<Vec<String>>)>,
    /// Deadline armed under `BROWSER_COMMENT_MENTION_WAKE_KEY`; kept in a `Cell` so polls do not
    /// bump `Tracked<BrowserPane>` or re-arm identical deadlines.
    mention_wake: Cell<Option<f64>>,
    spare: TextEdit,
    pane_size: Cell<[f32; 2]>,
}

impl BrowserOverlay {
    pub fn set_waker(&mut self, waker: Waker) {
        self.mention_fetch.set_waker(waker);
    }

    pub fn set_pane_size(&self, w: f32, h: f32) {
        self.pane_size.set([w, h]);
    }

    pub fn active_for(&self, tab_id: u64) -> bool {
        match &self.state {
            Overlay::Idle => false,
            Overlay::Commenting { tab_id: id, .. } | Overlay::Noting { tab_id: id, .. } => *id == tab_id,
        }
    }

    pub fn commenting_for(&self, tab_id: u64) -> bool {
        matches!(&self.state, Overlay::Commenting { tab_id: id, .. } if *id == tab_id)
    }

    pub(super) fn commenting_backend_id(&self, tab_id: u64) -> Option<i64> {
        match &self.state {
            Overlay::Commenting { tab_id: id, element, .. } if *id == tab_id => Some(element.backend_node_id),
            _ => None,
        }
    }

    pub(super) fn apply_described(&mut self, tab_id: u64, obj: &serde_json::Map<String, serde_json::Value>) -> bool {
        let Overlay::Commenting { tab_id: id, element, editor_initial_h, .. } = &mut self.state else {
            return false;
        };
        if *id != tab_id {
            return false;
        }
        let got_rect = super::comment_describe::apply_object(element, obj);
        if got_rect {
            editor_initial_h.set(0.0);
        }
        got_rect
    }

    pub(super) fn apply_rect(&mut self, tab_id: u64, rect: [f32; 4]) -> bool {
        let Overlay::Commenting { tab_id: id, element, editor_initial_h, .. } = &mut self.state else {
            return false;
        };
        if *id != tab_id {
            return false;
        }
        element.rect = rect;
        editor_initial_h.set(0.0);
        true
    }

    /// Hashes all rendered overlay state so the browser pane redraws on CDP resolve, typing,
    /// `@file` mention updates, and held-Ctrl submit-button flips.
    pub fn hash_state(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash as _;
        fn hash_editor(h: &mut impl std::hash::Hasher, draft: &TextEdit, field: &Field) {
            let subs = rune::spell::system_substitution_prefs();
            (draft, field.alternate, field.mention.items(), field.mention.active(), subs.smart_period, subs.text_replacement).hash(h);
        }
        match &self.state {
            Overlay::Idle => 0u8.hash(h),
            Overlay::Commenting { tab_id, element, draft, field, editor_h, editor_initial_h, .. } => {
                (1u8, tab_id, &element.selector, &element.label, element.rect.map(f32::to_bits)).hash(h);
                (editor_h.get().to_bits(), editor_initial_h.get().to_bits()).hash(h);
                hash_editor(h, draft, field);
            }
            Overlay::Noting { tab_id, url, title, draft, field } => {
                (2u8, tab_id, url, title).hash(h);
                hash_editor(h, draft, field);
            }
        }
    }

    fn draft(&self) -> Option<&TextEdit> {
        match &self.state {
            Overlay::Idle => None,
            Overlay::Commenting { draft, .. } | Overlay::Noting { draft, .. } => Some(draft),
        }
    }

    fn draft_mut(&mut self) -> Option<&mut TextEdit> {
        match &mut self.state {
            Overlay::Idle => None,
            Overlay::Commenting { draft, .. } | Overlay::Noting { draft, .. } => Some(draft),
        }
    }

    fn field(&self) -> Option<&Field> {
        match &self.state {
            Overlay::Idle => None,
            Overlay::Commenting { field, .. } | Overlay::Noting { field, .. } => Some(field),
        }
    }
}

fn delivery_label(app: &dyn BrowserSurfaceHost) -> &'static str {
    // Matches official `host-apis.ts:690-693` (`UP-137` `#65264`): browser comments follow Enter's
    // delivery (`send` when idle, user's follow-up setting `steer` or `queue` when working).
    match (app.quote_session_busy(), app.quote_follow_up()) {
        (false, _) => opencode_i18n::t!("rune.browser.comment.send"),
        (true, FollowUp::Steer) => opencode_i18n::t!("rune.browser.comment.steer"),
        (true, FollowUp::Queue) => opencode_i18n::t!("rune.browser.comment.queue"),
    }
}

fn mod_enter_keys() -> [String; 2] {
    let mod_key = if cfg!(target_os = "macos") { "⌘".to_owned() } else { opencode_i18n::t!("common.key.ctrl").to_owned() };
    [mod_key, "⏎".to_owned()]
}

fn record_editor_layout(app: &mut dyn BrowserSurfaceHost, h: f32, tx: &mut Tx) {
    if let Overlay::Commenting { editor_h, editor_initial_h, .. } =
        &app.browser_untracked().overlay.state
    {
        let ch = h.ceil();
        let seed_initial = editor_initial_h.get() == 0.0 && ch > 0.0;
        if editor_h.get().to_bits() == ch.to_bits() && !seed_initial {
            tx.live_only();
            return;
        }
        editor_h.set(ch);
        if seed_initial {
            editor_initial_h.set(ch);
        }
    } else {
        tx.live_only();
    }
}

mod ops {
    use std::rc::Rc;

    use opencode_ui::compact_comment::{
        FieldAct, FieldEvent, Mention, compact_field_scroller, mention_rows,
    };
    use opencode_ui::palette::Pal;
    use rune::{El, Tx};

    use super::{
        BrowserSurfaceHost, close_browser_overlay_tx, on_action_press, on_edit_draft, on_input_change,
        on_input_key, overlay_backdrop, overlay_card, record_editor_layout, step_field,
    };

    pub(super) struct CardSpec<'a> {
        pub p: &'a Pal,
        pub key: &'static str,
        pub scroll_key: &'static str,
        pub width: f32,
        pub max_h: f32,
        pub radius: f32,
        pub elevation: [rune::Shadow; 4],
        pub shell: El,
    }

    pub(super) trait CommentOps: 'static {
        fn wire_input(&self, input: El) -> El;
        fn field_scroller(&self, p: &Pal, key: &'static str, min_h: f32, stable_gutter: bool, field: El) -> El;
        fn mentions(&self, p: &Pal, mention: &Mention) -> Option<El>;
        fn wire_action(&self, el: El) -> El;
        fn wire_editor_layout(&self, card: El) -> El;
        fn cancel_btn(&self, k: &rune_kit::Kit, label: &str) -> El;
        fn submit_btn(&self, k: &rune_kit::Kit, label: &str, disabled: bool) -> El;
        fn card(&self, spec: CardSpec<'_>) -> El;
        fn backdrop(&self, key: &'static str, spotlight: Option<El>, card: El) -> El;
    }

    const _: Option<&dyn CommentOps> = None;

    impl<H: BrowserSurfaceHost + 'static> CommentOps for H {
        fn wire_input(&self, input: El) -> El {
            input
                .on_edit(|app: &mut H| on_edit_draft(app))
                .on_input_change(|app: &mut H, tx: &mut Tx| on_input_change(app, tx))
                .on_input_key(|app: &mut H, ev, tx| on_input_key(app, ev, tx))
        }
        fn field_scroller(&self, p: &Pal, key: &'static str, min_h: f32, stable_gutter: bool, field: El) -> El {
            compact_field_scroller::<H>(p, key, min_h, stable_gutter, field)
        }
        fn mentions(&self, p: &Pal, mention: &Mention) -> Option<El> {
            let act: FieldAct<H> = Rc::new(|app: &mut H, ev: FieldEvent, tx: &mut Tx| {
                step_field(app, ev, tx);
            });
            mention_rows::<H>(p, mention, act)
        }
        fn wire_action(&self, el: El) -> El {
            el.on_press(|app: &mut H, tx: &mut Tx| on_action_press(app, tx))
        }
        fn wire_editor_layout(&self, card: El) -> El {
            card.on_layout_tx(|app: &mut H, [_, _, _, h], tx| record_editor_layout(app, h, tx))
        }
        #[allow(deprecated)]
        fn cancel_btn(&self, k: &rune_kit::Kit, label: &str) -> El {
            opencode_ui::widgets::button(label, rune_kit::ButtonVariant::Ghost)
                .size(rune_kit::ButtonSize::Small)
                .on_press(|app: &mut H, tx: &mut Tx| close_browser_overlay_tx(app, tx))
                .build(k)
        }
        #[allow(deprecated)]
        fn submit_btn(&self, k: &rune_kit::Kit, label: &str, disabled: bool) -> El {
            opencode_ui::widgets::button(label, rune_kit::ButtonVariant::Contrast)
                .size(rune_kit::ButtonSize::Small)
                .disabled(disabled)
                .on_press(|app: &mut H, tx: &mut Tx| on_action_press(app, tx))
                .build(k)
        }
        fn card(&self, spec: CardSpec<'_>) -> El {
            overlay_card::<H>(spec.p, spec.key, spec.scroll_key, spec.width, spec.max_h, spec.radius, spec.elevation, spec.shell)
        }
        fn backdrop(&self, key: &'static str, spotlight: Option<El>, card: El) -> El {
            overlay_backdrop::<H>(key, spotlight, card)
        }
    }
}

/// Renders the dimmed spotlight and/or floating comment/note editor over `browser-page-stack`.
#[inline]
pub fn view<H: BrowserSurfaceHost + 'static>(s: &H, p: &Pal, tab_id: u64) -> Option<El> {
    view_inner(s, s, p, tab_id)
}

#[inline(never)]
fn view_inner(s: &dyn BrowserSurfaceHost, ops: &dyn ops::CommentOps, p: &Pal, tab_id: u64) -> Option<El> {
    let ov = &s.browser().overlay;
    if !ov.active_for(tab_id) {
        return None;
    }
    let [pane_w, pane_h] = ov.pane_size.get();
    let pane_w = if pane_w > 0.0 { pane_w } else { 640.0 };
    let pane_h = if pane_h > 0.0 { pane_h } else { 480.0 };
    let zoom = s.zoom().max(0.01);

    match &ov.state {
        Overlay::Idle => None,
        Overlay::Commenting { element, draft, field, editor_h, editor_initial_h, .. } => {
            let [rx, ry, rw, rh] = element.rect.map(|v| v / zoom);
            let sx = rx.clamp(0.0, pane_w);
            let sy = ry.clamp(0.0, pane_h);
            let sw = rw.max(0.0).min((pane_w - sx).max(0.0));
            let sh = rh.max(0.0).min((pane_h - sy).max(0.0));

            let dim = p.scrim.alpha(p.scrim.a * 0.5);
            let spotlight_layer = if sw > 0.0 && sh > 0.0 {
                el().key("browser-comment-spotlight-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(el().absolute(0.0, 0.0).w(pane_w).h(sy).fill(dim))
                    .child(el().absolute(0.0, sy + sh).w(pane_w).h((pane_h - (sy + sh)).max(0.0)).fill(dim))
                    .child(el().absolute(0.0, sy).w(sx).h(sh).fill(dim))
                    .child(el().absolute(sx + sw, sy).w((pane_w - (sx + sw)).max(0.0)).h(sh).fill(dim))
                    .child(
                        el().key("browser-comment-spotlight")
                            .absolute(sx, sy)
                            .size(sw, sh)
                            .radius(2.0)
                            .border(1.0, p.v2.border_focus),
                    )
            } else {
                el().key("browser-comment-spotlight-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .fill(dim)
            };

            let width = (pane_w - GAP * 2.0).clamp(160.0, ELEMENT_EDITOR_W);
            let surface_h = (pane_h - GAP * 2.0).max(80.0);
            let init_h = {
                let h = editor_initial_h.get();
                if h > 0.0 { h.min(surface_h) } else { 80.0_f32.min(surface_h) }
            };
            let left = sx.clamp(GAP, (pane_w - width - GAP).max(GAP));
            let below = (sy + sh + GAP).max(GAP);
            let above = sy - GAP - init_h;
            let opening_top = if below + init_h <= pane_h - GAP {
                below
            } else if above >= GAP {
                above
            } else {
                (pane_h - init_h - GAP).max(GAP)
            };
            let bottom = (opening_top + init_h).min(pane_h - GAP);
            let max_h = (bottom - GAP).max(80.0);
            let cur_h = {
                let h = editor_h.get();
                if h > 0.0 { h.min(max_h) } else { init_h.min(max_h) }
            };
            let top = (bottom - cur_h).max(GAP);

            let selector = if element.selector.is_empty() {
                element.label.clone()
            } else {
                element.selector.clone()
            };
            let preview = preview_bar(
                p,
                "browser-comment-preview",
                text(selector.clone())
                    .font(MONO).color(p.muted).wrap_anywhere().max_lines(2)
                    .dir(rune::Direction::Ltr).pl(10.0).grow(1.0).shrink().min_w(0.0)
                    .help(selector).help_above(),
            );
            let input_field = ops.wire_input(compact_input_field(
                draft, FIELD, "browser-comment-field", opencode_i18n::t!("rune.browser.comment.label"),
                opencode_i18n::t!("plugin.browser.comment.placeholder"), 20.0, s.spellcheck(), p,
            ));
            let input = ops.field_scroller(p, "browser-comment-field-scroll", 20.0, true, input_field);
            let field_col = col().grow(1.0).shrink().min_w(0.0).gap(8.0).child(input).children(ops.mentions(p, &field.mention));

            let empty = draft.text.trim().is_empty();
            let primary_label = if empty { opencode_i18n::t!("rune.browser.comment.attach") } else { opencode_i18n::t!("rune.browser.comment.submit") };
            let (action_el, enabled) = compact_action_shell(p, CompactAction {
                key: "browser-comment-submit", empty, alternate: field.alternate, sending: false,
                available: s.can_send_comment(), primary_label, alt_label: delivery_label(s), alt_keys: mod_enter_keys(),
            });
            let action = if enabled { ops.wire_action(action_el) } else { action_el };

            let input_row = row().w_full().gap(12.0).items_end().min_h(20.0).child(field_col).child(action);
            let shell = col().w_full().padding(12.0).gap(10.0).child(preview).child(input_row);
            let card = ops.wire_editor_layout(
                ops.card(ops::CardSpec {
                    p, key: "browser-comment-editor", scroll_key: "browser-comment-scroll",
                    width, max_h, radius: 8.0, elevation: p.floating, shell,
                })
                .absolute(left, top)
                .unmirrored(),
            );
            Some(ops.backdrop("browser-comment-backdrop", Some(spotlight_layer), card))
        }
        Overlay::Noting { url, title, draft, field, .. } => {
            let width = (pane_w - GAP * 2.0).clamp(180.0, PAGE_EDITOR_W);
            let max_h = (pane_h - GAP * 2.0).max(120.0);
            let host = url.split("://").nth(1).and_then(|rest| rest.split(['/', '?', '#']).next()).unwrap_or("");
            let heading = if !title.is_empty() { title.clone() } else if !host.is_empty() { host.to_owned() } else { url.clone() };
            let footer_meta = row()
                .key("browser-note-header").grow(1.0).shrink().min_w(0.0).gap(4.0).center_y().dir(rune::Direction::Ltr)
                .child(icon(&ic::GLOBE, 14.0).color(p.icon_faint))
                .child(text(heading).font(META).color(p.faint).truncate().grow(1.0).shrink().min_w(0.0));

            let input_field = ops.wire_input(compact_input_field(
                draft, NOTE_FIELD, "browser-note-field", opencode_i18n::t!("plugin.browser.page.add"),
                opencode_i18n::t!("rune.browser.page.placeholder"), 64.0, s.spellcheck(), p,
            ));
            let input = ops.field_scroller(p, "browser-note-field-scroll", 64.0, false, input_field);
            let field_col = col().w_full().gap(8.0).child(input).children(ops.mentions(p, &field.mention));

            let k = &kit(p);
            let empty = draft.text.trim().is_empty();
            let alternate = field.alternate;
            let primary_label = opencode_i18n::t!("ui.lineComment.submit");
            let alt_label = delivery_label(s);
            let submit_label = if alternate { alt_label } else { primary_label };
            let submit_disabled = empty || (alternate && !s.can_send_comment());
            let cancel_btn = ops.cancel_btn(k, opencode_i18n::t!("ui.lineComment.cancel"))
                .key("browser-note-cancel");
            let submit_btn = ops.submit_btn(k, submit_label, submit_disabled)
                .key("browser-note-submit")
                .help(primary_label)
                .help_keys(["⏎".to_owned()])
                .help_row(alt_label)
                .help_keys(mod_enter_keys())
                .help_above();
            let footer = row()
                .w_full().gap(4.0).center_y()
                .child(footer_meta)
                .child(row().gap(8.0).center_y().child(cancel_btn).child(submit_btn));

            let shell = col().w_full().padding(12.0).gap(12.0).child(field_col).child(footer);
            let card = ops.card(ops::CardSpec {
                p, key: "browser-note-editor", scroll_key: "browser-note-scroll",
                width, max_h, radius: 6.0, elevation: p.raised, shell,
            })
                .pin(None, Some(GAP), Some(GAP), None)
                .cursor(Cursor::Default);
            Some(ops.backdrop("browser-note-backdrop", None, card))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn overlay_card<H: 'static>(
    p: &Pal, key: &'static str, scroll_key: &'static str, width: f32, max_h: f32,
    radius: f32, elevation: [rune::Shadow; 4], shell: El,
) -> El {
    let body = opencode_ui::scroller::scroller(scroll_key)
        .bar(opencode_ui::scroller::Bar::MenuScroll)
        .build::<H>(p, col().w_full().max_h(max_h), shell);
    col()
        .key(key).paint_contained_self().w(width).radius(radius).fill(p.layer1)
        .elevate(elevation).clip_soft(0.0).transition(Transition::none()).motion(Spring::NONE)
        .preserve_focus_on_press(true).on_background_press(|_: &mut H| {}).child(body)
}

fn overlay_backdrop<H: BrowserSurfaceHost + 'static>(key: &'static str, spotlight: Option<El>, card: El) -> El {
    el().key(key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .on_layout_tx(|app: &mut H, [_, _, w, h], tx| {
            let ov = &app.browser_untracked().overlay;
            let prev = ov.pane_size.get();
            if prev[0].to_bits() == w.to_bits() && prev[1].to_bits() == h.to_bits() {
                tx.live_only();
            } else {
                ov.set_pane_size(w, h);
            }
        })
        .on_press(|app: &mut H, tx: &mut Tx| on_backdrop_press(app, tx))
        .children(spotlight)
        .child(card)
}
