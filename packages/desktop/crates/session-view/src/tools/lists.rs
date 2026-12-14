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

pub(crate) fn read_group_in<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call], inset: f32) -> El {
    let Some(first) = calls.first() else { return col() };
    let mut list = String::new();
    let mut args: Vec<Span> = Vec::new();
    for c in calls {
        let sum = c.summary();
        let Some(name) = sum.input.path().map(file_name).filter(|n| !n.is_empty()) else { continue };
        if !list.is_empty() {
            list.push_str(", ");
        }
        list.push_str(name);
        for a in read_args_summary(sum) {
            // Two spaces approximate the trigger's 6 pt gap before each argument.
            let at = list.len();
            list.push_str("  ");
            list.push_str(&a);
            args.push(Span::new(at, list.len()).color(p.muted));
        }
    }
    let code_act = shared_execute_code_action(s, p, cx.session, calls);
    let action_w = if code_act.is_some() { 26.0 } else { 0.0 };
    let pending = calls.iter().any(|c| busy(c.status, cx.live));
    let title_w = rune::text::measure(opencode_i18n::t!("ui.tool.read"), &[], UI, None).0;
    // Only show the disclosure if the words would clip without its arrow.
    let needed = inset + title_w + 8.0 + rune::text::measure(&list, &[], UI, None).0 + action_w;
    let long = column_below(s, cx.session, needed);
    let k = super::key(first.id);
    let open = long && s.expanded().contains(&k);
    let title = if pending { crate::working::shimmer(s, p, opencode_i18n::t!("ui.tool.read"), UI).key("title") } else { text(opencode_i18n::t!("ui.tool.read")).key("title").font(UI).color(p.muted) };
    let words = text(list).key("subtitle").font(if open { UI.lh(20.0) } else { UI }).color(p.text).spans(args);
    let words = if open { words.wrap() } else { words.truncate_fade() };
    let mut r = row()
        .key(format!("tool-{}", first.id))
        .min_h(28.0)
        .gap(8.0)
        .hover_group_focus()
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .child(row().h(if open { 20.0 } else { 28.0 }).center_y().child(title))
        .child(row().shrink().min_w(0.0).center_y().child(readable(p, words).shrink().min_w(0.0)));
    r = if open { r.items_start().py(4.0) } else { r.center_y() };
    if long {
        // The group's arrow turns to the line's start right to left (`message-part.css:1864`).
        let a = el().key("arrow").w(16.0).h(20.0).center().child(arrow(p, open).mirror_in_rtl());
        r = r
            .child(if open || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) })
            .role("button")
            .label_static(opencode_i18n::t!("ui.tool.read"))
            .expanded(open)
            .radius(4.0)
            .cursor(rune::Cursor::Pointer)
            .focus_default(p)
            .on_press(crate::disclosure::toggle::<S>(k, format!("tool-{}", first.id)));
    }
    match code_act {
        Some(act) => {
            let line = row()
                .key("line")
                .w_full()
                .min_h(28.0)
                .gap(2.0)
                .justify_between()
                .child(r.shrink().min_w(0.0))
                .child(row().key("actions").h(28.0).gap(2.0).center_y().child(act));
            still(if open { line.items_start() } else { line.center_y() })
        }
        None => r.w_full(),
    }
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

/// `.webfetch-link` in New timeline (`timeline-next.css:195-210`): `text-base` ink with a faint
/// 40% underline that brightens to full ink on hover, and no external arrow icon.
fn webfetch_link<S: TimelineHost>(p: &Pal, url: &str) -> El {
    let to = url.to_owned();
    el().key("words")
        .shrink()
        .min_w(0.0)
        .radius(4.0)
        .role("link")
        .label(url.to_owned())
        .help(url.to_owned())
        .focus_default(p)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.open_link(&to, tx);
        })
        .child(text(super::plain::one_line(url)).font(UI).color(p.text).truncate_fade())
        .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.text).group_opacity(0.4, 1.0))
}

/// A search result URL that opens in the browser (`ExaOutput`): accent text, underlined under
/// the pointer, with the way-out icon then too.
fn link<S: TimelineHost>(p: &Pal, url: &str) -> El {
    let to = url.to_owned();
    let words = el()
        .key("words")
        .shrink()
        .min_w(0.0)
        .child(text(url.to_owned()).font(UI).color(p.accent).truncate_fade())
        .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.accent).group_opacity(0.0, 1.0));
    row()
        .gap(8.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .radius(4.0)
        .role("link")
        .label(url.to_owned())
        .help(url.to_owned())
        .focus_default(p)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.open_link(&to, tx);
        })
        .child(words)
        .child(icon(&rune_theme_opencode::icons::OUTLINE_SQUARE_ARROW, 16.0).key("out").color(p.accent).group_opacity(0.0, 1.0))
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
        let mut links: Vec<&str> = Vec::new();
        for r in super::plain::urls(&out) {
            if !links.contains(&&out[r.clone()]) {
                links.push(&out[r]);
            }
        }
        let more_key = sub_key(c.id, "more");
        let all = s.expanded().contains(&more_key);
        let shown = if all || links.len() <= LINKS { links.len() } else { LINKS };
        let mut list = col().key("links").w_full().gap(8.0);
        for (n, u) in links.iter().take(shown).enumerate() {
            list = list.child(row().key(format!("link-{n}")).w_full().child(link::<S>(p, u)));
        }
        if shown < links.len() {
            let more = opencode_i18n::plural!("ui.common.moreCount", links.len() - shown);
            let words = el()
                .key("more")
                .role("button")
                .label(more.clone())
                .radius(4.0)
                .focus_default(p)
                .hover_group_focus()
                .on_press(crate::disclosure::toggle::<S>(more_key, format!("tool-{}", c.id)))
                .child(text(more.clone()).font(UI).color(p.faint).group_color(p.muted))
                .child(el().key("underline").pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(p.muted).group_opacity(0.0, 1.0));
            list = list.child(row().key("more-row").w_full().child(words));
        }
        body(list, true, 4.0)
    })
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

pub fn skill_group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call]) -> El {
    let Some(first) = calls.first() else { return col() };
    let code_act = shared_execute_code_action(s, p, cx.session, calls);
    let names: Vec<(String, bool)> = calls.iter().filter_map(|c| skill_name(c).map(|n| (n.to_owned(), busy(c.status, cx.live)))).collect();
    if names.is_empty() {
        let d = Display::of(s, cx, first, false);
        let title = if d.busy() { crate::working::shimmer(s, p, opencode_i18n::t!("ui.tool.skill"), UI) } else { text(opencode_i18n::t!("ui.tool.skill")).font(UI).color(p.muted) };
        let mut r = row().key(format!("tool-{}", first.id)).w_full().h(28.0).center_y().child(title.key("title"));
        if let Some(act) = code_act {
            r = r.justify_between().child(row().key("actions").gap(2.0).center_y().child(act));
            return still(r);
        }
        return r;
    }
    // `ui.tool.loadedSkills` around its name: "Loaded" before it and "skill" or "skills" after.
    let template = opencode_i18n::plural_text(opencode_i18n::plural_key!("ui.tool.loadedSkills"), names.len() as u64);
    let (before, after) = template.split_once("{{name}}").unwrap_or((opencode_i18n::t!("ui.tool.loaded"), ""));
    let after = after.replace("{{count}}", &names.len().to_string());
    let item = loaded_item(s, p, before.trim(), &names, Some(after.trim()).filter(|a| !a.is_empty()));
    let repeat = (calls.len() == 1).then(|| first.summary().repeat_count()).flatten();
    let badge = super::codemode::repeat_badge(p, repeat);
    if badge.is_none() && code_act.is_none() {
        return item.w_full().key(format!("tool-{}", first.id));
    }
    let mut left = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).child(item);
    if let Some(b) = badge {
        left = left.child(b);
    }
    let mut r = row().key(format!("tool-{}", first.id)).w_full().min_h(28.0).gap(6.0).center_y().child(left);
    if let Some(act) = code_act {
        r = r.justify_between().child(row().key("actions").gap(2.0).center_y().child(act));
        return still(r);
    }
    r
}

/// A skill call's name: its metadata's, else what the model asked for.
pub fn skill_name<'a>(c: &Call<'a>) -> Option<&'a str> {
    c.summary().skill_name()
}

/// "Loaded {values} {kind}": Desktop's `tool-loaded-item`, a value that is still loading
/// shimmering.
pub(super) fn loaded_item<S: TimelineHost>(s: &S, p: &Pal, label: &str, values: &[(String, bool)], kind: Option<&str>) -> El {
    let value = if values.iter().any(|v| v.1) {
        let mut r = row().key("value").shrink().min_w(0.0).center_y();
        for (i, (v, loading)) in values.iter().enumerate() {
            r = r.child(if *loading { crate::working::shimmer(s, p, v, UI) } else { text(v.clone()).font(UI).color(p.text) });
            if i + 1 < values.len() {
                r = r.child(text(", ").font(UI).color(p.text));
            }
        }
        r
    } else {
        let joined = values.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>().join(", ");
        readable(p, text(joined).key("value").font(UI).color(p.text).truncate_fade()).shrink().min_w(0.0)
    };
    row()
        .key("loaded")
        .shrink()
        .min_w(0.0)
        .min_h(28.0)
        .gap(6.0)
        .center_y()
        .child(text(label.to_owned()).font(UI).color(p.muted))
        .child(value)
        .children(kind.map(|k| text(k.to_owned()).font(UI).color(p.muted).ml(-2.0)))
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
