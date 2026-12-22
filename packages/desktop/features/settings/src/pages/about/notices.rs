//! Settings › About › Third-party notices (`settings/about/notices/dialog.tsx`): an x-large
//! scrollable dialog listing OpenCode (Rune)'s bundled third-party notices, clickable upstream
//! repository links, verbatim notices, and collapsible full license texts parsed from the
//! repository's `THIRD_PARTY_NOTICES.md`.

mod view;

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::ops::Range;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Cursor, Cx, El, Link, LinkPaint, Span, TextStyle, Tx, row, text};

use crate::ABOUT_NOTICES_OVERLAY_ID;
use crate::host::SettingsHost;

const HEADING: TextStyle = TextStyle::new(13.0, 540.0).lh(20.0).tracking(-0.04);
const COMPACT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

// Packaged macOS (`build-app.sh`), Windows (`package.ps1`, `pgo.ps1 -Layout dll`), and Linux
// (`package-linux.sh`, `nix/desktop.nix`) builds already ship `THIRD_PARTY_NOTICES.md` on disk;
// read it on open instead of embedding 82,955 B.
#[cfg(not(target_arch = "wasm32"))]
const BUNDLE_NOTICES: bool = {
    let bundle_assets = matches!(
        option_env!("OPENCODE_RUNE_BUNDLE_ASSETS"),
        Some(v) if matches!(v.as_bytes(), b"1")
    );
    let linux_packaged = cfg!(target_os = "linux")
        && (matches!(
            option_env!("OPENCODE_RUNE_PACKAGED"),
            Some(v) if matches!(v.as_bytes(), b"1")
        ) || matches!(
            option_env!("OPENCODE_RUNE_BUILD_CHANNEL"),
            Some(v) if !v.is_empty() && !matches!(v.as_bytes(), b"local")
        ));
    (cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")) && bundle_assets) || linux_packaged
};

#[cfg(all(not(target_arch = "wasm32"), debug_assertions))]
const RAW_NOTICES: &str = if BUNDLE_NOTICES { "" } else { include_str!("../../../../../THIRD_PARTY_NOTICES.md") };
#[cfg(all(not(target_arch = "wasm32"), not(debug_assertions)))]
opencode_kit::pack_raw_deflate!(packed, (if super::BUNDLE_NOTICES { "" } else { include_str!("../../../../../THIRD_PARTY_NOTICES.md") }).as_bytes());

/// Whether the Third-party notices dialog is open and which license disclosures are expanded.
#[derive(Default)]
pub struct NoticesState {
    pub open: bool,
    /// Sorted, deduplicated IDs of expanded license disclosures.
    pub expanded: Vec<usize>,
    #[cfg(target_arch = "wasm32")]
    rev: u64,
}

/// Key of the About page button that opens this dialog (distinct from the modal scroller key).
pub(super) const TRIGGER_KEY: &str = "settings-about-notices-trigger";

/// Opens the Third-party notices dialog and registers it on the overlay stack.
pub fn open(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    view::web::request_on_open(host.waker());
    let was_open = host.settings_pages().about_notices.open;
    host.settings_pages_mut().about_notices.open = true;
    if !was_open {
        host.on_overlay_opened(ABOUT_NOTICES_OVERLAY_ID, Some(TRIGGER_KEY.to_owned()));
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn poll(host: &mut dyn SettingsHost) -> bool {
    let rev = view::web::revision();
    if host.settings_pages().about_notices.rev == rev {
        return false;
    }
    host.settings_pages_mut().about_notices.rev = rev;
    true
}

/// Closes the Third-party notices dialog if open.
pub fn close(host: &mut dyn SettingsHost) {
    let was_open = host.settings_pages().about_notices.open;
    let st = &mut host.settings_pages_mut().about_notices;
    st.open = false;
    st.expanded.clear();
    if was_open {
        host.on_overlay_closed(ABOUT_NOTICES_OVERLAY_ID);
    }
}

fn close_tx(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    close(host);
    tx.return_focus(TRIGGER_KEY, tx.focus_visible());
}

fn toggle_disclosure(host: &mut dyn SettingsHost, id: usize, tx: &mut Tx) {
    tx.instant();
    let expanded = &mut host.settings_pages_mut().about_notices.expanded;
    match expanded.binary_search(&id) {
        Ok(pos) => {
            expanded.remove(pos);
        }
        Err(pos) => expanded.insert(pos, id),
    }
}

struct Section {
    title: String,
    blocks: Vec<Block>,
    disclosures: Range<usize>,
}

struct NoticeEntry {
    name: String,
    url: Option<String>,
    version: Option<String>,
    license: Option<String>,
    notes: Vec<String>,
}

struct NoticeDisclosure {
    id: usize,
    title: String,
    text: String,
}

enum Block {
    Subheading(String),
    Paragraph(String),
    Entry(Box<NoticeEntry>),
    Pre(String),
    Disclosure(Box<NoticeDisclosure>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Block>() == 32);

#[cfg(not(target_arch = "wasm32"))]
fn load_bundled_notices() -> Vec<Section> {
    const FILE: &str = "THIRD_PARTY_NOTICES.md";
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let Some(exe_dir) = exe.parent() else {
        return Vec::new();
    };
    #[cfg(target_os = "macos")]
    if let Some(raw) = exe_dir.parent().and_then(|p| std::fs::read_to_string(p.join("Resources").join(FILE)).ok()) {
        return parse_notices(&raw);
    }
    #[cfg(not(target_os = "macos"))]
    if let Ok(raw) = std::fs::read_to_string(exe_dir.join(FILE)) {
        return parse_notices(&raw);
    }
    #[cfg(target_os = "linux")]
    if let Some(doc_dir) = exe_dir.parent().map(|p| p.join("share").join("doc")) {
        if let Some(exe_name) = exe.file_name()
            && let Ok(raw) = std::fs::read_to_string(doc_dir.join(exe_name).join(FILE))
        {
            return parse_notices(&raw);
        }
        let slug = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some("stable") => "opencode",
            Some("dev") => "opencode-dev",
            Some("beta") => "opencode-rune",
            _ => "opencode-dev-local",
        };
        for dir in [slug, "opencode-desktop"] {
            if let Ok(raw) = std::fs::read_to_string(doc_dir.join(dir).join(FILE)) {
                return parse_notices(&raw);
            }
        }
    }
    Vec::new()
}

#[cfg(not(target_arch = "wasm32"))]
fn sections() -> &'static [Section] {
    static PARSED: OnceLock<Vec<Section>> = OnceLock::new();
    PARSED.get_or_init(|| if BUNDLE_NOTICES { load_bundled_notices() } else {
        #[cfg(debug_assertions)]
        { parse_notices(RAW_NOTICES) }
        #[cfg(not(debug_assertions))]
        { opencode_kit::json::decompress_raw_utf8_exact(&packed::DATA, packed::RAW_LEN).map_or_else(Vec::new, |s| parse_notices(&s)) }
    })
}

/// The Third-party notices modal dialog, while open.
#[cfg(not(target_arch = "wasm32"))]
pub fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    view::dialog(s, p, cx)
}

/// The Third-party notices modal dialog, while open (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    super::split_bridge::notices_dialog(s, p, cx)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn dialog_any<H: 'static>(host: &dyn Any, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    view::dialog_any(host, p, cx)
}

// Keep link and cursor styling builders in this file so `scripts/cursor-allow.txt` stays unchanged.
fn versioned_link_text(p: &Pal, name: &str, ver: &str, href: &str) -> El {
    let full = format!("{name} {ver}");
    let end = name.len();
    text(full)
        .font(COMPACT)
        .color(p.faint)
        .spans(vec![Span::new(0, end).color(p.text).underline(p.text)])
        .link(Link::new(0..end, href).role("link").hover(LinkPaint::new().color(p.text).underline(p.text)))
        // An `ExternalLink` outside `.settings-about-content`: `a { cursor: default }` (`base.css:84`).
        .cursor(rune::Cursor::Default)
}

fn name_link_text(p: &Pal, key: &str, name: &str) -> El {
    text(name)
        .key(key)
        .role("link")
        .label(name.to_owned())
        .font(HEADING)
        .color(p.text)
        .spans(vec![Span::new(0, name.len()).underline(p.text)])
        .cursor(rune::Cursor::Default)
        .focus_default(p)
}

fn disclosure_summary_row(p: &Pal, key: &str, title: &str, open: bool) -> El {
    row()
        .key(key)
        .role("button")
        .label(title.to_owned())
        .expanded(open)
        .cursor(Cursor::Pointer)
        .focus_default(p)
        .hover_group_focus()
        .radius(4.0)
}

fn parse_notices(raw: &str) -> Vec<Section> {
    let mut sections: Vec<Section> = Vec::new();
    let mut current: Option<Section> = None;
    let mut pending_heading: Option<String> = None;
    let mut disclosure_id = 0usize;
    let lines: Vec<&str> = raw.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() || trimmed == "---" || trimmed.starts_with("# ") {
            i += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("## ") {
            if let Some(mut sec) = current.take() {
                sec.disclosures.end = disclosure_id;
                sections.push(sec);
            }
            pending_heading = None;
            current = Some(Section {
                title: strip_leading_number(rest).to_owned(),
                blocks: Vec::new(),
                disclosures: disclosure_id..disclosure_id,
            });
            i += 1;
            continue;
        }
        let Some(sec) = current.as_mut() else {
            i += 1;
            continue;
        };
        if let Some(rest) = trimmed.strip_prefix("### ") {
            let heading = clean_inline(rest);
            // If the next non-empty line is a fenced code block, use this heading as its disclosure title.
            let next_non_empty = lines[i + 1..].iter().find(|l| !l.trim().is_empty()).map(|l| l.trim());
            if next_non_empty.is_some_and(|l| l.starts_with("```")) {
                pending_heading = Some(heading);
            } else {
                sec.blocks.push(Block::Subheading(heading));
            }
            i += 1;
            continue;
        }
        if trimmed.starts_with("```") {
            let body_lines = read_fenced_block(&lines, &mut i);
            let dedented = dedent(&body_lines);
            if body_lines.len() <= 12 && pending_heading.is_none() {
                sec.blocks.push(Block::Pre(dedented));
            } else {
                let title = pending_heading.take().unwrap_or_else(|| t!("settings.about.notices.license").to_owned());
                sec.blocks.push(Block::Disclosure(Box::new(NoticeDisclosure { id: disclosure_id, title, text: dedented })));
                disclosure_id += 1;
            }
            continue;
        }
        // Markdown table (`| Crate | Version | Source |`)
        if trimmed.starts_with('|') {
            let cells: Vec<&str> = trimmed.trim_matches('|').split('|').map(str::trim).collect();
            let is_sep = cells.iter().all(|c| c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' '));
            let is_header = cells.first().is_some_and(|c| c.eq_ignore_ascii_case("crate"));
            if !is_sep && !is_header && cells.len() >= 3 {
                let name = clean_inline(cells[0]);
                let version = clean_inline(cells[1]);
                let url = extract_url(cells[2]);
                sec.blocks.push(Block::Entry(Box::new(NoticeEntry {
                    name,
                    url,
                    version: Some(version),
                    license: Some("MPL-2.0".to_owned()),
                    notes: Vec::new(),
                })));
            }
            i += 1;
            continue;
        }
        // Top-level bullet or numbered item (`- **Name** ...` or `1. **Name** ...`)
        if let Some(item_rest) = strip_top_list_marker(line) {
            let (name, url, license, inline_note) = parse_entry_head(item_rest);
            let mut notes = Vec::new();
            if let Some(n) = inline_note {
                notes.push(n);
            }
            let mut nested_blocks: Vec<Block> = Vec::new();
            i += 1;
            while i < lines.len() {
                let sub = lines[i];
                let st = sub.trim();
                if st.is_empty() {
                    break;
                }
                if !sub.starts_with(' ') && !sub.starts_with('\t') {
                    break;
                }
                if st.starts_with("```") {
                    let body_lines = read_fenced_block(&lines, &mut i);
                    nested_blocks.push(Block::Pre(dedent(&body_lines)));
                    continue;
                }
                if let Some(bullet) = st.strip_prefix("- ") {
                    let cleaned = clean_inline(bullet);
                    if !cleaned.is_empty() && !cleaned.ends_with("NOTICE:") {
                        notes.push(cleaned);
                    }
                } else {
                    notes.push(clean_inline(st));
                }
                i += 1;
            }
            sec.blocks.push(Block::Entry(Box::new(NoticeEntry { name, url, version: None, license, notes })));
            sec.blocks.extend(nested_blocks);
            continue;
        }

        // Plain paragraph
        sec.blocks.push(Block::Paragraph(clean_inline(trimmed)));
        i += 1;
    }

    if let Some(mut sec) = current {
        sec.disclosures.end = disclosure_id;
        sections.push(sec);
    }
    sections
}

fn read_fenced_block<'a>(lines: &[&'a str], i: &mut usize) -> Vec<&'a str> {
    let mut body = Vec::new();
    *i += 1;
    while *i < lines.len() && !lines[*i].trim().starts_with("```") {
        body.push(lines[*i]);
        *i += 1;
    }
    if *i < lines.len() {
        *i += 1;
    }
    body
}

fn strip_numbered_prefix(s: &str) -> Option<&str> {
    let k = s.bytes().take_while(u8::is_ascii_digit).count();
    (k > 0).then(|| s[k..].strip_prefix(". ")).flatten()
}

fn strip_leading_number(s: &str) -> &str {
    strip_numbered_prefix(s).unwrap_or(s)
}

fn strip_top_list_marker(line: &str) -> Option<&str> {
    if line.starts_with([' ', '\t']) {
        return None;
    }
    line.strip_prefix("- ").or_else(|| strip_numbered_prefix(line))
}

fn parse_entry_head(s: &str) -> (String, Option<String>, Option<String>, Option<String>) {
    let url = extract_url(s);
    if let Some(after_open) = s.strip_prefix("**")
        && let Some(close) = after_open.find("**")
    {
        let name = clean_inline(&after_open[..close]).trim_end_matches(':').to_owned();
        let rest = after_open[close + 2..].trim();
        let (before_dash, after_dash) = split_license_dash(rest);
        let license = after_dash.map(clean_inline).filter(|l| !l.is_empty());
        // Keep extra non-URL detail if meaningful (e.g. copyright inline after `:`)
        let detail = before_dash.trim().trim_start_matches(':').trim();
        let inline_note = if detail.is_empty() || (detail.starts_with('(') && detail.ends_with(')') && url.is_some() && !detail.contains(',')) {
            None
        } else {
            let cleaned = clean_inline(detail);
            (!cleaned.is_empty()).then_some(cleaned)
        };
        return (name, url, license, inline_note);
    }
    (clean_inline(s), url, None, None)
}

fn split_license_dash(s: &str) -> (&str, Option<&str>) {
    // Split on the last ` — ` or ` - ` outside parentheses (or a leading `— `/`- ` when an entry
    // has no parenthesized URL, such as OpenMono), iterating on UTF-8 char boundaries.
    if let Some(rest) = s.strip_prefix("— ").or_else(|| s.strip_prefix("- ")) {
        return ("", Some(rest.trim()));
    }
    let mut depth = 0usize;
    let mut last_split: Option<(usize, usize)> = None;
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => {
                if s[i..].starts_with(" — ") {
                    last_split = Some((i, " — ".len()));
                } else if s[i..].starts_with(" - ") {
                    last_split = Some((i, " - ".len()));
                }
            }
            _ => {}
        }
    }
    match last_split {
        Some((at, len)) => (&s[..at], Some(s[at + len..].trim())),
        None => (s, None),
    }
}

fn extract_url(s: &str) -> Option<String> {
    let start = s.find("https://").or_else(|| s.find("http://"))?;
    let tail = &s[start..];
    let end = tail.find(|c: char| matches!(c, '`' | ')' | ',' | ' ' | '"' | '\'' | '<' | '>')).unwrap_or(tail.len());
    let u = tail[..end].trim_end_matches('.');
    (!u.is_empty()).then(|| u.to_owned())
}

fn clean_inline(s: &str) -> String {
    // Strip markdown `[label](#anchor)` -> `label`, `**bold**` -> `bold`, `` `code` `` -> `code`.
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(mid) = s[i + 1..].find("](")
            && let Some(end) = s[i + 1 + mid + 2..].find(')')
        {
            out.push_str(&s[i + 1..i + 1 + mid]);
            i += 1 + mid + 2 + end + 1;
            continue;
        }
        if s[i..].starts_with("**") {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            i += 1;
            continue;
        }
        let Some(ch) = s[i..].chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    out.trim().to_owned()
}

fn dedent(lines: &[&str]) -> String {
    let min_indent = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start_matches(' ').len()).min().unwrap_or(0);
    lines
        .iter()
        .map(|l| {
            let strip = l.bytes().take(min_indent).take_while(|&b| b == b' ').count();
            if strip == min_indent { &l[strip..] } else { l.trim_start() }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}
