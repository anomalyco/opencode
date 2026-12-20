//! Shared workbench sections, metadata and copy controls.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use rune::{Color, Direction, El, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::syntax::{Highlighter, SyntaxTheme};
use rune_theme_opencode::icons as ic;
use session_view::focus::FocusExt as _;

use super::AutomationsHost;
use super::fold::{self, Fold};

pub(super) const TITLE: TextStyle = TextStyle::new(15.0, 560.0).lh(20.0).tracking(-0.13);
pub(super) const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
pub(super) const BODY_MED: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
pub(super) const META: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0);
pub(super) const META_MED: TextStyle = TextStyle::new(12.0, 530.0).lh(20.0);
pub(super) const CODE: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0).mono();
pub(super) const SHELL_CODE: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04).mono();
pub(super) const TOKEN_CODE: TextStyle = TextStyle::new(11.5, 440.0).lh(16.0).mono();

pub(super) fn rule(p: &Pal) -> El {
    el().w_full().h(0.5).fill(p.border).a11y_hidden()
}

/// Single selectable text helper so `parts.rs` keeps its single allow-listed `.selectable(true)`.
pub(super) fn selectable_text(body: Rc<str>, style: TextStyle, color: Color, dir: Direction) -> El {
    text(body).font(style).color(color).w_full().wrap_anywhere().selectable(true).dir(dir)
}

pub(super) fn field(p: &Pal, label: &str, values: El) -> El {
    col().w_full().gap(1.0)
        .child(text(label).font(META).color(p.faint))
        .child(values.w_full().min_w(0.0))
}

/// Inline `send` token badge (`view.tsx:156`).
pub(super) fn inline_token(p: &Pal, token: &str) -> El {
    row()
        .px(4.0)
        .py(1.0)
        .radius(4.0)
        .fill(p.layer1)
        .border(0.5, p.border)
        .child(text(token.to_owned()).font(TOKEN_CODE).color(p.text))
}

fn wire_open_session<H: AutomationsHost + 'static>(el: El, server: ServerKey, session: String) -> El {
    el.on_press(move |s: &mut H, tx: &mut Tx| super::open_session(s, &server, &session, tx))
}

fn wire_copy_path<H: AutomationsHost + 'static>(el: El, path_copy: String, copy_key: String) -> El {
    el.on_press(move |s: &mut H, tx: &mut Tx| {
        tx.copy(path_copy.clone());
        s.mark_copied(copy_key.clone(), tx);
    })
}

#[inline(never)]
fn session_link_inner(p: &Pal, key: &str, server: ServerKey, id: &str, title: String, font: TextStyle, wire: fn(El, ServerKey, String) -> El) -> El {
    const BLEED: f32 = 4.0;
    let name = text(title.clone()).font(font).color(p.text);
    let base = row()
        .key(key.to_owned())
        .role("button")
        .label(title)
        .min_w(0.0)
        .shrink()
        .h(font.line_px())
        .gap(2.0)
        .center_y()
        .px(BLEED)
        .mx(-BLEED)
        .radius(4.0)
        .focus_inset(p)
        .hover_group()
        .hover(p.hover)
        .press(p.pressed);
    wire(base, server, id.to_owned())
        .child(name.truncate().dir(Direction::Auto))
        .child(icon(&ic::OUTLINE_ARROW_UP_RIGHT, 14.0).color(p.icon_muted).group_color(p.icon))
}

/// A session link (`view.tsx:118-127`): medium text with subtle arrow on hover.
#[inline]
pub(super) fn session_link<H: AutomationsHost + 'static>(p: &Pal, key: &str, server: ServerKey, id: &str, title: String, font: TextStyle) -> El {
    session_link_inner(p, key, server, id, title, font, wire_open_session::<H>)
}

#[inline(never)]
fn copy_path_button_inner(s: &dyn AutomationsHost, p: &Pal, id: &str, shown: String, full_path: String, wire: fn(El, String, String) -> El) -> El {
    let copy_key = format!("automation-copy-path:{id}");
    let done = s.copied(&copy_key);
    let tip = if done { t!("automations.copied") } else { t!("automations.copy") };
    let glyph = if done {
        icon(&ic::CHECK, 14.0).color(p.success)
    } else {
        icon(&ic::COPY, 14.0).color(p.icon_muted).group_opacity(0.0, 1.0)
    };
    let path_copy = full_path.clone();
    let base = row()
        .key("auto-detail-folder")
        .role("button")
        .label(full_path)
        .help(tip)
        .help_above()
        .help_open(done)
        .ml(-6.0)
        .px(6.0)
        .py(2.0)
        .gap(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .radius(5.0)
        .focus_inset(p)
        .hover_group()
        .hover(p.hover);
    wire(base, path_copy, copy_key)
        .child(text(shown).font(CODE).color(p.muted).group_color(p.text).dir(Direction::Ltr).truncate_head().shrink().min_w(0.0))
        .child(row().size(16.0, 16.0).center().child(glyph))
}

/// Clickable monospace directory path with hover copy glyph (`CopyPathButton`, `code-block.tsx:100-128`).
#[inline]
pub(super) fn copy_path_button<H: AutomationsHost + 'static>(s: &H, p: &Pal, id: &str, shown: String, full_path: String) -> El {
    copy_path_button_inner(s, p, id, shown, full_path, wire_copy_path::<H>)
}

pub(super) enum Body {
    Prompt,
    Script,
    Arguments,
    Command,
    Output,
}

pub(super) struct Section {
    pub slot: &'static str,
    pub glyph: &'static rune::Icon,
    pub title: &'static str,
    pub description: Option<El>,
    pub body: Rc<str>,
    pub kind: Body,
}

trait SectionRenderOps {
    fn wire_fold(&self, el: El, fold_key: String) -> El;
    fn wire_copy(&self, el: El, copy_key: String, body: Rc<str>) -> El;
}

const _: Option<&dyn SectionRenderOps> = None;

impl<H: AutomationsHost + 'static> SectionRenderOps for H {
    fn wire_fold(&self, el: El, fold_key: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            s.automations_mut().folds.step(&fold_key, fold::Event::Toggle);
        })
    }

    fn wire_copy(&self, el: El, copy_key: String, body: Rc<str>) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| {
            tx.copy(&*body);
            s.mark_copied(copy_key.clone(), tx);
        })
    }
}

impl Section {
    pub fn render<H: AutomationsHost + 'static>(self, s: &H, p: &Pal, id: &str) -> El {
        self.render_inner(s, p, id, s)
    }

    #[inline(never)]
    fn render_inner(self, s: &dyn AutomationsHost, p: &Pal, id: &str, ops: &dyn SectionRenderOps) -> El {
        let slot = self.slot;
        let body = self.body;
        let style = match self.kind {
            Body::Prompt => BODY,
            Body::Command => SHELL_CODE,
            _ => CODE,
        };
        let language = match self.kind {
            Body::Script => Some("javascript"),
            Body::Arguments => Some("json"),
            _ => None,
        };
        let clip_key = format!("{slot}-text");
        let width = rune::memo::layout_with(&clip_key, |r| r[2]).unwrap_or(520.0);
        let dir = if matches!(self.kind, Body::Prompt) { Direction::Auto } else { Direction::Ltr };
        let mut words = selectable_text(Rc::clone(&body), style, p.text, dir);
        let mut gutter = None;
        // Keep one selectable text run, with numbers outside the copied text. Bound syntax
        // work on the UI thread; large scripts still have full selection and copy.
        if let Some(lang) = language && body.len() <= 65_536 {
            let theme = p.syntax.syntax(SyntaxTheme::from_kit(&kit(p)), p.diff_add, p.diff_del);
            let spans = Highlighter::builtin().shared_spans(Some(lang), &body, &theme, 0);
            words = words.spans_shared(spans);
            gutter = Some(text(cached_line_numbers(&body, width)).font(CODE).align(rune::Align::End).color(p.faint).a11y_hidden());
        }
        let mut clip = row().w_full().dir(Direction::Ltr).items_start().gap(12.0)
            .children(gutter)
            .child(col().key(clip_key).grow(1.0).shrink().min_w(0.0).child(words));
        let mut toggle = None;
        if matches!(self.kind, Body::Prompt | Body::Output) && fold::lines(&body, style, width) > fold::OVER {
            let key = fold_key(id, slot);
            let open = s.automations().folds.get(&key) == Fold::Open;
            if !open {
                clip = clip.max_h(fold::SHOW as f32 * style.line_px()).clip_fade(0.0, 0.0, 0.0, fold::FADE);
            }
            toggle = Some(fold_toggle(p, key, open, ops));
        }

        col()
            .key(slot)
            .w_full()
            .px(18.0)
            .pt(16.0)
            .pb(22.0)
            .child(
                row().w_full().center_y().gap(8.0)
                    .child(icon(self.glyph, 16.0).color(p.icon_muted))
                    .child(text(self.title).font(BODY_MED).color(p.text).grow(1.0).shrink().truncate())
                    .child(copy_button(s, p, format!("automation-copy:{id}:{slot}"), body, ops)),
            )
            .children(self.description)
            .child(clip.mt(12.0))
            .children(toggle)
    }
}

const GUTTER_CACHE_CAP: usize = 8;

struct GutterCacheEntry {
    width_bits: u32,
    font_epoch: u64,
    hash_fx: u64,
    body: Rc<str>,
    numbers: Rc<str>,
}

thread_local! {
    static GUTTER_CACHE: RefCell<VecDeque<GutterCacheEntry>> = const { RefCell::new(VecDeque::new()) };
    static GUTTER_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn rest_clear_gutter_cache() {
    GUTTER_CACHE
        .try_with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else { return };
            cache.clear();
            cache.shrink_to_fit();
        })
        .ok();
}

fn hash_body(body: &str) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    body.hash(&mut h);
    h.finish()
}

fn find_gutter_entry(
    cache: &VecDeque<GutterCacheEntry>,
    body: &Rc<str>,
    hash_slot: &mut Option<u64>,
) -> Option<usize> {
    if let Some(idx) = cache.iter().position(|e| Rc::ptr_eq(&e.body, body)) {
        return Some(idx);
    }
    if !cache.iter().any(|e| e.body.len() == body.len()) {
        return None;
    }
    let hash_fx = *hash_slot.get_or_insert_with(|| hash_body(body));
    cache
        .iter()
        .position(|e| e.body.len() == body.len() && e.hash_fx == hash_fx && e.body == *body)
}

fn cached_line_numbers(body: &Rc<str>, width: f32) -> Rc<str> {
    GUTTER_REST_HOOK.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_clear_gutter_cache);
        }
    });
    let width_bits = width.to_bits();
    let font_epoch = rune::text::font_epoch();
    let mut hash_slot = None;
    let hit = GUTTER_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return None };
        let idx = find_gutter_entry(&cache, body, &mut hash_slot)?;
        let last = cache.len() - 1;
        if idx != last
            && let Some(entry) = cache.remove(idx)
        {
            cache.push_back(entry);
        }
        let entry = &mut cache[last];
        if !Rc::ptr_eq(&entry.body, body) {
            entry.body = Rc::clone(body);
        }
        (entry.width_bits == width_bits && entry.font_epoch == font_epoch)
            .then(|| Rc::clone(&entry.numbers))
    });
    if let Some(numbers) = hit {
        return numbers;
    }
    let numbers: Rc<str> = Rc::from(build_line_numbers(body, width));
    let hash_fx = hash_slot.unwrap_or_else(|| hash_body(body));
    GUTTER_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        let mut lookup_hash = Some(hash_fx);
        if let Some(idx) = find_gutter_entry(&cache, body, &mut lookup_hash) {
            cache.remove(idx);
        }
        if cache.len() >= GUTTER_CACHE_CAP {
            cache.pop_front();
        }
        cache.push_back(GutterCacheEntry {
            width_bits,
            font_epoch,
            hash_fx,
            body: Rc::clone(body),
            numbers: Rc::clone(&numbers),
        });
    });
    numbers
}

fn build_line_numbers(body: &str, width: f32) -> String {
    use std::fmt::Write;
    let mut numbers = String::new();
    for (i, line) in body.split('\n').enumerate() {
        writeln!(numbers, "{}", i + 1).ok();
        if line.len() as f32 * CODE.size > width {
            let (_, height) = rune::text::measure_with(line, &[], CODE, Some(width.max(1.0)), rune::text::RichLayoutOptions::new().wrap_anywhere());
            for _ in 1..(height / CODE.line_px()).round() as usize {
                numbers.push('\n');
            }
        }
    }
    numbers.pop();
    numbers
}

pub fn fold_key(id: &str, slot: &str) -> String {
    format!("{id}\0{slot}")
}

#[inline(never)]
fn fold_toggle(p: &Pal, fold_key: String, open: bool, ops: &dyn SectionRenderOps) -> El {
    let label = if open { t!("ui.message.showLess") } else { t!("ui.message.readMore") };
    let base = row()
        .key("fold-toggle")
        .role("button")
        .label(label)
        .expanded(open)
        .self_start()
        .h(24.0)
        .mt(4.0)
        .gap(2.0)
        .center_y()
        .radius(4.0)
        .focus_default(p)
        .hover_group_focus()
        .instant_changes();
    ops.wire_fold(base, fold_key)
        .child(text(label).font(BODY_MED).color(p.muted).group_color(p.text))
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted).icon_rotation(if open { std::f32::consts::PI } else { 0.0 }).motion(rune::Spring::NONE))
}

#[inline(never)]
fn copy_button(s: &dyn AutomationsHost, p: &Pal, copy_key: String, body: Rc<str>, ops: &dyn SectionRenderOps) -> El {
    let done = s.copied(&copy_key);
    let label = if done { t!("automations.copied") } else { t!("automations.copy") };
    let glyph = if done {
        icon(&ic::CHECK, 14.0).color(p.success)
    } else {
        icon(&ic::COPY, 14.0).color(p.icon_muted)
    };
    let base = row()
        .key("copy")
        .role("button")
        .label(label)
        .help(label)
        .help_above()
        .help_open(done)
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed);
    ops.wire_copy(base, copy_key, body).child(glyph)
}
