//! Option collection, filtering, and row-label helpers for the font combo picker.

use std::ops::Range;

use opencode_i18n::t;
use opencode_search::case_fold::LowerQuery;
use opencode_ui::popover;

use crate::Settings;
use crate::types::{CODE_FONTS, TERMINAL_FONTS, UI_FONTS, matches_font_name, sanitize_font_name};

use super::machine::FontKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OptionGroup {
    BuiltIn,
    Monospace,
    System,
}

#[derive(Clone, Copy)]
pub(super) struct FontOption {
    pub(super) id: &'static str,
    pub(super) group: OptionGroup,
    pub(super) is_default: bool,
    pub(super) is_mono: bool,
}

pub(super) fn option_key(kind: FontKind, id: &str) -> String {
    format!("{}{id}", kind.option_prefix())
}

pub(super) fn placeholder_for(kind: FontKind) -> &'static str {
    match kind {
        FontKind::Ui => UI_FONTS[0].name,
        FontKind::Code => CODE_FONTS[0].name,
        FontKind::Terminal => TERMINAL_FONTS[3],
    }
}

pub(super) fn label_for(kind: FontKind) -> &'static str {
    match kind {
        FontKind::Ui => t!("settings.general.row.uiFont.title"),
        FontKind::Code => t!("settings.general.row.font.title"),
        FontKind::Terminal => t!("settings.general.row.terminalFont.title"),
    }
}

pub(super) fn saved_text(st: &Settings, kind: FontKind) -> &str {
    match kind {
        FontKind::Ui => {
            if !st.ui_font_name.is_empty() {
                &st.ui_font_name
            } else if st.ui_font == 0 {
                ""
            } else {
                UI_FONTS[st.ui_font.min(UI_FONTS.len() - 1)].name
            }
        }
        FontKind::Code => {
            if !st.code_font_name.is_empty() {
                &st.code_font_name
            } else if st.code_font == 0 {
                ""
            } else {
                CODE_FONTS[st.code_font.min(CODE_FONTS.len() - 1)].name
            }
        }
        FontKind::Terminal => {
            if !st.terminal_font_name.is_empty() {
                &st.terminal_font_name
            } else if st.terminal_font == 3 {
                ""
            } else {
                TERMINAL_FONTS[st.terminal_font.min(TERMINAL_FONTS.len() - 1)]
            }
        }
    }
}

pub(super) fn saved_id(st: &Settings, kind: FontKind) -> &str {
    let raw = saved_text(st, kind);
    if raw.is_empty() { placeholder_for(kind) } else { raw }
}

fn is_builtin_preset(kind: FontKind, name: &str) -> bool {
    match kind {
        FontKind::Ui => UI_FONTS.iter().any(|f| matches_font_name(f.name, name)),
        FontKind::Code => CODE_FONTS.iter().any(|f| matches_font_name(f.name, name)),
        FontKind::Terminal => {
            TERMINAL_FONTS.iter().any(|f| matches_font_name(f, name))
                || matches_font_name("CommitMono", name)
        }
    }
}

pub(super) fn collect_options(kind: FontKind, query: &str) -> Vec<FontOption> {
    let trimmed = query.trim();
    let needle = (!trimmed.is_empty()).then(|| LowerQuery::new(trimmed));
    let keep = |name: &str| needle.as_ref().is_none_or(|q| q.matches(name));

    let mut out = Vec::new();
    match kind {
        FontKind::Ui => {
            for (i, f) in UI_FONTS.iter().enumerate() {
                if keep(f.name) {
                    out.push(FontOption {
                        id: f.name,
                        group: OptionGroup::BuiltIn,
                        is_default: i == 0,
                        is_mono: matches!(f.name, "OpenMono" | "Commit Mono"),
                    });
                }
            }
        }
        FontKind::Code => {
            for (i, f) in CODE_FONTS.iter().enumerate() {
                if keep(f.name) {
                    out.push(FontOption {
                        id: f.name,
                        group: OptionGroup::BuiltIn,
                        is_default: i == 0,
                        is_mono: true,
                    });
                }
            }
        }
        FontKind::Terminal => {
            // Default OpenMono (index 3) first, then the remaining presets.
            for (is_default, name) in [
                (true, TERMINAL_FONTS[3]),
                (false, TERMINAL_FONTS[0]),
                (false, TERMINAL_FONTS[1]),
                (false, TERMINAL_FONTS[2]),
            ] {
                if keep(name) {
                    out.push(FontOption {
                        id: name,
                        group: OptionGroup::BuiltIn,
                        is_default,
                        is_mono: true,
                    });
                }
            }
        }
    }

    if !rune::text::system_fonts_enabled() {
        return out;
    }

    let families = rune::text::installed_families();
    if families.is_empty() {
        return out;
    }

    match kind {
        FontKind::Ui => {
            for fam in families {
                let name = fam.name();
                if !is_builtin_preset(kind, name) && keep(name) {
                    out.push(FontOption {
                        id: name,
                        group: OptionGroup::System,
                        is_default: false,
                        is_mono: fam.monospace(),
                    });
                }
            }
        }
        FontKind::Code | FontKind::Terminal => {
            let mut non_mono = Vec::new();
            for fam in families {
                let name = fam.name();
                if is_builtin_preset(kind, name) || !keep(name) {
                    continue;
                }
                if fam.monospace() {
                    out.push(FontOption {
                        id: name,
                        group: OptionGroup::Monospace,
                        is_default: false,
                        is_mono: true,
                    });
                } else {
                    non_mono.push(name);
                }
            }
            for name in non_mono {
                out.push(FontOption {
                    id: name,
                    group: OptionGroup::System,
                    is_default: false,
                    is_mono: false,
                });
            }
        }
    }

    out
}

pub(super) fn find_exact_option(kind: FontKind, typed: &str) -> Option<&'static str> {
    let clean = sanitize_font_name(typed);
    if clean.is_empty() {
        return Some("");
    }
    collect_options(kind, "")
        .into_iter()
        .find(|opt| matches_font_name(opt.id, &clean))
        .map(|opt| opt.id)
}

pub(super) fn resolve_active_id(
    options: &[FontOption],
    explicit: Option<&str>,
    saved: &str,
    filter_query: Option<&str>,
) -> Option<&'static str> {
    if options.is_empty() {
        return None;
    }
    if let Some(id) = explicit
        && let Some(opt) = options.iter().find(|o| matches_font_name(o.id, id))
    {
        return Some(opt.id);
    }
    if let Some(query) = filter_query {
        // While filtering, do not auto-highlight a partial substring match so Enter keeps
        // arbitrary typed names (including substrings of installed families). Only highlight an
        // exact match until the user moves the highlight with the keyboard or pointer.
        let clean = sanitize_font_name(query);
        if clean.is_empty() {
            return None;
        }
        return options
            .iter()
            .find(|o| matches_font_name(o.id, &clean))
            .map(|o| o.id);
    }
    options
        .iter()
        .find(|o| matches_font_name(o.id, saved))
        .map(|o| o.id)
}

pub(super) fn match_range(label: &str, query: &str) -> Option<Range<usize>> {
    let needle = query.trim();
    if needle.is_empty() {
        return None;
    }
    if label.is_ascii() && needle.is_ascii() {
        let pos = label
            .as_bytes()
            .windows(needle.len())
            .position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))?;
        return Some(pos..pos + needle.len());
    }
    let lower_label = label.to_lowercase();
    if lower_label.len() != label.len() {
        return None;
    }
    let lower_needle = needle.to_lowercase();
    let pos = lower_label.find(&lower_needle)?;
    let end = pos + lower_needle.len();
    (end <= label.len() && label.is_char_boundary(pos) && label.is_char_boundary(end))
        .then_some(pos..end)
}

pub(super) fn group_title(kind: FontKind, group: OptionGroup) -> &'static str {
    match group {
        OptionGroup::BuiltIn => t!("settings.plugins.builtin"),
        OptionGroup::Monospace => t!("rune.settings.appearance.font.monospace"),
        OptionGroup::System => match kind {
            FontKind::Ui => t!("theme.scheme.system"),
            FontKind::Code | FontKind::Terminal => t!("rune.settings.appearance.font.other"),
        },
    }
}

pub(super) fn group_key(group: OptionGroup) -> &'static str {
    match group {
        OptionGroup::BuiltIn => "font-group-builtin",
        OptionGroup::Monospace => "font-group-mono",
        OptionGroup::System => "font-group-system",
    }
}

pub(super) fn estimate_list_height(options: &[FontOption], show_headers: bool) -> f32 {
    let look = popover::MENU.for_pointer();
    let mut h = 2.0 * look.inset;
    let mut logical = 0usize;
    let mut prev_group: Option<OptionGroup> = None;
    for opt in options {
        if show_headers && prev_group != Some(opt.group) {
            let head_top = if logical == 0 {
                (look.head - look.inset).max(0.0)
            } else {
                look.head
            };
            h += head_top + popover::HEADER_H + if logical == 0 { 0.0 } else { look.row_gap };
            logical += 1;
            prev_group = Some(opt.group);
        }
        h += look.row_h + if logical == 0 { 0.0 } else { look.row_gap };
        logical += 1;
    }
    h
}
