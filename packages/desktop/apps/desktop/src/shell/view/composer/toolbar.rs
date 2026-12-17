//! Memoized composer toolbar rows (`composer-toolbar-items` and `composer-toolbar-trailing`) and
//! narrow fold layout.
//!
//! Cached in their own `rune::region_with` regions so plain typing (characters 2..N, backspace,
//! cursor moves, multiline auto-grow) hits cache and reuses the flattened toolbar slices without
//! re-cloning model selections, re-measuring labels via `narrow::text_w`, or rebuilding pickers.

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use opencode_i18n::t;

use crate::session::composer::compact;
use super::super::narrow::{self, Agent};
use super::super::*;
use super::picker_trigger;

/// Pre-resolved toolbar model/agent metadata shared across `trailing()`, `items()`,
/// `fold_for_mic()`, and `items_inner()` within one composer build so `s.selection()`,
/// `SharedModels::find_key`, and `narrow::text_w` shaping run once instead of twice.
struct ToolbarModelMeta {
    selected: crate::pickers::Selection,
    compact: Option<compact::Offer>,
    presets: bool,
    show_agent: bool,
    has_effort: bool,
    badge_stamp: Option<(bool, Option<u64>)>,
    measured: OnceCell<ToolbarMeasured>,
}

struct ToolbarMeasured {
    default_effort: bool,
    agent: Option<String>,
    model_name: String,
    provider: Option<String>,
    model_w: [f32; 2],
    badge: Option<(String, bool)>,
    agent_w: Option<f32>,
    badge_w: f32,
    effort_w: Option<f32>,
}

struct PendingToolbarMeta {
    app: usize,
    scope: Cow<'static, str>,
    meta: Rc<ToolbarModelMeta>,
}

thread_local! {
    /// One-shot handoff from `trailing()` to `items()` inside the same synchronous
    /// `session_view::composer::view` build (same `&App`, same `scope`, same `ReadScope`).
    static PENDING_META: RefCell<Option<PendingToolbarMeta>> = const { RefCell::new(None) };
}

/// Caches whether `catalog.models` contains any duplicate `provider:id` keys (including colon
/// collisions like `("a:b", "c")` vs `("a", "b:c")`) per `(Tracked::id, Tracked::version)` so
/// `has_effort` uses O(log N) exact-pair lookup when keys are unique and preserves exact
/// first-match linear scan semantics whenever duplicate keys exist.
fn catalog_has_duplicate_keys(s: &App, models: &[opencode_kit::model::Model]) -> bool {
    const CAP: usize = 4;
    thread_local! {
        static CACHE: RefCell<std::collections::VecDeque<(u64, u64, bool)>> =
            const { RefCell::new(std::collections::VecDeque::new()) };
    }
    let cid = rune::Tracked::id(&s.composer_ext.pickers.catalog);
    let ver = rune::Tracked::version(&s.composer_ext.pickers.catalog);
    CACHE.with_borrow_mut(|entries| {
        if let Some((_, _, has_dups)) = entries.iter().find(|(id, v, _)| *id == cid && *v == ver) {
            return *has_dups;
        }
        let mut seen = rustc_hash::FxHashSet::with_capacity_and_hasher(models.len(), Default::default());
        let has_dups = models.iter().any(|m| !seen.insert(m.key.as_ref()));
        if let Some(pos) = entries.iter().position(|(id, _, _)| *id == cid) {
            entries[pos] = (cid, ver, has_dups);
        } else {
            if entries.len() >= CAP {
                entries.pop_front();
            }
            entries.push_back((cid, ver, has_dups));
        }
        has_dups
    })
}

impl ToolbarModelMeta {
    fn resolve(s: &App) -> Self {
        let selected = s.selection();
        let presets = s.picker_model_presets();
        let show_agent = s.picker_show_agent();
        let (has_effort, badge_stamp) = if presets {
            (false, None)
        } else {
            let catalog = &*s.composer_ext.pickers.catalog;
            let provider = selected.model.provider.as_str();
            let model_id = selected.model.id.as_str();
            let has_dups = catalog_has_duplicate_keys(s, &catalog.models);
            super::super::header::plugins::with_colon_key(provider, model_id, |key| {
                let by_key = catalog.models.find_key(key);
                let exact_model = if has_dups {
                    catalog.models.iter().find(|m| m.id() == model_id && m.provider() == provider)
                } else {
                    by_key.filter(|m| m.id() == model_id && m.provider() == provider)
                };
                let has_effort = exact_model.is_some_and(|m| !m.variants.is_empty());
                let badge_stamp = (!model_id.is_empty())
                    .then(|| {
                        let model = by_key?;
                        let left = (!model.free())
                            .then(|| s.model_budget_left(key).map(f64::to_bits))
                            .flatten();
                        Some((model.free(), left))
                    })
                    .flatten();
                (has_effort, badge_stamp)
            })
        };
        Self {
            compact: compact::offer(s, &selected.model),
            selected,
            presets,
            show_agent,
            has_effort,
            badge_stamp,
            measured: OnceCell::new(),
        }
    }

    /// Lazily resolves label strings and pre-measured widths once per toolbar build while keeping
    /// both `"composer-toolbar-trailing"` and `"composer-toolbar-items"` subscribed to `catalog`
    /// and `diag.knobs`.
    fn measured(&self, s: &App) -> &ToolbarMeasured {
        let _ = (&*s.composer_ext.pickers.catalog, &*s.diag.knobs);
        self.measured.get_or_init(|| {
            let model = &self.selected.model;
            let default_effort = model.variant.is_empty() || model.variant == "default";
            let effort_w = self.has_effort.then(|| {
                let effort: Cow<'static, str> = if model::is_default_effort(&model.variant) {
                    Cow::Borrowed(t!("common.default"))
                } else {
                    Cow::Owned(model::effort_label(&model.variant))
                };
                narrow::text_w(effort.as_ref(), UI)
            });
            let agent = self.show_agent.then(|| model::capitalize(&self.selected.agent));
            let model_name = s.composer_ext.pickers.model_name(model);
            let provider = s.composer_ext.pickers.provider_label(model);
            let model_w = if self.presets {
                session_view::pickers::presets::view::trigger_label_w(s, |w| narrow::text_w(w, UI))
            } else {
                session_view::pickers::view::model_label_w(
                    &s.diag.knobs,
                    model,
                    provider.as_deref(),
                    &model_name,
                    |w| narrow::text_w(w, UI),
                )
            };
            let badge = resolve_badge(s, model, self.badge_stamp);
            let agent_w = agent.as_deref().map(|name| narrow::text_w(name, UI));
            let badge_w = badge.as_ref().map_or(0.0, |(b, _)| {
                4.0 + 8.0 + narrow::text_w(b, session_view::pickers::view::TRIGGER_BADGE)
            });
            ToolbarMeasured {
                default_effort,
                agent,
                model_name,
                provider,
                model_w,
                badge,
                agent_w,
                badge_w,
                effort_w,
            }
        })
    }
}

/// The leading items and spacer (`room`) before the trailing cluster in the bar under the editor,
/// cached inside its own `region_with`.
pub(super) fn items(s: &App, p: &Pal, scope: &str, queues: bool) -> Vec<El> {
    let editing_ready = s.queue_editing().is_some() && session_view::composer::ready(s);
    let app_ptr = std::ptr::from_ref(s) as usize;
    let meta = PENDING_META
        .with_borrow_mut(|slot| {
            slot.take()
                .filter(|p| p.app == app_ptr && p.scope.as_ref() == scope)
                .map(|p| p.meta)
        })
        .unwrap_or_else(|| Rc::new(ToolbarModelMeta::resolve(s)));
    let has_queue = queues
        && !editing_ready
        && matches!(
            rune::Tracked::untracked(&s.route),
            Route::Session { id, .. } if !crate::queue::rows(s, id).is_empty()
        );
    let key = super::super::header::scoped(scope, "composer-toolbar-items");
    let inputs = (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        session_view::style::dock_w().to_bits(),
        session_view::scroller::device_scale().to_bits(),
        (session_view::style::hover_none(), session_view::style::touch_controls()),
        (s.narrow(), s.layout.narrow.sm()),
        crate::keymap::overrides::version(),
        crate::speech::listening(s),
        (queues, editing_ready, has_queue, meta.has_effort, meta.compact.is_some()),
        (
            &meta.selected.model,
            &meta.selected.agent,
            meta.show_agent,
            meta.presets,
            meta.badge_stamp,
        ),
    );
    vec![rune::region_with(key.clone(), inputs, || {
        row()
            .key(key)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(28.0)
            .gap(2.0)
            .center_y()
            .children(items_inner(s, p, scope, queues, editing_ready, has_queue, &meta))
    })]
}

/// Trailing toolbar controls placed immediately before `submit-slot` (`exit-shell` and the
/// dictation mic), cached in their own `region_with` and grouped inside `toolbar-trailing` so
/// wide-to-dock launches glide them together with `submit-slot` along the shrinking right edge.
pub(super) fn trailing(s: &App, p: &Pal, scope: &str) -> Vec<El> {
    let meta = Rc::new(ToolbarModelMeta::resolve(s));
    let scope_key = if scope.is_empty() { Cow::Borrowed("") } else { Cow::Owned(scope.to_owned()) };
    PENDING_META.with_borrow_mut(|slot| {
        *slot = Some(PendingToolbarMeta {
            app: std::ptr::from_ref(s) as usize,
            scope: scope_key,
            meta: Rc::clone(&meta),
        });
    });
    let key = super::super::header::scoped(scope, "composer-toolbar-trailing");
    let inputs = (
        meta.compact,
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        session_view::style::dock_w().to_bits(),
        session_view::scroller::device_scale().to_bits(),
        (session_view::style::hover_none(), session_view::style::touch_controls()),
        (s.narrow(), s.layout.narrow.sm()),
        crate::keymap::overrides::version(),
        crate::speech::listening(s),
        (
            &meta.selected.model,
            &meta.selected.agent,
            meta.show_agent,
            meta.has_effort,
            meta.presets,
            meta.badge_stamp,
        ),
    );
    vec![rune::region_with(key.clone(), inputs, || {
        row()
            .key(key)
            .h(28.0)
            .center_y()
            .shrink()
            .children(trailing_inner(s, p, scope, &meta))
    })]
}

fn resolve_badge(
    s: &App,
    model: &opencode_kit::model::ModelRef,
    badge_stamp: Option<(bool, Option<u64>)>,
) -> Option<(String, bool)> {
    match badge_stamp {
        Some((true, _)) => Some((t!("model.tag.free").into(), false)),
        Some((false, Some(_))) => super::super::header::plugins::with_colon_key(&model.provider, &model.id, |key| {
            session_view::pickers::view::model_trigger_badge(s, key)
        }),
        _ => None,
    }
}

/// Builds the leading toolbar items and `room` spacer. In a narrow window its pickers fold, a step
/// at a time (`narrow::Toolbar`), so Send never clips (p263).
fn items_inner(
    s: &App,
    p: &Pal,
    scope: &str,
    queues: bool,
    editing_ready: bool,
    has_queue: bool,
    meta: &ToolbarModelMeta,
) -> Vec<El> {
    let m = meta.measured(s);
    let model = &meta.selected.model;
    let has_mic = crate::dictation::toolbar(s, p).is_some();
    let dictating = crate::dictation::is_active(s);
    let shell_w = shell_exit_w(s);
    let fold_with = |effort_w: Option<f32>| {
        folds(scope, shell_w, m.agent_w, m.model_w, m.badge_w, effort_w, has_mic, dictating, meta.compact.is_some())
    };
    let fold = fold_with(m.effort_w.filter(|_| !m.default_effort));
    let effort_shows =
        meta.has_effort && fold.effort && (!m.default_effort || fold_with(m.effort_w) == fold);
    let agent = m.agent.as_deref().and_then(|name| match fold.agent {
        Agent::Name => Some(picker_trigger(s, p, Kind::Agent, name, p.muted, fold.chevrons)),
        Agent::Icon => Some(agent_icon(s, p, name)),
        Agent::Gone => None,
    });
    let hidden = |el: El| crate::add_menu::shell_hidden(s, el);
    let mut out = vec![crate::add_menu::trigger(s, p)];
    out.extend(agent.map(hidden));
    if meta.presets {
        out.push(hidden(session_view::pickers::presets::view::trigger(s, p, fold.chevrons).shrink().min_w(0.0)));
    } else {
        out.push(hidden(
            session_view::pickers::view::model_trigger(
                s,
                p,
                model,
                m.provider.as_deref(),
                &m.model_name,
                m.badge.as_ref().map(|(l, d)| (l.as_str(), *d)),
                fold.chevrons,
            )
            .shrink()
            .min_w(0.0),
        ));
        if effort_shows {
            out.push(hidden(session_view::pickers::view::effort_trigger(s, p, &model.variant, fold.chevrons)));
        }
        if let Some(sp) = session_view::pickers::view::speed_trigger(s, p, fold.chevrons) {
            out.push(hidden(sp));
        }
    }
    let actions = (!s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell())
        .then(|| {
            // An open queued prompt's other delivery steers it, whether or not a turn runs
            // (`editor.tsx:1430-1440`).
            let editing = editing_ready;
            let steer = editing || s.settings.follow_up == crate::settings::FollowUp::Queue;
            (queues || editing)
                .then(|| crate::queue::alternate_hint_for_room::<App>(p, "room", s.layout.narrow.sm(), steer, has_queue))
                .flatten()
        })
        .flatten();
    out.push(spacer().key("room").h(28.0).min_w(0.0).justify_end().center_y().children(actions));
    out
}

// The mic and Submit share one trailing cluster, outside the toolbar's 2 pt gaps.
const MIC_GAP: f32 = 6.0;

fn trailing_inner(s: &App, p: &Pal, scope: &str, meta: &ToolbarModelMeta) -> Vec<El> {
    let shell = s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell();
    let mic = crate::dictation::toolbar(s, p);
    let dictating = crate::dictation::is_active(s);
    let mut out = Vec::new();
    // Shell mode keeps Exit 12 pt before Send (`me-3`: 10 pt + 2 pt toolbar gap), unless a
    // dictation also runs beside it (`editor.tsx:491-528`).
    if shell {
        out.push(crate::add_menu::exit_shell_button(p, s.layout.narrow.sm()).mr(12.0));
    }
    if let Some(m) = mic {
        let show_mic = dictating || (!shell && fold_for_mic(s, scope, dictating, meta).mic);
        if show_mic {
            out.push(m.mr(MIC_GAP));
        }
    }
    if let Some(offer) = meta.compact {
        out.push(compact_button(p, offer, 28.0).mr(MIC_GAP));
    }
    out
}

pub(super) fn compact_button(p: &Pal, offer: compact::Offer, size: f32) -> El {
    let tokens = opencode_i18n::integer(offer.tokens as i64);
    let detail = if offer.limit > 0 && offer.tokens > offer.limit {
        t!("rune.composer.compact.over", tokens = tokens, limit = opencode_i18n::integer(offer.limit as i64))
    } else {
        t!("rune.composer.compact.switch", tokens = tokens)
    };
    let label = t!("rune.composer.compact");
    let glyph = opencode_plugin_runtime::native_icons::named("review-collapse-lines").unwrap_or(&ic::CHEVRON_DOWN);
    let button = el().key("compact-on-send").role("checkbox").checked(offer.enabled).focusable(true)
        .label_static(label).help(format!("{label}\n{detail}")).help_above()
        .size(size, size).center().radius(6.0).focus_inset(p)
        .preserve_focus_on_press(true).hover(p.hover).press(p.pressed)
        .child(icon(glyph, 16.0).color(if offer.enabled { p.icon } else { p.icon_muted }))
        .on_press(|s: &mut App, _: &mut Tx| compact::toggle(s));
    if offer.enabled {
        button.fill(p.pressed).border(1.0, if p.forced { p.text } else { p.border })
    } else {
        button
    }
}

fn fold_for_mic(s: &App, scope: &str, dictating: bool, meta: &ToolbarModelMeta) -> narrow::Toolbar {
    let m = meta.measured(s);
    let shell_w = shell_exit_w(s);
    let eff = m.effort_w.filter(|_| !m.default_effort);
    folds(scope, shell_w, m.agent_w, m.model_w, m.badge_w, eff, true, dictating, meta.compact.is_some())
}

fn shell_exit_w(s: &App) -> Option<f32> {
    s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell().then(|| {
        // Exit and its keys (from 640 wide), 6 in and 6 apart, and 10 before Send.
        let keys = if s.layout.narrow.sm() { 6.0 + narrow::text_w(t!("common.key.esc"), UI_SMALL) + 8.0 } else { 0.0 };
        narrow::text_w(t!("ui.promptInput.exitShell"), UI_MED) + keys + 12.0 + 10.0
    })
}

/// How far the toolbar folds to fit the width the composer had at the last layout.
#[allow(clippy::too_many_arguments)]
fn folds(
    scope: &str,
    shell_w: Option<f32>,
    agent_w: Option<f32>,
    // The model's label's `[no_chevron, chevron]` widths (`model_label_w`).
    model_w: [f32; 2],
    badge_w: f32,
    effort_w: Option<f32>,
    mic: bool,
    dictating: bool,
    compact: bool,
) -> narrow::Toolbar {
    let model_w = model_w.map(|w| w + badge_w);
    // A ghost button: 11 in, then the chevron 4 after the label and 7 from the end, or 11.
    let chip = |text_w: f32, chevron: bool| 11.0 + text_w + if chevron { 27.0 } else { 11.0 };
    let need = |k: usize| {
        let t = narrow::Toolbar::after(k);
        let picker_chev = t.chevrons;
        // The add button and its 2 pt margin, the room, and Send.
        let (mut sum, mut count) = (30.0 + 0.0 + 28.0_f32, 3usize);
        if compact {
            sum += 28.0 + MIC_GAP;
        }
        if mic && (dictating || (shell_w.is_none() && t.mic)) {
            sum += 28.0 + MIC_GAP;
        }
        let mut push = |w: f32| {
            sum += w;
            count += 1;
        };
        if let Some(w) = shell_w {
            push(w);
        }
        match (agent_w, t.agent) {
            (Some(w), Agent::Name) => push(chip(w, picker_chev)),
            (Some(_), Agent::Icon) => push(28.0),
            _ => {}
        }
        let whole = chip(model_w[usize::from(picker_chev)], picker_chev);
        push(if t.model_whole { whole } else { whole.min(narrow::MODEL_FLOOR) });
        if let Some(w) = effort_w.filter(|_| t.effort) {
            push(chip(w, picker_chev));
        }
        sum + 2.0 * (count - 1) as f32
    };
    // Compare against the 7 fold thresholds inside `layout_with` so continuous pane-resize drags
    // return an unchanged step `0..=6` instead of a raw width, avoiding per-pixel `composer-dock`
    // invalidations and extra Rune layout-convergence view passes (`PASSES = 2`).
    let needs: [f32; narrow::Toolbar::FOLDS + 1] = std::array::from_fn(need);
    let step = rune::memo::layout_with(&super::super::header::scoped(scope, "composer"), move |r| {
        narrow::steps(Some(r[2] - 16.0), narrow::Toolbar::FOLDS, |k| needs[k])
    })
    .unwrap_or(0);
    narrow::Toolbar::after(step)
}

fn agent_icon(s: &App, p: &Pal, name: &str) -> El {
    session_view::pickers::view::agent_icon(s, p, name)
}