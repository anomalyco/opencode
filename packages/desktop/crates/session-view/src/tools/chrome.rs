//! Non-generic tool trigger layout, memo-hash assembly, and display-state helpers outlined from [`super`].

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash};

use opencode_kit::model::{ToolPayload, ToolStatus};
use opencode_ui::virtual_key::with_u64_key;
use rune::{El, col, el, row, text};

use super::{Call, Ctx, Display, Fold, Phase, Trigger, codemode, key, plain};
use crate::detail::Detail;
use crate::disclosure::{Disclosure, Disclosures};
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, INSTANT, TOOL_CODE, UI, arrow, readable};

#[inline(never)]
pub(super) fn default_open_in(d: Detail, c: &Call) -> bool {
    let category = crate::detail::tool_category(c.name);
    (d.placement(category) == crate::detail::Placement::Hidden
        && crate::activity::rules::failed_summary(c.name, c.status, c.summary()))
        || (category == crate::detail::Category::Shell
            && c.name != "execute"
            && d.expanded(category))
}

#[inline(never)]
pub(super) fn display_of_in(
    expanded: &Disclosures,
    d: Detail,
    live: bool,
    c: &Call,
    opens: bool,
) -> Display {
    let phase = match c.status {
        ToolStatus::Pending if live => Phase::Pending,
        ToolStatus::Running if live => Phase::Running,
        ToolStatus::Pending | ToolStatus::Running => Phase::Stopped,
        ToolStatus::Completed => Phase::Completed,
        ToolStatus::Error => Phase::Errored,
    };
    let disclosure = key(c.id);
    let default = default_open_in(d, c);
    let state = opens.then(|| expanded.get(&disclosure)).flatten();
    let open = opens && state.as_ref().map_or(default, |st| st.open());
    // A body springing shut stays mounted under its row's clip until the fold lands, so it
    // slides away with the height rather than vanishing from the frame the press lands in.
    let shutting = opens && !open && matches!(state, Some(Disclosure::Shutting { .. }));
    let fold = if open {
        Fold::Expanded
    } else {
        Fold::Collapsed
    };
    Display {
        phase,
        fold,
        shutting,
    }
}

#[inline(never)]
pub(super) fn shell_message_error_payload(c: &Call) -> Option<(String, ToolPayload)> {
    let sum = c.summary();
    let error = match sum.meta_status() {
        Some("timeout") => opencode_i18n::t!("ui.tool.shell.timeout").to_string(),
        Some("killed") => opencode_i18n::t!("ui.tool.shell.cancelled").to_string(),
        Some("exited") => match sum.exit().filter(|&e| e != 0) {
            Some(code) => {
                opencode_i18n::t!("ui.tool.shell.exit", code = code.to_string()).to_string()
            }
            None => return None,
        },
        _ => return None,
    };
    let id = format!("{}-error", c.id);
    let cmd = sum.command().unwrap_or("");
    let err_payload = ToolPayload::new(
        c.name,
        serde_json::json!({ "command": cmd }),
        opencode_kit::model::tool_error_metadata(&error),
    );
    Some((id, err_payload))
}

pub(super) struct CachedHashHeader<'a> {
    pub(super) cx: Ctx<'a>,
    pub(super) p: &'a Pal,
    pub(super) knobs: &'a rune_knobs::Knobs,
    pub(super) reduced_motion: bool,
    pub(super) software_decorative_reduced: bool,
    pub(super) session_dir: Option<&'a str>,
    pub(super) detail: Detail,
    pub(super) springing: bool,
    pub(super) full_codemode: bool,
    pub(super) flatten: bool,
    pub(super) after_changes: bool,
    pub(super) tag: (u8, u64),
}

#[inline(never)]
pub(super) fn begin_cached_hash(h: &mut DefaultHasher, hdr: &CachedHashHeader<'_>) {
    let shimmer_knobs = hdr
        .cx
        .live
        .then(|| crate::knobs::working_shimmer_knobs(hdr.knobs));
    let fold_knobs = (
        hdr.springing,
        hdr.knobs.get(&crate::disclosure::FOLD_SPEED).to_bits(),
    );
    (
        hdr.cx.session,
        hdr.cx.live,
        hdr.cx.sticky.to_bits(),
        crate::scroller::device_scale().to_bits(),
        hdr.p.theme,
        hdr.p.generation,
        hdr.p.dark,
        (
            opencode_i18n::locale().id(),
            opencode_i18n::direction() as u8,
        ),
        [
            crate::style::hover_none(),
            hdr.reduced_motion,
            hdr.software_decorative_reduced,
        ],
        hdr.session_dir,
        hdr.detail,
        fold_knobs,
    )
        .hash(h);
    shimmer_knobs.hash(h);
    (hdr.full_codemode, hdr.flatten, hdr.after_changes, hdr.tag).hash(h);
}

#[inline(never)]
pub(super) fn hash_call_disclosures(
    h: &mut DefaultHasher,
    expanded: &Disclosures,
    session: &str,
    call_id: &str,
) {
    expanded.stamp_parts("tool:", call_id, "").hash(h);
    expanded
        .stamp_matching(|k| {
            k.strip_prefix(crate::disclosure::DIFF_GAP_PREFIX)
                .and_then(|r| r.strip_prefix(session))
                .and_then(|r| r.strip_prefix(":tool:"))
                .and_then(|r| r.strip_prefix(call_id))
                .is_some_and(|t| t.is_empty() || t.starts_with('/') || t.starts_with('-'))
        })
        .hash(h);
}

pub(super) struct TriggerButtonBuilt {
    pub(super) button: El,
    pub(super) decorated: bool,
}

#[inline(never)]
pub(super) fn trigger_button_face(
    p: &Pal,
    knobs: &rune_knobs::Knobs,
    c: &Call,
    d: Display,
    t: Trigger,
    title_el: El,
    flags: [bool; 2],
) -> TriggerButtonBuilt {
    let [toggles, springing] = flags;
    let id = format!("tool-{}", c.id);
    let gap = if t.compact { 6.0 } else { 8.0 };
    // A row reads like a group's label (`timeline-next.css`, rows in an opened group): the tool
    // muted, what it worked on bright, counts muted, all at one weight.
    let mut words = row()
        .key("words")
        .gap(gap)
        .center_y()
        .shrink()
        .min_w(0.0)
        .child_exit(rune::Transition::none())
        .child(title_el);
    if t.console_command {
        words = words.child(
            el().key("command-slot")
                .grow(1.0)
                .min_w(0.0)
                .h(TOOL_CODE.line_px()),
        );
    }
    // Match official `basic-tool.css:107-110, 152-155` (`white-space: nowrap; overflow: hidden`)
    // by collapsing line breaks before `truncate_fade`, so multi-line inputs (such as MCP/plugin
    // tool args) cannot expand vertically out of this fixed 28 pt row and paint over neighbours.
    if let Some(sub) = t
        .subtitle
        .map(plain::one_line_owned)
        .filter(|x| !x.is_empty())
    {
        // `basic-tool.css:111` sets `font-variant-numeric: tabular-nums` (inherited under
        // `message-part.css:1438`), which in Inter widens digits and operators (`=`, `/`, `*`).
        let font = if t.code {
            TOOL_CODE
        } else {
            UI.features("\"tnum\"")
        };
        // A command reads left to right in any window; a path, a pattern or a task's words read
        // their own way, and fade at their own end.
        let dir = if t.code {
            rune::Direction::Ltr
        } else {
            rune::Direction::Auto
        };
        let sub_el = readable(
            p,
            text(sub)
                .key("subtitle")
                .dir(dir)
                .font(font)
                .color(p.text)
                .truncate_fade(),
        )
        .shrink()
        .min_w(0.0);
        // Intentionally align the monospace command onto the sans label's baseline (`basic-tool.css:79`,
        // `shell-submessage.css:5`) rather than copying `timeline-next.css:713-717`'s `vertical-align: top`
        // CSS line-box workaround, which leaves OpenMono sitting 1-2 px above Inter.
        words = words.child(if t.code {
            crate::style::align_baseline(sub_el, UI, font)
        } else {
            sub_el
        });
    }
    for (k, a) in t.args.into_iter().enumerate() {
        let a = plain::one_line_owned(a);
        if a.is_empty() {
            continue;
        }
        // `basic-tool.css:157`: `font-variant-numeric: tabular-nums` on tool arguments.
        words = words.child(
            readable(
                p,
                with_u64_key("arg-", k as u64, |arg_key| text(a).key(arg_key))
                    .dir(rune::Direction::Auto)
                    .font(UI.features("\"tnum\""))
                    .color(p.text)
                    .truncate_fade(),
            )
            .shrink()
            .min_w(0.0),
        );
    }
    if let Some(l) = t.link {
        words = words.child(l);
    }
    if let Some(m) = t.matches {
        let dot = el()
            .key("dot")
            .size(6.0, 6.0)
            .center()
            .child(el().size(2.25, 2.25).radius(1.125).fill(p.icon_muted));
        words = words
            .child(dot)
            .child(text(m).key("matches").font(UI).color(p.muted));
    }
    let badge = codemode::repeat_badge(p, c.summary().repeat_count());
    let decorated = t.tag.is_some() || badge.is_some();
    if let Some((label, danger)) = t.tag {
        words = words.child(crate::activity::tag(p, &label, danger));
    }
    if let Some(badge) = badge {
        words = words.child(badge);
    }
    let mut button = row()
        .key(id)
        .h(28.0)
        .gap(if t.compact { 6.0 } else { 0.0 })
        .center_y()
        .shrink()
        .min_w(0.0)
        .frame_motion(INSTANT);
    if t.console_command {
        button = button.grow(1.0);
        words = words.grow(1.0).h(TOOL_CODE.line_px());
    }
    button = button.child(words);
    if toggles {
        let glyph = if t.console_command && springing {
            let angle = if d.open() {
                0.0
            } else {
                -std::f32::consts::FRAC_PI_2
            };
            crate::style::turn_icon_spring(arrow(p, true), angle, crate::disclosure::fold(knobs))
        } else {
            arrow(p, d.open())
        };
        let a = el()
            .key("arrow")
            .w(if t.compact { 16.0 } else { 24.0 })
            .h(24.0)
            .center()
            .frame_motion(INSTANT)
            .child(glyph);
        let mut label = t.title.into_owned();
        if t.console_command
            && !d.open()
            && let Some(command) = c.summary().command()
        {
            let (preview, more) = plain::one_line_prefix(command, 256);
            label.push_str(": ");
            label.push_str(&preview);
            if more {
                label.push('\u{2026}');
            }
        }
        button = button
            .child(a.group_opacity(
                if d.open() || crate::style::hover_none() {
                    1.0
                } else {
                    0.0
                },
                1.0,
            ))
            .role("button")
            .label(label)
            .expanded(d.open())
            .radius(4.0)
            .focus_default(p)
            .hover_group_focus()
            .hover_motion(HOVER_FADE, HOVER_FADE);
    }
    TriggerButtonBuilt { button, decorated }
}

#[inline(never)]
pub(super) fn finish_trigger_line(button: El, actions: Vec<El>, decorated: bool) -> (El, bool) {
    let line = row().key("line").w_full().h(28.0).gap(2.0).center_y();
    let decorated = decorated || !actions.is_empty();
    (super::action_line(line, button, actions), decorated)
}

#[inline(never)]
pub(super) fn disclosure_wrap(
    knobs: &rune_knobs::Knobs,
    line: El,
    shutting: bool,
    content: Option<El>,
) -> El {
    let c = col()
        .w_full()
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .child(line);
    let Some(content) = content else {
        return c;
    };
    let body = crate::disclosure::reveal(knobs, content);
    // Shutting, the body's height drops on the press frame so the row springs at once, while
    // what it showed stays painted under the row's clip until the fold lands. The wrapper is
    // there open and shut alike, so the body never remounts on its way out.
    c.child(crate::disclosure::body_slot(body, shutting))
}

/// Bounded thread-local FIFO lookup helper shared across small on-demand diff and `toolCalls` caches.
pub(crate) fn fifo_cache<K, V: Clone>(
    slot: &'static std::thread::LocalKey<std::cell::RefCell<VecDeque<(K, V)>>>,
    cap: usize,
    matches: impl Fn(&K) -> bool,
    make: impl FnOnce() -> (K, V),
) -> V {
    slot.with_borrow_mut(|cache| {
        if let Some((_, v)) = cache.iter().find(|(k, _)| matches(k)) {
            return v.clone();
        }
        let (k, v) = make();
        if cache.len() >= cap {
            cache.pop_front();
        }
        cache.push_back((k, v.clone()));
        v
    })
}

pub(crate) type ByteLruSlot<K, V> =
    std::thread::LocalKey<std::cell::RefCell<VecDeque<(K, usize, V)>>>;

/// Bounded thread-local LRU lookup helper with both entry-count and byte budgets.
/// Single entries whose own `bytes > max_bytes` are returned directly without caching or evicting
/// smaller entries.
pub(crate) fn byte_lru_cache<K, V: Clone>(
    slot: &'static ByteLruSlot<K, V>,
    registered: &'static std::thread::LocalKey<std::cell::Cell<bool>>,
    on_rest: fn(),
    cap: usize,
    max_bytes: usize,
    matches: impl Fn(&K) -> bool,
    make: impl FnOnce() -> (K, usize, V),
) -> V {
    registered.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(on_rest);
        }
    });
    slot.with_borrow_mut(|cache| {
        if let Some(pos) = cache.iter().position(|(k, _, _)| matches(k))
            && let Some(entry) = cache.remove(pos)
        {
            let out = entry.2.clone();
            cache.push_back(entry);
            return out;
        }
        let (k, bytes, v) = make();
        if cap == 0 || bytes > max_bytes {
            return v;
        }
        let mut total: usize = cache
            .iter()
            .map(|(_, b, _)| *b)
            .fold(0, usize::saturating_add);
        while (cache.len() >= cap || total.saturating_add(bytes) > max_bytes)
            && let Some((_, old_b, _)) = cache.pop_front()
        {
            total = total.saturating_sub(old_b);
        }
        cache.push_back((k, bytes, v.clone()));
        v
    })
}

pub(crate) fn byte_lru_rest_trim<K, V>(
    slot: &'static ByteLruSlot<K, V>,
    full_rest: bool,
    maint_cap: usize,
    maint_bytes: usize,
) {
    slot.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            return;
        };
        if full_rest {
            cache.clear();
            cache.shrink_to_fit();
            return;
        }
        cache.retain(|(_, b, _)| *b <= maint_bytes);
        let mut total: usize = cache
            .iter()
            .map(|(_, b, _)| *b)
            .fold(0, usize::saturating_add);
        while (cache.len() > maint_cap || total > maint_bytes)
            && let Some((_, old_b, _)) = cache.pop_front()
        {
            total = total.saturating_sub(old_b);
        }
        if cache.is_empty() {
            cache.shrink_to_fit();
        } else if cache.capacity() > cache.len().max(2).saturating_mul(2) {
            let len = cache.len();
            cache.shrink_to(len);
        }
    });
}

pub(crate) fn byte_lru_cache_bytes<K, V>(slot: &'static ByteLruSlot<K, V>) -> usize {
    slot.with(|cell| {
        cell.try_borrow().map_or(0, |v| {
            v.capacity()
                .saturating_mul(std::mem::size_of::<(K, usize, V)>())
                .saturating_add(v.iter().fold(0usize, |a, (_, b, _)| a.saturating_add(*b)))
        })
    })
}

/// "1 file", "3 files" (`ui.common.file`).
pub fn files_count(n: usize) -> String {
    format!(
        "{n} {}",
        opencode_i18n::plural_text(opencode_i18n::plural_key!("ui.common.file"), n as u64)
    )
}
