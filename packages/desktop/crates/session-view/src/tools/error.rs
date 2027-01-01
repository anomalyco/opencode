//! A failed call: Desktop's `ToolErrorCard`. Shut, a 24 pt trigger with the tool's name,
//! what it was working on, a Failed tag and an arrow; open, the whole
//! error and a Copy error button, with a subtitle the trigger had to cut moved above it.

use rune::{El, col, el, row, text};

use super::{Call, file_name, files_count, relative};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{TOOL_CODE, UI, arrow, readable};

/// The card of failed call `c` in session `session`, among a turn's rows: its 24 pt trigger
/// (`tool-error-card.css`) in a 28 pt line, the rest of the 12 pt between Desktop's tool rows
/// over the 8 these rows keep.
pub fn card<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call) -> El {
    card_with(s, p, session, c, super::default_open(s, c), 28.0)
}

/// The card of failed call `c`, open until pressed when `default_open`, its trigger's line
/// `line_h` tall: 24 under a shell command, as Desktop's card sits right under its console.
pub fn card_with<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call, default_open: bool, line_h: f32) -> El {
    card_in(s, p, session, c, default_open, line_h, 0.0)
}

#[inline]
pub(super) fn card_in<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call, default_open: bool, line_h: f32, inset: f32) -> El {
    card_in_ops(s, p, session, c, default_open, line_h, inset)
}

#[inline(never)]
fn card_in_ops(s: &dyn ops::ErrorOps, p: &Pal, session: &str, c: &Call<'_>, default_open: bool, line_h: f32, inset: f32) -> El {
    let k = super::key(c.id);
    let open = s.is_open(&k, default_open);
    // A fold springing shut keeps its body mounted under the row's clip until it lands.
    let shutting = !open && s.is_shutting(&k);
    let id = format!("tool-{}", c.id);
    let title = name(c);
    let shell = matches!(c.name, "shell" | "bash");
    let sub_font = if shell { TOOL_CODE } else { UI.features("\"tnum\"") };
    let sub = subtitle(s, session, c);
    let code = s.source_execute_code_action(p, session, c);
    // Measured as the shut row lays it out: a subtitle it can't show whole moves into the body.
    let clipped = sub.as_deref().is_some_and(|t| {
        t.contains('\n') || {
            let action = if code.is_some() { 26.0 } else { 0.0 };
            let needed = inset + trigger_width(title, Some(t), sub_font) + super::codemode::repeat_width(c.summary().repeat_count()) + action;
            s.column_below(session, needed)
        }
    });
    // A failed call reads like the other rows (`timeline-next/tools/error-card.tsx`,
    // `basic-tool.css:229`): the tool muted, its subject bright, then a Failed tag, 6 apart.
    let mut words = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).child(text(title).key("title").font(UI).color(p.muted));
    if let Some(t) = sub.as_deref().filter(|_| !(open && clipped)) {
        let sub_el = readable(p, text(t.lines().next().unwrap_or("")).key("subtitle").font(sub_font).color(p.text).truncate_fade()).shrink().min_w(0.0);
        words = words.child(if shell { crate::style::align_baseline(sub_el, UI, sub_font) } else { sub_el });
    }
    let repeat = c.summary().repeat_count();
    if let Some(badge) = super::codemode::repeat_badge(p, repeat) {
        words = words.child(badge);
    }
    let inner = c.summary().from_execute() && !c.is_script_error();
    let mark = if inner {
        rune::icon(&rune_theme_opencode::icons::OUTLINE_HEXAGONAL_WARNING, 14.0).color(p.danger)
    } else {
        crate::activity::tag(p, opencode_i18n::t!("ui.toolErrorCard.failed"), true)
    };
    words = words.child(mark.key("failed"));
    let mut a11y_label = opencode_i18n::t!("rune.tool.failed", tool = title);
    if let Some(first) = sub.as_deref().and_then(|t| t.lines().next()).map(str::trim).filter(|s| !s.is_empty()) {
        a11y_label.push(' ');
        a11y_label.push_str(first);
    }
    if let Some(rep) = super::codemode::repeat_label(repeat) {
        a11y_label.push(' ');
        a11y_label.push_str(&rep);
    }
    let button = row()
        .key(id.as_str())
        .h(24.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .role("button")
        .label(a11y_label)
        .expanded(open)
        .radius(4.0)
        .focus_default(p);
    let (toggle_k, toggle_id, body_keys) = if open || shutting {
        (k.clone(), id.clone(), Some((k, id)))
    } else {
        (k, id, None)
    };
    let button = s
        .attach_toggle(button, toggle_k, default_open, toggle_id)
        .child(words)
        .child(el().key("arrow").size(14.0, 14.0).ml(6.0).center().child(arrow(p, open).color(p.faint)));
    let actions: Vec<El> = code
        .into_iter()
        .chain(s.tool_row_action(p, session, c))
        .collect();
    let line = super::action_line(row().key("line").w_full().min_h(line_h).gap(2.0).center_y(), button, actions);
    // Its Copy fades in and out over 0.15 s ease (`tool-error-card.css:132-140`).
    let card = col().key("error-card").w_full().hover_group_focus().hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE).child(line);
    // A fold springing shut still builds its body: it stays painted under the row's clip until
    // the fold lands, and the wrapper below takes its height away on the press frame.
    let Some((k, id)) = body_keys else {
        return card;
    };
    let raw = c.summary().error().unwrap_or("");
    let cleaned = raw.trim_start().strip_prefix("Error:").unwrap_or(raw).trim();
    let copy_key = format!("copy-tool-{}-error", c.id);
    let copy = crate::style::hover_reveal(s.copy_button(p, copy_key, cleaned.to_owned()));
    // `tool-error-card.css:151-172`: a selection in the content is state-bg-danger under text-base,
    // the window active or not.
    let picked = rune::SelectionStyle::new(p.danger_bg).ink(p.text).inactive(p.danger_bg, Some(p.text));
    // `error-details-text` (`packages/ui/src/components/error-details.tsx:7`, `error-details.css:26`,
    // `opencode#65785`): click-focusable for keyboard scrolling (`tab_index(-1)`), no focus ring.
    let mut content = col()
        .key("error")
        .w_full()
        .pr(40.0)
        .focusable(true)
        .tab_index(-1)
        .no_focus_ring()
        .role("group")
        .label_static(opencode_i18n::t!("ui.tool.execute.error"));
    if let Some(t) = sub.filter(|_| clipped) {
        // `tool-error-card-subtitle`: a plain `overflow-y: auto` box's bar (`tool-error-card.css:117-122`).
        let full = col().w_full().max_h(super::console::MAX_H).mb(4.0);
        let words = readable(p, text(t).font(if shell { TOOL_CODE } else { UI.lh(20.0) }).color(p.muted).wrap_anywhere()).selection_style(picked).w_full();
        content = content.child(s.scroll_subtitle(p, full, words));
    }
    let report = if c.summary().from_execute() {
        s.execute_error_report(p, cleaned)
    } else {
        readable(p, text(cleaned).font(UI.lh(20.0)).color(p.danger).wrap_anywhere()).selection_style(picked).w_full()
    };
    content = content.child(report).child(copy.pin(None, Some(0.0), Some(0.0), None));
    // The error hangs from the nested line like any other row's content; clicking the rail collapses it.
    let body = s.reveal_body(p, content, k, default_open, id);
    // Shutting, the error's height drops now so its row springs at once, its words still
    // painted under the row's clip until the fold lands.
    card.child(crate::disclosure::body_slot(body, shutting))
}

/// The trigger alone: name, optional subtitle, Failed badge and arrow, each 6 pt apart.
fn trigger_width(title: &str, sub: Option<&str>, font: rune::TextStyle) -> f32 {
    let name = rune::text::measure(title, &[], UI, None).0;
    let subject = sub.map_or(0.0, |text| rune::text::measure(text, &[], font, None).0 + 6.0);
    name + subject + 6.0 + crate::activity::tag_width(opencode_i18n::t!("ui.toolErrorCard.failed")) + 6.0 + 14.0
}

mod ops {
    use rune::El;

    use super::Call;
    use crate::TimelineHost;
    use crate::palette::Pal;

    pub(super) trait ErrorOps: 'static {
        fn session_directory(&self, session: &str) -> Option<&str>;
        fn is_open(&self, key: &str, default_open: bool) -> bool;
        fn is_shutting(&self, key: &str) -> bool;
        fn source_execute_code_action(&self, p: &Pal, session: &str, c: &Call<'_>) -> Option<El>;
        fn column_below(&self, session: &str, needed: f32) -> bool;
        fn attach_toggle(&self, btn: El, key: String, default_open: bool, id: String) -> El;
        fn tool_row_action(&self, p: &Pal, session: &str, c: &Call<'_>) -> Option<El>;
        fn copy_button(&self, p: &Pal, copy_key: String, cleaned: String) -> El;
        fn scroll_subtitle(&self, p: &Pal, full: El, words: El) -> El;
        fn execute_error_report(&self, p: &Pal, cleaned: &str) -> El;
        fn reveal_body(&self, p: &Pal, content: El, key: String, default_open: bool, id: String) -> El;
    }

    const _: Option<&dyn ErrorOps> = None;

    impl<S: TimelineHost> ErrorOps for S {
        fn session_directory(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_directory(self, session) }
        fn is_open(&self, key: &str, default_open: bool) -> bool { crate::disclosure::is_open(self, key, default_open) }
        fn is_shutting(&self, key: &str) -> bool { crate::disclosure::is_shutting(self, key) }
        fn source_execute_code_action(&self, p: &Pal, session: &str, c: &Call<'_>) -> Option<El> { super::super::source_execute_code_action(self, p, session, c) }
        fn column_below(&self, session: &str, needed: f32) -> bool { super::super::lists::column_below(self, session, needed) }
        fn attach_toggle(&self, btn: El, key: String, default_open: bool, id: String) -> El { btn.on_press(crate::disclosure::set::<S>(key, default_open, id)) }
        fn tool_row_action(&self, p: &Pal, session: &str, c: &Call<'_>) -> Option<El> { <S as TimelineHost>::tool_row_action(self, p, session, c) }
        fn copy_button(&self, p: &Pal, copy_key: String, cleaned: String) -> El {
            let glyph = crate::copied::glyph_of(self, &copy_key, 16.0, p.text, &rune_theme_opencode::icons::COPY);
            let copied = crate::copied::is_copied(self, &copy_key);
            crate::copied::icon_button::<S>(p, "copy", copy_key, copied, opencode_i18n::t!("ui.toolErrorCard.copyError"), false, glyph, cleaned)
        }
        fn scroll_subtitle(&self, p: &Pal, full: El, words: El) -> El { crate::scroller::scroller("subtitle-full").build::<S>(p, full, words) }
        fn execute_error_report(&self, p: &Pal, cleaned: &str) -> El { super::super::execute::error_report::<S>(p, cleaned) }
        fn reveal_body(&self, p: &Pal, content: El, key: String, default_open: bool, id: String) -> El {
            crate::disclosure::reveal(<S as TimelineHost>::knobs(self), crate::style::nested_collapsible(p, crate::style::NESTED_GAP, content, crate::disclosure::collapse::<S>(key, default_open, id)))
        }
    }
}

#[inline(never)]
fn shut_width_ops(s: &dyn ops::ErrorOps, session: &str, c: &Call<'_>) -> f32 {
    let sub = subtitle(s, session, c);
    let font = if matches!(c.name, "shell" | "bash") { TOOL_CODE } else { UI.features("\"tnum\"") };
    trigger_width(name(c), sub.as_deref().map(|t| t.lines().next().unwrap_or("")), font)
}

/// A failed command's card shares its width with the command above it.
#[inline]
pub fn shut_width<S: TimelineHost>(s: &S, session: &str, c: &Call) -> f32 {
    shut_width_ops(s, session, c)
}

/// The tool's name, as its trigger says it.
fn name<'a>(c: &Call<'a>) -> &'a str {
    if c.is_script_error() {
        return opencode_i18n::t!("ui.timeline.script.title");
    }
    match c.name {
        // Named by what they did rather than the provider (`error-card.tsx`'s `titles`).
        "websearch" => opencode_i18n::t!("ui.tool.searchWeb"),
        "webfetch" => opencode_i18n::t!("ui.tool.fetch"),
        "multiedit" => crate::turns::tool_title("edit"),
        other => crate::turns::tool_title(other),
    }
}

/// What the call was working on, as its own trigger's subtitle says it (`toolErrorSubtitle`),
/// whole: the trigger shows its first line.
#[inline(never)]
fn subtitle(s: &dyn ops::ErrorOps, session: &str, c: &Call<'_>) -> Option<String> {
    let sum = c.summary();
    fn non_empty(v: Option<&str>) -> Option<&str> { v.filter(|x| !x.is_empty()) }
    let text = match c.name {
        "shell" | "bash" => sum.command()?.to_owned(),
        "read" | "edit" | "multiedit" | "write" => file_name(sum.input.path()?).to_owned(),
        "list" | "glob" | "grep" => {
            let path = sum.input.path().unwrap_or_else(|| s.session_directory(session).unwrap_or("/"));
            let rel = relative(path, s.session_directory(session));
            if rel.is_empty() { "/".to_owned() } else { rel.to_owned() }
        }
        "webfetch" => non_empty(sum.input.url())?.to_owned(),
        "websearch" => sum.query()?.to_owned(),
        "skill" => super::lists::skill_name(c)?.to_owned(),
        "patch" | "apply_patch" => {
            let n = sum.files_len().unwrap_or(0);
            if n == 0 {
                return None;
            }
            files_count(n)
        }
        "question" => match sum.input.questions_len().unwrap_or(0) {
            0 => return None,
            n => format!("{n} {}", opencode_i18n::plural_text(opencode_i18n::plural_key!("ui.common.question"), n as u64)),
        },
        "subagent" | "task" => non_empty(sum.input.description())?.to_owned(),
        "generate_text" | "generate_image" | "generate_video" | "generate_speech" => {
            non_empty(sum.input.prompt_title_line())?.to_owned()
        }
        "classify" => super::generate::classify_subtitle(c)?,
        _ => return None,
    };
    Some(text).filter(|t| !t.is_empty())
}

/// The error's gist: what comes before its first ": ", capitalised, without the tool's own name
/// in front, its lines joined as the summary's `white-space: nowrap` joins them
/// (`tool-error-card.tsx:107`, `tool-error-card.css:37`); "Failed" when there's nothing.
pub fn summary(tool: &str, cleaned: &str) -> String {
    let tool = if tool == "bash" { "shell" } else { tool };
    let tail = cleaned.strip_prefix(tool).and_then(|s| s.strip_prefix(' ')).unwrap_or(cleaned);
    let head = super::plain::one_line(tail.split(": ").next().unwrap_or(""));
    let mut chars = head.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => opencode_i18n::t!("ui.toolErrorCard.failed").to_owned(),
    }
}
