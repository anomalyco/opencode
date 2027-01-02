//! Read, List, Glob, Grep, Webfetch, Web Search, Skill, and any other tool: their triggers and,
//! where they have one, their results.

use std::borrow::Cow;
use std::rc::Rc;

use opencode_ui::virtual_key::{format_index_key, format_u64, with_prefixed_key};
use rune::{ColorSpan, El, Tx, col, el, icon, row, text, text_static};

use super::{Call, Ctx, Display, Press, Trigger, body, busy, directory, disclosure, file_name, output, still, sub_key, trigger, trigger_inner};
use crate::TimelineHost;
use crate::disclosure::Disclosure;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, INSTANT, UI, arrow, readable};

/// Web Search lists this many links, then "+N more".
const LINKS: usize = 10;

/// Whether session `session`'s clamped timeline column is strictly narrower than `threshold`.
/// Compares inside `layout_with` so row/tool memos invalidate only on the single pixel where
/// overflow flips instead of on every 1 px drag step below `content_w + sides`.
pub(crate) fn column_layout<S: TimelineHost, R: Copy + PartialEq + 'static>(
    s: &S,
    session: &str,
    map: impl Fn(f32) -> R + Copy + 'static,
) -> (f32, Option<R>) {
    let max_w = crate::style::content_w().max(0.0);
    let sides = crate::style::sides();
    let pred = move |r: [f32; 4]| map((r[2] - sides).clamp(0.0, max_w));
    if !crate::genui::is_primary_session(s, Some(session)) {
        let hit = opencode_ui::virtual_key::with_prefixed_key("scroll-", session, |key| {
            rune::memo::layout_with(key, pred)
        });
        return (max_w, hit);
    }
    if let Some(held_w) = crate::timeline::held_width() {
        keep_column_layout_rect(s.timeline_frame(), session);
        return (max_w, Some(pred([0.0, 0.0, held_w, 0.0])));
    }
    let hit = rune::memo::layout_with("timeline-area", pred).or_else(|| match s.timeline_frame() {
        Some(frame) => rune::memo::layout_with(frame, pred),
        None => opencode_ui::virtual_key::with_prefixed_key("scroll-", session, |key| {
            rune::memo::layout_with(key, pred)
        }),
    });
    (max_w, hit)
}

#[inline(never)]
fn keep_column_layout_rect(frame: Option<&str>, session: &str) {
    if crate::timeline::keep_layout_rect("timeline-area") {
        return;
    }
    let _kept = match frame {
        Some(frame) => crate::timeline::keep_layout_rect(frame),
        None => with_prefixed_key("scroll-", session, crate::timeline::keep_layout_rect),
    };
}

pub fn column_below<S: TimelineHost>(s: &S, session: &str, threshold: f32) -> bool {
    let (max_w, hit) = column_layout(s, session, move |w| w < threshold);
    hit.unwrap_or(max_w < threshold)
}

/// Session `session`'s clamped timeline column capped at `cap` inside `layout_with`, so wide
/// drags above `cap` produce zero memo invalidations.
pub fn column_min<S: TimelineHost>(s: &S, session: &str, cap: f32) -> f32 {
    let (max_w, bits) = column_layout(s, session, move |w| w.min(cap).to_bits());
    bits.map_or_else(|| max_w.min(cap), f32::from_bits)
}

/// A read that doesn't share a line with others (an image, a failed one, or one that loaded
/// instructions): "Read", the file's name and its `offset=`/`limit=`; "Loaded …" under it for
/// the instructions it loaded. An image it returned shows under the group.
pub fn read<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let sum = c.summary();
    let mut out = still(trigger(s, p, cx, c, d, read_trigger(sum), Press::None, None));
    if *c.status == opencode_kit::model::ToolStatus::Completed && !sum.loaded().is_empty() {
        let loaded: Vec<&str> = sum.loaded().iter().map(|x| super::session_relative(s, cx.session, x)).collect();
        let joined = loaded.join(", ");
        out = out.gap(crate::style::ROW_GAP).child(loaded_item(s, p, opencode_i18n::t!("ui.tool.loaded"), &[(joined.as_str(), false)], None).w_full());
    }
    out
}

#[inline(never)]
fn read_trigger(sum: &opencode_kit::model::ToolSummary) -> Trigger {
    Trigger {
        title: opencode_i18n::t!("ui.tool.read").into(),
        subtitle: sum.input.path().map(|x| file_name(x).to_owned()),
        args: read_args_summary(sum),
        ..Default::default()
    }
}

/// Plain reads in a row of the group: "Read a.ts offset=11 limit=20, b.ts" on one line, which a
/// press wraps whole when it doesn't fit (`CurrentReadToolGroup`).
pub fn read_group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call]) -> El {
    read_group_in(s, p, cx, calls, 0.0)
}

#[inline(never)]
fn format_read_group_list(p: &Pal, calls: &[Call]) -> (String, Vec<ColorSpan>, f32) {
    let (mut list, mut args) = (String::new(), Vec::new());
    for c in calls {
        let sum = c.summary();
        let Some(name) = sum.input.path().map(file_name).filter(|n| !n.is_empty()) else { continue };
        if !list.is_empty() { list.push_str(", "); }
        list.push_str(name);
        for a in read_args_summary(sum) {
            // Two spaces approximate the trigger's 6 pt gap before each argument.
            let at = list.len();
            list.push_str("  ");
            list.push_str(&a);
            if let (Ok(start), Ok(end)) = (u32::try_from(at), u32::try_from(list.len())) {
                args.push(ColorSpan::new(start, end, p.muted));
            }
        }
    }
    let title_w = rune::text::measure(opencode_i18n::t!("ui.tool.read"), &[], UI, None).0;
    let needed_base = title_w + 8.0 + rune::text::measure(&list, &[], UI, None).0;
    (list, args, needed_base)
}

#[inline(never)]
fn read_group_row_face(p: &Pal, first_id: &str, title: El, list: String, args: Vec<ColorSpan>, flags: [bool; 2]) -> El {
    let [open, long] = flags;
    let label = long.then(|| {
        let read = opencode_i18n::t!("ui.tool.read");
        if list.trim().is_empty() { Cow::Borrowed(read) } else { Cow::Owned([read, " ", &list].concat()) }
    });
    let words = text(list).key("subtitle").font(if open { UI.lh(20.0) } else { UI }).color(p.text);
    let words = if args.is_empty() { words } else { words.color_spans_shared(Rc::from(args)) };
    let words = if open { words.wrap() } else { words.truncate_fade() };
    let r = with_prefixed_key("tool-", first_id, |k| row().key(k)).min_h(28.0).gap(8.0).hover_group_focus().hover_motion(HOVER_FADE, HOVER_FADE)
        .child(row().h(if open { 20.0 } else { 28.0 }).center_y().child(title))
        .child(row().shrink().min_w(0.0).center_y().child(readable(p, words).shrink().min_w(0.0)));
    let r = if open { r.items_start().py(4.0) } else { r.center_y() };
    if let Some(label) = label {
        // The group's arrow turns to the line's start right to left (`message-part.css:1864`).
        let a = el().key("arrow").w(16.0).h(20.0).center().child(arrow(p, open).mirror_in_rtl());
        let r = r.child(if open || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) })
            .role("button");
        let r = match label {
            Cow::Borrowed(s) => r.label_static(s),
            Cow::Owned(s) => r.label(s),
        };
        r.expanded(open)
            .radius(4.0).cursor(rune::Cursor::Pointer).focus_default(p)
    } else {
        r
    }
}

#[inline(never)]
fn read_group_finish(row_el: El, code_act: Option<El>, open: bool) -> El {
    match code_act {
        Some(act) => {
            let line = row().key("line").w_full().min_h(28.0).gap(2.0).justify_between()
                .child(row_el.shrink().min_w(0.0))
                .child(row().key("actions").h(28.0).gap(2.0).center_y().child(act));
            still(if open { line.items_start() } else { line.center_y() })
        }
        None => row_el.w_full(),
    }
}

pub(crate) fn read_group_in<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call], inset: f32) -> El {
    let Some(first) = calls.first() else { return col() };
    let (list, args, needed_base) = format_read_group_list(p, calls);
    let code_act = shared_execute_code_action(s, p, cx.session, calls);
    let action_w = if code_act.is_some() { 26.0 } else { 0.0 };
    let pending = calls.iter().any(|c| busy(c.status, cx.live));
    // Only show the disclosure if the words would clip without its arrow.
    let long = column_below(s, cx.session, inset + needed_base + action_w);
    let k = long.then(|| super::key(first.id));
    let open = k.as_deref().is_some_and(|key| s.expanded().contains(key));
    let title = if pending { crate::working::shimmer(s, p, opencode_i18n::t!("ui.tool.read"), UI).key("title") } else { trigger_inner::static_title(p, opencode_i18n::t!("ui.tool.read"), UI) };
    let mut r = read_group_row_face(p, first.id, title, list, args, [open, long]);
    if let Some(k) = k {
        r = r.on_press(crate::disclosure::toggle::<S>(k, ["tool-", first.id].concat()));
    }
    read_group_finish(r, code_act, open)
}

pub(super) fn read_args_summary(sum: &opencode_kit::model::ToolSummary) -> Vec<String> {
    [("offset", sum.input.offset()), ("limit", sum.input.limit())]
        .into_iter()
        .filter_map(|(k, v)| v.map(|n| format!("{k}={n}")))
        .collect()
}

#[inline(never)]
fn search_trigger(name: &str, sum: &opencode_kit::model::ToolSummary, subtitle: Option<String>) -> Trigger {
    let (title, count) = match name {
        "list" => (opencode_i18n::t!("ui.tool.list"), None),
        "glob" => (opencode_i18n::t!("ui.tool.glob"), sum.meta_count()),
        _ => (opencode_i18n::t!("ui.tool.grep"), sum.meta_matches()),
    };
    let mut args = Vec::new();
    if name != "list" {
        args.extend(sum.input.pattern().filter(|x| !x.is_empty()).map(|x| ["pattern=", x].concat()));
    }
    if name == "grep" {
        args.extend(sum.include().map(|x| ["include=", x].concat()));
    }
    let tag = count.filter(|n| *n > 0).map(|n| (opencode_i18n::plural!("ui.messagePart.context.matchCount", n), false));
    Trigger { title: title.into(), subtitle, args, tag, ..Default::default() }
}

/// List, Glob and Grep: the tool, the directory it looked in, its pattern and how many it
/// found. Desktop's grouped row is a trigger alone; this one opens to what the search returned,
/// as Desktop's separate-mode renderer does, an intentional Rune design.
pub fn search<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    // A search shows what was searched and how many matches it found, never the raw list it
    // returned, so it has nothing to open (`timeline-next/tools/explore.tsx`, `SearchItem`).
    let d = Display::of(s, cx, c, false);
    let sum = c.summary();
    let searched = sum.input.path().or_else(|| s.session_directory(cx.session)).unwrap_or("/");
    let t = search_trigger(c.name, sum, directory(s, cx.session, searched));
    still(trigger(s, p, cx, c, d, t, Press::None, None))
}

/// A web fetch: "Webfetch" and its URL, a link that opens in the browser. It has nothing to open.
pub fn webfetch<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let url = c.summary().input.url().filter(|u| !u.is_empty()).filter(|_| d.phase != super::Phase::Pending);
    let t = Trigger { title: opencode_i18n::t!("ui.tool.fetch").into(), link: url.map(|u| webfetch_link::<S>(p, u).key("subtitle")), ..Default::default() };
    still(trigger(s, p, cx, c, d, t, Press::None, None))
}

#[inline(never)]
fn webfetch_link_face(p: &Pal, url: &str) -> El {
    el().key("words").shrink().min_w(0.0).radius(4.0).role("link").label(url).help(url)
        .focus_default(p).hover_group_focus()
        .child(text(rune::text::collapse_whitespace(url)).font(UI).color(p.text).truncate_fade())
        .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.text).group_opacity(0.4, 1.0))
}

/// `.webfetch-link` in New timeline (`timeline-next.css:195-210`): `text-base` ink with a faint
/// 40% underline that brightens to full ink on hover, and no external arrow icon.
fn webfetch_link<S: TimelineHost>(p: &Pal, url: &str) -> El {
    let to: Rc<str> = Rc::from(url);
    let menu = Rc::clone(&to);
    link_menu::<S>(webfetch_link_face(p, url).on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); s.open_link(&to, tx); }), menu)
}

#[inline(never)]
fn search_link_face(p: &Pal, url: &Rc<str>) -> El {
    let raw: &str = url;
    let words = el().key("words").shrink().min_w(0.0)
        .child(text(url).font(UI).color(p.accent).truncate_fade())
        .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.accent).group_opacity(0.0, 1.0));
    row().gap(8.0).center_y().shrink().min_w(0.0).radius(4.0).role("link").label(raw).help(raw)
        .focus_default(p).hover_group_focus()
        .child(words)
        .child(icon(&rune_theme_opencode::icons::OUTLINE_SQUARE_ARROW, 16.0).key("out").color(p.accent).group_opacity(0.0, 1.0))
}

/// A search result URL that opens in the browser (`ExaOutput`): accent text, underlined under
/// the pointer, with the way-out icon then too.
fn link<S: TimelineHost>(p: &Pal, url: &str) -> El {
    let to: Rc<str> = Rc::from(url);
    let face = search_link_face(p, &to);
    let menu = Rc::clone(&to);
    link_menu::<S>(face.on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); s.open_link(&to, tx); }), menu)
}

/// `e`, a link to `to`, opens the host's link menu on a right-click.
fn link_menu<S: TimelineHost>(e: El, to: Rc<str>) -> El {
    e.on_secondary_press(move |s: &mut S, press: rune::PointerPress, tx: &mut Tx| {
        let _ = s.reply_link_menu(&to, press, tx);
    })
}

/// A web search: "{Provider} Web Search" and its query; open, the links it found. It opens once
/// it has finished.
pub fn websearch<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let out_len = super::output_len(c);
    // Very large search reports use the same virtual result reader as a shell, with links
    // recognised on mounted lines only. Never scan or allocate their URLs in a shut row.
    let large = out_len > 8192;
    let opens = !busy(c.status, cx.live) && (large || super::websearch_has_urls(c));
    let d = Display::of(s, cx, c, opens);
    // Named by what it did rather than the provider (`WebSearchTool`).
    let t = Trigger { title: opencode_i18n::t!("ui.tool.searchWeb").into(), subtitle: c.summary().query().map(str::to_owned), ..Default::default() };
    let press = if opens { Press::Toggle(super::key(c.id)) } else { Press::None };
    disclosure(s, trigger(s, p, cx, c, d, t, press, None), d, || {
        let out = output(c);
        if large {
            return body(super::console::capped(super::console::output_view::<S>(p,cx.session,c.id,&out,true)),true,4.0);
        }
        let links = extract_unique_urls(&out);
        let all = links.len() > LINKS
            && s.expanded().get_parts("tool:", c.id, "/more").is_some_and(Disclosure::is_open);
        let shown = if all || links.len() <= LINKS { links.len() } else { LINKS };
        let link_els: Vec<El> = links.iter().take(shown).map(|u| link::<S>(p, u)).collect();
        let more_btn = (shown < links.len()).then(|| {
            websearch_more_face(p, links.len() - shown).on_press(crate::disclosure::toggle::<S>(sub_key(c.id, "more"), ["tool-", c.id].concat()))
        });
        body(websearch_links_list(link_els, more_btn), true, 4.0)
    })
}

#[inline(never)]
fn extract_unique_urls(out: &str) -> Vec<&str> {
    let mut links = Vec::new();
    for r in super::plain::urls(out) {
        if !links.contains(&&out[r.clone()]) { links.push(&out[r]); }
    }
    links
}

#[inline(never)]
fn websearch_more_face(p: &Pal, remaining: usize) -> El {
    let more = opencode_i18n::plural!("ui.common.moreCount", remaining);
    let caption = text(more.as_str()).font(UI).color(p.faint).group_color(p.muted);
    el().key("more").role("button").label(more).radius(4.0).focus_default(p).hover_group_focus()
        .child(caption)
        .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.muted).group_opacity(0.0, 1.0))
}

#[inline(never)]
fn websearch_links_list(link_els: Vec<El>, more_btn: Option<El>) -> El {
    let mut list = col().key("links").w_full().gap(8.0);
    let mut key_buf = [0u8; 32];
    for (n, link_el) in link_els.into_iter().enumerate() {
        let key = format_index_key(b"link-", n, &mut key_buf);
        list = list.child(row().key(&*key).w_full().child(link_el));
    }
    if let Some(words) = more_btn {
        list = list.child(row().key("more-row").w_full().child(words));
    }
    list
}

/// Skills in a row of the group: "Loaded release-notes skill", or "Loaded a, b skills" for named
/// skills one after another, each name shimmering while it loads; "Skill" until its name is known.
fn call_source_id<'a>(c: &'a Call<'a>) -> Option<&'a str> {
    c.summary().source_call_id()
}

fn shared_execute_code_action<S: TimelineHost>(s: &S, p: &Pal, session: &str, calls: &[Call]) -> Option<El> {
    let first = calls.first()?;
    let id = call_source_id(first)?;
    calls
        .iter()
        .all(|c| call_source_id(c) == Some(id))
        .then(|| super::source_execute_code_action(s, p, session, first))
        .flatten()
}

#[inline(never)]
fn skill_empty_row(first_id: &str, title: El, code_act: Option<El>) -> El {
    let r = with_prefixed_key("tool-", first_id, |k| row().key(k)).w_full().h(28.0).center_y().child(title.key("title"));
    match code_act {
        Some(act) => still(r.justify_between().child(row().key("actions").gap(2.0).center_y().child(act))),
        None => r,
    }
}

#[inline(never)]
fn skill_template_parts(count: usize) -> (&'static str, String) {
    // `ui.tool.loadedSkills` around its name: "Loaded" before it and "skill" or "skills" after.
    let template = opencode_i18n::plural_text(opencode_i18n::plural_key!("ui.tool.loadedSkills"), count as u64);
    let (before, after) = template.split_once("{{name}}").unwrap_or((opencode_i18n::t!("ui.tool.loaded"), ""));
    let mut buf = [0u8; 20];
    (before.trim(), after.replace("{{count}}", format_u64(count as u64, &mut buf)))
}

#[inline(never)]
fn skill_group_frame(first_id: &str, item: El, badge: Option<El>, code_act: Option<El>) -> El {
    if badge.is_none() && code_act.is_none() {
        return with_prefixed_key("tool-", first_id, |k| item.w_full().key(k));
    }
    let left = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).child(item).children(badge);
    let r = with_prefixed_key("tool-", first_id, |k| row().key(k)).w_full().min_h(28.0).gap(6.0).center_y().child(left);
    match code_act {
        Some(act) => still(r.justify_between().child(row().key("actions").gap(2.0).center_y().child(act))),
        None => r,
    }
}

pub fn skill_group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call]) -> El {
    let Some(first) = calls.first() else { return col() };
    let code_act = shared_execute_code_action(s, p, cx.session, calls);
    let names: Vec<(&str, bool)> = calls.iter().filter_map(|c| skill_name(c).map(|n| (n, busy(c.status, cx.live)))).collect();
    if names.is_empty() {
        let d = Display::of(s, cx, first, false);
        let title = if d.busy() { crate::working::shimmer(s, p, opencode_i18n::t!("ui.tool.skill"), UI) } else { trigger_inner::static_title(p, opencode_i18n::t!("ui.tool.skill"), UI) };
        return skill_empty_row(first.id, title, code_act);
    }
    let (before, after) = skill_template_parts(names.len());
    let item = loaded_item(s, p, before, &names, Some(after.trim()).filter(|a| !a.is_empty()));
    let repeat = (calls.len() == 1).then(|| first.summary().repeat_count()).flatten();
    skill_group_frame(first.id, item, super::codemode::repeat_badge(p, repeat), code_act)
}

/// A skill call's name: its metadata's, else what the model asked for.
pub fn skill_name<'a>(c: &Call<'a>) -> Option<&'a str> {
    c.summary().skill_name()
}

#[inline(never)]
fn loaded_item_frame(p: &Pal, label: &str, value: El, kind: Option<&str>) -> El {
    row().key("loaded").shrink().min_w(0.0).min_h(28.0).gap(6.0).center_y()
        .child(text(label).font(UI).color(p.muted))
        .child(value)
        .children(kind.map(|k| text(k).font(UI).color(p.muted).ml(-2.0)))
}

#[inline(never)]
fn loaded_item_static(p: &Pal, values: &[(&str, bool)]) -> El {
    let node = match values {
        [(only, _)] => text(*only),
        _ => text(values.iter().map(|(v, _)| *v).collect::<Vec<_>>().join(", ")),
    };
    readable(p, node.key("value").font(UI).color(p.text).truncate_fade()).shrink().min_w(0.0)
}

/// "Loaded {values} {kind}": Desktop's `tool-loaded-item`, a value that is still loading
/// shimmering.
pub(super) fn loaded_item<S: TimelineHost>(s: &S, p: &Pal, label: &str, values: &[(&str, bool)], kind: Option<&str>) -> El {
    let value = if values.iter().any(|v| v.1) {
        let mut r = row().key("value").shrink().min_w(0.0).center_y();
        for (i, &(v, loading)) in values.iter().enumerate() {
            r = r.child(if loading { crate::working::shimmer(s, p, v, UI) } else { text(v).font(UI).color(p.text) });
            if i + 1 < values.len() { r = r.child(text_static(", ").font(UI).color(p.text)); }
        }
        r
    } else {
        loaded_item_static(p, values)
    };
    loaded_item_frame(p, label, value, kind)
}

#[inline(never)]
fn generic_trigger(name: &str, sum: &opencode_kit::model::ToolSummary) -> Trigger {
    let subtitle = sum.generic_subtitle().map(str::to_owned);
    let args = sum
        .input
        .custom()
        .map(|ci| ci.generic_args.iter().map(ToString::to_string).collect())
        .unwrap_or_default();
    Trigger { title: opencode_i18n::t!("ui.basicTool.called", tool = name).into(), subtitle, args, ..Default::default() }
}

/// Any other tool, an MCP server's: "Called `tool`", the first of its description, query, URL,
/// path, pattern or name, and up to three more of its plain inputs. Expanding it shows every
/// input and the result (opencode#55961).
pub fn generic<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let has_content = generic_has_content(c);
    let d = Display::of(s, cx, c, has_content);
    let press = if has_content { Press::Toggle(super::key(c.id)) } else { Press::None };
    let line = trigger(s, p, cx, c, d, generic_trigger(c.name, c.summary()), press, None);
    if !has_content {
        return still(line);
    }
    disclosure(s, line, d, || generic_body::<S>(p, c))
}

pub(super) fn generic_has_content(c: &Call) -> bool {
    !c.summary().input.empty_input || super::output_len(c) > 0
}

fn generic_entries(input: &serde_json::Value) -> Vec<(String, String)> {
    let Some(map) = input.as_object() else {
        return Vec::new();
    };
    map.iter()
        .map(|(key, value)| {
            let text = match value {
                serde_json::Value::String(s) => s.clone(),
                other => serde_json::to_string_pretty(other).unwrap_or_default(),
            };
            (key.clone(), text)
        })
        .collect()
}

fn generic_text<S: TimelineHost>(p: &Pal, raw: &str) -> El {
    if raw.len() >= 2048 {
        let content = super::log::visible::<S>(p, raw, crate::style::TOOL_CODE, p.text, false, 20.0);
        super::console::capped(content)
    } else {
        readable(p, text(raw.to_owned()).font(crate::style::TOOL_CODE).color(p.text).wrap_anywhere()).w_full()
    }
}

fn generic_body<S: TimelineHost>(p: &Pal, c: &Call) -> El {
    let input = c.payload.input();
    let entries = generic_entries(&input);
    let out = output(c);
    let mut fields = col().key("generic-tool-fields").w_full().gap(8.0);
    for (i, (key, value)) in entries.iter().enumerate() {
        fields = fields.child(
            col()
                .key(format!("input-{i}"))
                .w_full()
                .gap(2.0)
                .child(text(key.clone()).font(UI).color(p.muted).wrap_anywhere())
                .child(generic_text::<S>(p, value)),
        );
    }
    if !out.is_empty() {
        fields = fields.child(
            col()
                .key("output")
                .w_full()
                .gap(2.0)
                .child(text(opencode_i18n::t!("ui.basicTool.output")).font(UI).color(p.muted))
                .child(generic_text::<S>(p, &out)),
        );
    }
    let card = col()
        .key("generic-tool-card")
        .w_full()
        .px(12.0)
        .py(8.0)
        .radius(6.0)
        .fill(p.layer1)
        .border(crate::scroller::border_width(0.5), p.border)
        .border_layout()
        .hover_group()
        .hover_motion(INSTANT, INSTANT)
        .child(fields);
    body(card, false, crate::timeline::rhythm::S - 6.0)
}
