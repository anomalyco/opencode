//! Searchable model picker shown after connecting a provider
//! (packages/app/src/providers/connect/connected-models.tsx, opencode#66608).
//!
//! Reuses the model picker's SearchList presentation (opencode_ui::popover::LIST) scoped strictly
//! to the models the new connection brought: single-provider connections omit section headers;
//! multi-provider connections (such as Console workspaces) show sticky provider headers. Choosing
//! a model by click or Enter immediately confirms it and closes the dialog.

use std::any::TypeId;
use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::Model;
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self as pop, LIST};
use opencode_ui::style::UI;
use rune::{ColorSpan, El, Key, KeyEvent, PointerEvent, Transition, Tx, col, el, row, text};

use super::connection_groups_ref;
use crate::catalog::ProviderInfo;
use crate::dialog::Event;
use crate::{ConnectHost, Open};

/// search-list-empty height matching DialogSelectModel (120 pt).
const EMPTY_H: f32 = 120.0;

type ModelGroup<'a> = (Cow<'a, ProviderInfo>, Vec<&'a Model>);

fn confirm_model(host: &mut dyn ConnectHost, key: &str, tx: &mut Tx) {
    tx.instant();
    crate::connect_event(host, Event::ModelConfirmed(key.to_owned()), tx);
}

fn clear_active(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(o) = host.connect_mut().dialog_mut() {
        o.active = None;
    }
}

// Only a pointer moving to a new window point takes the row (matching `SearchList` / project
// switcher `row_pointer_move`), so rows scrolling past a stationary cursor never clobber selection
// or bump `Tracked<Connect>`.
fn set_active_on_hover(host: &mut dyn ConnectHost, key: &str, ev: PointerEvent, tx: &mut Tx) {
    let at = [ev.window_x, ev.window_y];
    let take = ev.window_x.is_finite()
        && ev.window_y.is_finite()
        && host.connect().dialog().is_some_and(|o| {
            o.pointer.replace(Some(at)) != Some(at) && o.active.as_deref() != Some(key)
        });
    if !take {
        tx.live_only();
        return;
    }
    if let Some(o) = host.connect_mut().dialog_mut() {
        tx.instant();
        o.active = Some(key.to_owned());
    }
}

fn fold_lower(s: &str) -> Cow<'_, str> {
    if s.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_lowercase())
    }
}

/// First byte offset of lowercase ASCII `needle` inside ASCII `hay` (case-insensitive).
#[inline]
fn find_ascii_ci(hay: &str, needle: &str) -> Option<usize> {
    let n = needle.as_bytes();
    if n.is_empty() {
        return Some(0);
    }
    hay.as_bytes().windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

/// First byte offset of already-lowercased `needle_lower` in `hay`, staying allocation-free for ASCII.
#[inline]
fn find_ci(hay: &str, needle_lower: &str) -> Option<usize> {
    if hay.is_ascii() {
        return if needle_lower.is_ascii() { find_ascii_ci(hay, needle_lower) } else { None };
    }
    hay.to_lowercase().find(needle_lower)
}

/// Pre-folded query reused across every model row so filtering and highlighting avoid per-model
/// `format!` and repeated `to_lowercase()` allocations.
struct SearchQuery<'a> {
    needle: Cow<'a, str>,
    tokens: Vec<Cow<'a, str>>,
}

impl<'a> SearchQuery<'a> {
    fn new(query: &'a str) -> Self {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Self { needle: Cow::Borrowed(""), tokens: Vec::new() };
        }
        Self {
            needle: fold_lower(trimmed),
            tokens: trimmed.split_whitespace().map(fold_lower).collect(),
        }
    }

    /// Tokenized case-insensitive search matching providers/models/search.ts (matchesModelSearch).
    ///
    /// Tokens come from `split_whitespace`, so none contains a space and matching
    /// `"{name} {id} {provider}"` is equivalent to matching any of the three fields individually.
    fn matches(&self, model: &Model, provider_name: &str) -> bool {
        if self.tokens.is_empty() {
            return true;
        }
        let name = model.name.as_ref();
        let id = model.id();
        self.tokens.iter().all(|tok| {
            find_ci(name, tok).is_some()
                || find_ci(id, tok).is_some()
                || find_ci(provider_name, tok).is_some()
        })
    }

    /// First case-insensitive match span of the query in `label` (for SearchHighlight).
    fn highlight_span(&self, label: &str) -> Option<Range<usize>> {
        let needle = self.needle.as_ref();
        if needle.is_empty() {
            return None;
        }
        let pos = if label.is_ascii() {
            find_ci(label, needle).or_else(|| {
                let first = needle.split_whitespace().next()?;
                if first.len() < needle.len() { find_ci(label, first) } else { None }
            })?
        } else {
            // Preserve `to_lowercase` byte-offset behavior on non-ASCII expansions (e.g. `İ` -> `i\u{307}`).
            let lower = label.to_lowercase();
            lower.find(needle).or_else(|| {
                let first = needle.split_whitespace().next()?;
                if first.len() < needle.len() { lower.find(first) } else { None }
            })?
        };
        let end = pos + needle.len().min(label.len().saturating_sub(pos));
        (label.is_char_boundary(pos) && label.is_char_boundary(end)).then_some(pos..end)
    }
}

fn filtered_groups<'a>(host: &'a dyn ConnectHost, id: &str, query: &SearchQuery<'_>) -> (usize, Vec<ModelGroup<'a>>) {
    let mut groups = connection_groups_ref(host, id);
    let group_count = groups.len();
    if !query.tokens.is_empty() {
        for (provider, models) in &mut groups {
            models.retain(|model| query.matches(model, &provider.name));
        }
        groups.retain(|(_, models)| !models.is_empty());
    }
    (group_count, groups)
}

/// Up / Down / Enter keyboard navigation in the connected models search list.
pub fn models_key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let nav_step = pop::nav_step_tx(ev, false, tx);
    if nav_step.is_none() && ev.key != Key::Enter {
        return false;
    }
    let picked = {
        let Some(open) = host.connect().dialog() else { return false };
        if open.search.is_composing() {
            return false;
        }
        let Some(provider) = open.dialog.provider.as_ref() else { return false };
        let query = SearchQuery::new(&open.search.text);
        let (_, groups) = filtered_groups(host, &provider.id, &query);
        let active = open.active.as_deref();
        if let Some(step) = nav_step {
            let keys: Vec<&str> = groups.iter().flat_map(|(_, list)| list.iter().map(|m| m.key.as_ref())).collect();
            if keys.is_empty() {
                return false;
            }
            let at = active.and_then(|a| keys.iter().position(|&k| k == a));
            let n = keys.len();
            let next = match (at, step > 0) {
                (None, true) => 0,
                (None, false) => n - 1,
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
            };
            keys[next].to_owned()
        } else {
            let mut keys = groups.iter().flat_map(|(_, list)| list.iter().copied()).map(|m| &*m.key);
            let first = keys.next();
            let Some(key) = active.filter(|a| first == Some(*a) || keys.any(|k| k == *a)).or(first) else {
                return false;
            };
            key.to_owned()
        }
    };
    if nav_step.is_none() {
        confirm_model(host, &picked, tx);
        return true;
    }
    let Some(open) = host.connect_mut().dialog_mut() else { return false };
    tx.instant();
    tx.scroll_into_view_in("connect-models-list", format!("connected-model-{picked}"));
    open.active = Some(picked);
    true
}

fn build_model_row<H: ConnectHost + 'static>(p: &Pal, model: &Model, lit: bool, span: Option<Range<usize>>) -> El {
    let name_el = text(model.name.as_ref());
    let name_el = if let Some(span) = span
        && span.start < span.end
        && let (Ok(start), Ok(end)) = (u32::try_from(span.start), u32::try_from(span.end))
    {
        name_el.color_spans_shared(Rc::from([ColorSpan::new(start, end, p.accent)]))
    } else {
        name_el
    };
    let pick_key: Rc<str> = Rc::from(model.key.as_ref());
    let hover_key = pick_key.clone();
    // Omit `.key(...)`: `rune::memo` assigns `connected-model-{key}` as the root element's key.
    row()
        .role("option")
        .label(model.name.to_string())
        .transition(Transition::none())
        .h(LIST.row_h)
        .w_full()
        .pl(10.0)
        .pr(LIST.pad_r)
        .center_y()
        .radius(LIST.row_radius)
        .fill(if lit { p.hover } else { rune::Color::TRANSPARENT })
        .on_pointer_move_local(move |s: &mut H, ev: PointerEvent, tx: &mut Tx| set_active_on_hover(s, &hover_key, ev, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| confirm_model(s, &pick_key, tx))
        .child(name_el.key("label").font(UI).color(p.text).shrink().min_w(0.0).truncate())
}

trait ModelsViewOps {
    fn host_type_id(&self) -> TypeId;
    fn wire_field(&self, field: El) -> El;
    fn model_row(&self, p: &Pal, model: &Model, lit: bool, span: Option<Range<usize>>) -> El;
}

const _: Option<&dyn ModelsViewOps> = None;

impl<H: ConnectHost + 'static> ModelsViewOps for H {
    fn host_type_id(&self) -> TypeId {
        TypeId::of::<H>()
    }

    fn wire_field(&self, field: El) -> El {
        field
            .on_edit_opt(|s: &mut H| s.connect_mut().search_mut())
            .on_input_change(|s: &mut H, tx: &mut Tx| clear_active(s, tx))
            .on_input_key(|s: &mut H, ev, tx| crate::key(s, ev, tx))
    }

    fn model_row(&self, p: &Pal, model: &Model, lit: bool, span: Option<Range<usize>>) -> El {
        build_model_row::<H>(p, model, lit, span)
    }
}

/// Renders the searchable ConnectedModelPicker inside connect-dialog (no DialogHeader, matching
/// connected-models.tsx + dialog.tsx:130-145).
pub fn view<H: ConnectHost + 'static>(s: &H, open: &Open, p: &Pal, id: &str, provider_name: &str, remote: Option<El>) -> El {
    view_inner(s, open, p, (id, provider_name), remote, s)
}

#[inline(never)]
fn view_inner(s: &dyn ConnectHost, open: &Open, p: &Pal, (id, provider_name): (&str, &str), remote: Option<El>, ops: &dyn ModelsViewOps) -> El {
    let query = SearchQuery::new(open.search.text.as_str());
    let (group_count, groups) = filtered_groups(s, id, &query);
    let active_key = open
        .active
        .as_deref()
        .filter(|a| groups.iter().any(|(_, list)| list.iter().any(|m| m.key.as_ref() == *a)))
        .or_else(|| groups.first().and_then(|(_, list)| list.first()).map(|m| m.key.as_ref()));

    let placeholder = opencode_i18n::t!("provider.connect.models.search", provider = provider_name);
    let list_label = opencode_i18n::t!("provider.connect.models.list", provider = provider_name);
    let field = ops.wire_field(
        pop::search_field(p, "connect-models-search", &open.search, &placeholder)
            .label(list_label)
            .active_descendant(active_key.map(|k| format!("connected-model-{k}")).unwrap_or_default()),
    );

    let trailing: Vec<El> = remote.into_iter().collect();
    let mut list = pop::List::new("connect-models-list", LIST).stuck_headers(p);
    let multi = group_count > 1;
    let row_env = (
        ops.host_type_id(),
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        p.readable,
        opencode_ui::readability::stamp(),
        rune::text::font_epoch(),
        opencode_i18n::locale().id(),
        opencode_i18n::direction() as u8,
    );
    let mut row_key = String::new();
    let mut last_group = "";
    for (provider, models) in &groups {
        if multi && provider.id != last_group {
            // The provider's name is Console's display value: shown as sent, never parsed.
            list.header(p, format!("connect-model-group-{}", provider.id), &provider.name);
            last_group = &provider.id;
        }
        for &model in models {
            let key: &str = &model.key;
            let name: &str = &model.name;
            let lit = active_key == Some(key);
            let span = query.highlight_span(name);
            let span_key = span.as_ref().map(|r| (r.start, r.end));
            row_key.clear();
            row_key.push_str("connected-model-");
            row_key.push_str(key);
            let version = (row_env, key, name, lit, span_key);
            let item = rune::memo(row_key.as_str(), version, || ops.model_row(p, model, lit, span));
            list.option(item, lit);
        }
    }
    if groups.is_empty() {
        list.other(
            el().key("connect-models-empty")
                .w_full()
                .h(EMPTY_H)
                .center()
                .transition(Transition::none())
                .child(text(opencode_i18n::t!("dialog.model.empty")).font(UI).color(p.muted)),
            EMPTY_H,
        );
    }

    let results = list.build("connect-models-scroll", f32::MAX).shrink().min_h(0.0);
    let results = if multi { results } else { results.pt(6.0) };

    col()
        .key("connect-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(pop::search_row(p, "connect-models-search-row", field, trailing))
        .child(results)
}
