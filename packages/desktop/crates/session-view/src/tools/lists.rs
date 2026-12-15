//! Read, List, Glob, Grep, Webfetch, Web Search, Skill, and any other tool: their triggers and,
//! where they have one, their results.

use rune::{El, Span, Tx, col, el, icon, row, text};

use super::{Call, Ctx, Display, Press, Trigger, body, busy, directory, disclosure, file_name, output, still, sub_key, trigger};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, INSTANT, UI, arrow, readable};

/// Web Search lists this many links, then "+N more".
const LINKS: usize = 10;

/// Whether session `session`'s clamped timeline column is strictly narrower than `threshold`.
/// Compares inside `layout_with` so row/tool memos invalidate only on the single pixel where
/// overflow flips instead of on every 1 px drag step below `content_w + sides`.
fn column_layout<S: TimelineHost, R: Copy + PartialEq + 'static>(
    s: &S,
    session: &str,
    map: impl Fn(f32) -> R + Copy + 'static,
) -> (f32, Option<R>) {
    let max_w = crate::style::content_w().max(0.0);
    let sides = crate::style::sides();
    let pred = move |r: [f32; 4]| map((r[2] - sides).clamp(0.0, max_w));
    let hit = rune::memo::layout_with("timeline-area", pred).or_else(|| match s.timeline_frame() {
        Some(frame) => rune::memo::layout_with(frame, pred),
        None => rune::memo::layout_with(&format!("scroll-{session}"), pred),
    });
    (max_w, hit)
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
    let t = Trigger {
        title: opencode_i18n::t!("ui.tool.read").into(),
        subtitle: sum.input.path().map(|x| file_name(x).to_owned()),
        args: read_args_summary(sum),
        ..Default::default()
    };
    let mut out = still(trigger(s, p, cx, c, d, t, Press::None, None));
    if *c.status == opencode_kit::model::ToolStatus::Completed && !sum.loaded().is_empty() {
        let loaded: Vec<&str> = sum.loaded().iter().map(|x| super::session_relative(s, cx.session, x)).collect();
        out = out.gap(crate::style::ROW_GAP).child(loaded_item(s, p, opencode_i18n::t!("ui.tool.loaded"), &[(loaded.join(", "), false)], None).w_full());
    }
    out
}

/// Plain reads in a row of the group: "Read a.ts offset=11 limit=20, b.ts" on one line, which a
/// press wraps whole when it doesn't fit (`CurrentReadToolGroup`).
pub fn read_group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call]) -> El {
    read_group_in(s, p, cx, calls, 0.0)
}

#[inline(never)]
fn format_read_group_list(p: &Pal, calls: &[Call]) -> (String, Vec<Span>, f32) {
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
            args.push(Span::new(at, list.len()).color(p.muted));
        }
    }
    let title_w = rune::text::measure(opencode_i18n::t!("ui.tool.read"), &[], UI, None).0;
    let needed_base = title_w + 8.0 + rune::text::measure(&list, &[], UI, None).0;
    (list, args, needed_base)
}

#[inline(never)]
fn read_group_row_face(p: &Pal, first_id: &str, title: El, list: String, args: Vec<Span>, flags: [bool; 2]) -> El {
    let [open, long] = flags;
    let words = text(list).key("subtitle").font(if open { UI.lh(20.0) } else { UI }).color(p.text).spans(args);
    let words = if open { words.wrap() } else { words.truncate_fade() };
    let r = row().key(format!("tool-{first_id}")).min_h(28.0).gap(8.0).hover_group_focus().hover_motion(HOVER_FADE, HOVER_FADE)
        .child(row().h(if open { 20.0 } else { 28.0 }).center_y().child(title))
        .child(row().shrink().min_w(0.0).center_y().child(readable(p, words).shrink().min_w(0.0)));
    let r = if open { r.items_start().py(4.0) } else { r.center_y() };
    if long {
        // The group's arrow turns to the line's start right to left (`message-part.css:1864`).
        let a = el().key("arrow").w(16.0).h(20.0).center().child(arrow(p, open).mirror_in_rtl());
        r.child(if open || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) })
            .role("button").label_static(opencode_i18n::t!("ui.tool.read")).expanded(open)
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
    let k = super::key(first.id);
    let open = long && s.expanded().contains(&k);
    let title = if pending { crate::working::shimmer(s, p, opencode_i18n::t!("ui.tool.read"), UI).key("title") } else { text(opencode_i18n::t!("ui.tool.read")).key("title").font(UI).color(p.muted) };
    let mut r = read_group_row_face(p, first.id, title, list, args, [open, long]);
    if long {
        r = r.on_press(crate::disclosure::toggle::<S>(k, format!("tool-{}", first.id)));
    }
    read_group_finish(r, code_act, open)
}

pub(super) fn read_args_summary(sum: &opencode_kit::model::ToolSummary) -> Vec<String> {
    [("offset", sum.input.offset()), ("limit", sum.input.limit())]
        .into_iter()
        .filter_map(|(k, v)| v.map(|n| format!("{k}={n}")))
        .collect()
}

/// List, Glob and Grep: the tool, the directory it looked in, its pattern and how many it
/// found. Desktop's grouped row is a trigger alone; this one opens to what the search returned,
/// as Desktop's separate-mode renderer does, an intentional Rune design.
pub fn search<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    // A search shows what was searched and how many matches it found, never the raw list it
    // returned, so it has nothing to open (`timeline-next/tools/explore.tsx`, `SearchItem`).
    let d = Display::of(s, cx, c, false);
    let sum = c.summary();
    let (title, count) = match c.name {
        "list" => (opencode_i18n::t!("ui.tool.list"), None),
        "glob" => (opencode_i18n::t!("ui.tool.glob"), sum.meta_count()),
        _ => (opencode_i18n::t!("ui.tool.grep"), sum.meta_matches()),
    };
    let mut args = Vec::new();
    if c.name != "list" {
        args.extend(sum.input.pattern().filter(|x| !x.is_empty()).map(|x| format!("pattern={x}")));
    }
    if c.name == "grep" {
        args.extend(sum.include().map(|x| format!("include={x}")));
    }
    let tag = count.filter(|n| *n > 0).map(|n| (opencode_i18n::plural!("ui.messagePart.context.matchCount", n), false));
    let searched = sum.input.path().or_else(|| s.session_directory(cx.session)).unwrap_or("/");
    let t = Trigger { title: title.into(), subtitle: directory(s, cx.session, searched), args, tag, ..Default::default() };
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
    el().key("words").shrink().min_w(0.0).radius(4.0).role("link").label(url.to_owned()).help(url.to_owned())
        .focus_default(p).hover_group_focus().hover_motion(INSTANT, INSTANT)
        .child(text(super::plain::one_line(url)).font(UI).color(p.text).truncate_fade())
        .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.text).group_opacity(0.4, 1.0))
}

/// `.webfetch-link` in New timeline (`timeline-next.css:195-210`): `text-base` ink with a faint
/// 40% underline that brightens to full ink on hover, and no external arrow icon.
fn webfetch_link<S: TimelineHost>(p: &Pal, url: &str) -> El {
    let to = url.to_owned();
    webfetch_link_face(p, url).on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); s.open_link(&to, tx); })
}

#[inline(never)]
fn search_link_face(p: &Pal, url: &str) -> El {
    let words = el().key("words").shrink().min_w(0.0)
        .child(text(url.to_owned()).font(UI).color(p.accent).truncate_fade())
        .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.accent).group_opacity(0.0, 1.0));
    row().gap(8.0).center_y().shrink().min_w(0.0).radius(4.0).role("link").label(url.to_owned()).help(url.to_owned())
        .focus_default(p).hover_group_focus().hover_motion(INSTANT, INSTANT)
        .child(words)
        .child(icon(&rune_theme_opencode::icons::OUTLINE_SQUARE_ARROW, 16.0).key("out").color(p.accent).group_opacity(0.0, 1.0))
}

/// A search result URL that opens in the browser (`ExaOutput`): accent text, underlined under
/// the pointer, with the way-out icon then too.
fn link<S: TimelineHost>(p: &Pal, url: &str) -> El {
    let to = url.to_owned();
    search_link_face(p, url).on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); s.open_link(&to, tx); })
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
        let more_key = sub_key(c.id, "more");
        let all = s.expanded().contains(&more_key);
        let shown = if all || links.len() <= LINKS { links.len() } else { LINKS };
        let link_els: Vec<El> = links.iter().take(shown).map(|u| link::<S>(p, u)).collect();
        let more_btn = (shown < links.len()).then(|| {
            websearch_more_face(p, links.len() - shown).on_press(crate::disclosure::toggle::<S>(more_key, format!("tool-{}", c.id)))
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
    el().key("more").role("button").label(more.clone()).radius(4.0).focus_default(p).hover_group_focus()
        .child(text(more).font(UI).color(p.faint).group_color(p.muted))
        .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.muted).group_opacity(0.0, 1.0))
}

#[inline(never)]
fn websearch_links_list(link_els: Vec<El>, more_btn: Option<El>) -> El {
    let mut list = col().key("links").w_full().gap(8.0);
    for (n, link_el) in link_els.into_iter().enumerate() {
        list = list.child(row().key(format!("link-{n}")).w_full().child(link_el));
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
    let r = row().key(format!("tool-{first_id}")).w_full().h(28.0).center_y().child(title.key("title"));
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
    (before.trim(), after.replace("{{count}}", &count.to_string()))
}

#[inline(never)]
fn skill_group_frame(first_id: &str, item: El, badge: Option<El>, code_act: Option<El>) -> El {
    if badge.is_none() && code_act.is_none() {
        return item.w_full().key(format!("tool-{first_id}"));
    }
    let left = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).child(item).children(badge);
    let r = row().key(format!("tool-{first_id}")).w_full().min_h(28.0).gap(6.0).center_y().child(left);
    match code_act {
        Some(act) => still(r.justify_between().child(row().key("actions").gap(2.0).center_y().child(act))),
        None => r,
    }
}

pub fn skill_group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call]) -> El {
    let Some(first) = calls.first() else { return col() };
    let code_act = shared_execute_code_action(s, p, cx.session, calls);
    let names: Vec<(String, bool)> = calls.iter().filter_map(|c| skill_name(c).map(|n| (n.to_owned(), busy(c.status, cx.live)))).collect();
    if names.is_empty() {
        let d = Display::of(s, cx, first, false);
        let title = if d.busy() { crate::working::shimmer(s, p, opencode_i18n::t!("ui.tool.skill"), UI) } else { text(opencode_i18n::t!("ui.tool.skill")).font(UI).color(p.muted) };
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
        .child(text(label.to_owned()).font(UI).color(p.muted))
        .child(value)
        .children(kind.map(|k| text(k.to_owned()).font(UI).color(p.muted).ml(-2.0)))
}

#[inline(never)]
fn loaded_item_static(p: &Pal, values: &[(String, bool)]) -> El {
    let joined = values.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>().join(", ");
    readable(p, text(joined).key("value").font(UI).color(p.text).truncate_fade()).shrink().min_w(0.0)
}

/// "Loaded {values} {kind}": Desktop's `tool-loaded-item`, a value that is still loading
/// shimmering.
pub(super) fn loaded_item<S: TimelineHost>(s: &S, p: &Pal, label: &str, values: &[(String, bool)], kind: Option<&str>) -> El {
    let value = if values.iter().any(|v| v.1) {
        let mut r = row().key("value").shrink().min_w(0.0).center_y();
        for (i, (v, loading)) in values.iter().enumerate() {
            r = r.child(if *loading { crate::working::shimmer(s, p, v, UI) } else { text(v.clone()).font(UI).color(p.text) });
            if i + 1 < values.len() { r = r.child(text(", ").font(UI).color(p.text)); }
        }
        r
    } else {
        loaded_item_static(p, values)
    };
    loaded_item_frame(p, label, value, kind)
}

/// Fallback title for ACP passthrough parent tools when `metadata.title` is absent.
fn acp_parent_fallback_title(name: &str) -> &'static str {
    match name {
        "invoke_subagent" => "Launch subagent",
        "manage_subagents" => "Manage subagents",
        "manage_task" => "Manage task",
        _ => "Tool",
    }
}

/// Whether `c` is an ACP passthrough parent tool, gated strictly on the dedicated
/// `metadata.acpBackend` marker so non-ACP plugin tools (even with `metadata.title`) stay on the
/// generic renderer.
pub(super) fn is_acp_parent_tool(c: &Call) -> bool {
    matches!(c.name, "invoke_subagent" | "manage_subagents" | "manage_task")
        && c.summary().is_acp_backend()
}

/// Collapsed trigger title for ACP passthrough parent tools (`invoke_subagent`,
/// `manage_subagents`, `manage_task`): uses the backend's `metadata.title` when present.
pub(super) fn acp_parent_title(c: &Call) -> String {
    c.summary()
        .meta_title()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| acp_parent_fallback_title(c.name).to_owned())
}

/// O(1) bounded inline trigger args for ACP passthrough parent tools (`model=` / `workspace=`
/// when non-`inherit`), read strictly from exact-key pre-scanned `ToolSummary` fields (covering
/// both `input` and late-arriving `metadata.acpInput`) so collapsed rows (including collapsed
/// error cards) never materialize raw JSON or copy arbitrarily long strings.
pub(super) fn acp_parent_args(c: &Call) -> Vec<String> {
    if c.name != "invoke_subagent" {
        return Vec::new();
    }
    let sum = c.summary();
    let (in_model, in_ws) = sum
        .input
        .custom()
        .map_or((None, None), |ci| (ci.acp_model.as_deref(), ci.acp_workspace.as_deref()));
    let mut out = Vec::with_capacity(2);
    if let Some(m) = in_model.or_else(|| sum.acp_meta_model()) {
        out.push(m.to_owned());
    }
    if let Some(w) = in_ws.or_else(|| sum.acp_meta_workspace()) {
        out.push(w.to_owned());
    }
    out
}

/// O(1) check for whether an ACP passthrough parent tool has details or output to expand,
/// backed solely by pre-extracted `ToolSummary` flags (never parses input or builds body text).
pub(super) fn acp_parent_expandable(c: &Call) -> bool {
    let sum = c.summary();
    sum.has_clean_output() || super::output_len(c) > 0 || sum.has_acp_detail()
}

/// Lazily formats the input detail section (`prompt`, `conversationIds`, or `input`) for an
/// expanded ACP passthrough parent tool or its failed error card.
pub(super) fn acp_parent_detail_text(c: &Call) -> Option<String> {
    let input = c.payload.input();
    let meta = c.payload.metadata();
    let acp_input = meta.get("acpInput");
    let field = |k: &str| {
        input
            .get(k)
            .filter(|v| !v.is_null())
            .or_else(|| acp_input.and_then(|m| m.get(k)).filter(|v| !v.is_null()))
    };
    match c.name {
        "invoke_subagent" => {
            let mut header: Vec<String> = Vec::new();
            for key in ["model", "workspace"] {
                if let Some(v) = [input.get(key), acp_input.and_then(|m| m.get(key))]
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .map(opencode_kit::model::trim_acp_arg)
                    .find(|s| !s.is_empty() && *s != "inherit")
                {
                    header.push(format!("{key}={v}"));
                }
            }
            let prompt = field("prompt")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (header.is_empty(), prompt) {
                (false, Some(p)) => Some(format!("{}\n\n{p}", header.join(" · "))),
                (false, None) => Some(header.join(" · ")),
                (true, Some(p)) => Some(p.to_owned()),
                (true, None) => None,
            }
        }
        "manage_subagents" => field("conversationIds")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|id| format!("- {id}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.is_empty()),
        "manage_task" => field("input").and_then(|v| match v.as_str() {
            Some(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }
            None => serde_json::to_string_pretty(v).ok().filter(|s| !s.trim().is_empty()),
        }),
        _ => None,
    }
}

/// Formats the expanded detail and result sections for an ACP passthrough parent tool
/// (`invoke_subagent`, `manage_subagents`, `manage_task`).
pub(super) fn acp_parent_body_text(c: &Call) -> String {
    let detail = acp_parent_detail_text(c);
    let raw_out = output(c);
    let out_clean = super::plain::clean(&raw_out);
    let out_trimmed = out_clean.trim();
    match (detail.as_deref(), (!out_trimmed.is_empty()).then_some(out_trimmed)) {
        (Some(d), Some(o)) => format!("{d}\n\n---\n\n{o}"),
        (Some(d), None) => d.to_owned(),
        (None, Some(o)) => o.to_owned(),
        (None, None) => String::new(),
    }
}

/// ACP passthrough parent tools (`invoke_subagent`, `manage_subagents`, `manage_task`):
/// collapsed shows the backend's `metadata.title`, expanded shows the prompt/details and output.
pub fn acp_parent<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let opens = acp_parent_expandable(c);
    let d = Display::of(s, cx, c, opens);
    let sum = c.summary();
    let has_meta_title = sum.meta_title().is_some_and(|t| !t.trim().is_empty());
    let subtitle = (!has_meta_title).then(|| sum.generic_subtitle().map(str::to_owned)).flatten();
    let t = Trigger { title: acp_parent_title(c).into(), subtitle, args: acp_parent_args(c), ..Default::default() };
    let press = if opens { Press::Toggle(super::key(c.id)) } else { Press::None };
    disclosure(s, trigger(s, p, cx, c, d, t, press, None), d, || {
        let text = acp_parent_body_text(c);
        body(
            super::console::capped(super::console::output_view::<S>(p, cx.session, c.id, &text, false)),
            true,
            4.0,
        )
    })
}

/// Any other tool, an MCP server's: "Called `tool`", the first of its description, query, URL,
/// path, pattern or name, and up to three more of its plain inputs.
pub fn generic<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let sum = c.summary();
    let subtitle = sum.generic_subtitle().map(str::to_owned);
    let args = sum
        .input
        .custom()
        .map(|ci| ci.generic_args.iter().map(ToString::to_string).collect())
        .unwrap_or_default();
    let t = Trigger { title: opencode_i18n::t!("ui.basicTool.called", tool = c.name).into(), subtitle, args, ..Default::default() };
    still(trigger(s, p, cx, c, d, t, Press::None, None))
}
