//! Settings › About › Third-party notices (`settings/about/notices/dialog.tsx`): an x-large
//! scrollable dialog listing OpenCode (Rune)'s bundled third-party notices, clickable upstream
//! repository links, verbatim notices, and collapsible full license texts parsed from the
//! repository's `THIRD_PARTY_NOTICES.md`.

use std::collections::BTreeSet;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::scroller::scroller;
use opencode_ui::virtual_key::{format_u64, with_stack_key_parts, with_u64_key};
use opencode_ui::widgets::{self, DialogSize, Fit, dialog_window};
use rune::{Cursor, Cx, El, Link, LinkPaint, Span, TextStyle, Tx, col, row, rule, text};

use crate::ABOUT_NOTICES_OVERLAY_ID;
use crate::host::SettingsHost;

const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const HEADING: TextStyle = TextStyle::new(13.0, 540.0).lh(20.0).tracking(-0.04);
const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const COMPACT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const PRE: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).mono();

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
    pub expanded: BTreeSet<usize>,
    #[cfg(target_arch = "wasm32")]
    rev: u64,
}

/// Key of the About page button that opens this dialog (distinct from the modal scroller key).
pub(super) const TRIGGER_KEY: &str = "settings-about-notices-trigger";

/// Opens the Third-party notices dialog and registers it on the overlay stack.
pub fn open(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    web::request_on_open(host.waker());
    let was_open = host.settings_pages().about_notices.open;
    host.settings_pages_mut().about_notices.open = true;
    if !was_open {
        host.on_overlay_opened(ABOUT_NOTICES_OVERLAY_ID, Some(TRIGGER_KEY.to_owned()));
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn poll(host: &mut dyn SettingsHost) -> bool {
    let rev = web::revision();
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
    let set = &mut host.settings_pages_mut().about_notices.expanded;
    if !set.remove(&id) {
        set.insert(id);
    }
}

struct Section {
    title: String,
    blocks: Vec<Block>,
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

#[cfg(target_arch = "wasm32")]
mod web {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use rune::Waker;

    use super::{Section, parse_notices};

    const URL: &str = "THIRD_PARTY_NOTICES.md";
    /// Upper bound on fetched notices markdown (`THIRD_PARTY_NOTICES.md` is ~83 KiB).
    const MAX_BYTES: u64 = 2 * 1024 * 1024;

    pub(super) enum Snapshot {
        Loading,
        Ready(Arc<[Section]>),
        Failed,
    }

    enum State {
        Unloaded,
        Loading(Option<Waker>),
        Ready(Arc<[Section]>),
        Failed,
    }

    enum Event {
        Request(Option<Waker>),
        Retry(Option<Waker>),
        Loaded(Arc<[Section]>),
        Failed,
    }

    enum Effect {
        None,
        Fetch,
        Wake(Option<Waker>),
    }

    fn step(state: &mut State, event: Event) -> Effect {
        match (std::mem::replace(state, State::Unloaded), event) {
            (State::Unloaded, Event::Request(waker) | Event::Retry(waker))
            | (State::Failed, Event::Retry(waker)) => {
                *state = State::Loading(waker);
                Effect::Fetch
            }
            (State::Loading(existing), Event::Request(waker) | Event::Retry(waker)) => {
                *state = State::Loading(waker.or(existing));
                Effect::None
            }
            (State::Loading(waker), Event::Loaded(sections)) => {
                *state = State::Ready(sections);
                Effect::Wake(waker)
            }
            (State::Loading(waker), Event::Failed) => {
                *state = State::Failed;
                Effect::Wake(waker)
            }
            (cur, _) => {
                *state = cur;
                Effect::None
            }
        }
    }

    static STATE: Mutex<State> = Mutex::new(State::Unloaded);
    static REV: AtomicU64 = AtomicU64::new(0);

    pub(super) fn revision() -> u64 {
        REV.load(Ordering::Acquire)
    }

    pub(super) fn request_on_open(waker: Option<Waker>) {
        let effect = {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            step(&mut state, Event::Retry(waker))
        };
        if matches!(effect, Effect::Fetch) {
            spawn_fetch();
        }
    }

    pub(super) fn snapshot(waker: Option<Waker>) -> Snapshot {
        let (snap, effect) = {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            match &*state {
                State::Ready(secs) => return Snapshot::Ready(Arc::clone(secs)),
                State::Failed => return Snapshot::Failed,
                State::Unloaded | State::Loading(_) => {
                    let eff = step(&mut state, Event::Request(waker));
                    (Snapshot::Loading, eff)
                }
            }
        };
        if matches!(effect, Effect::Fetch) {
            spawn_fetch();
        }
        snap
    }

    fn finish(event: Event) {
        let effect = {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            step(&mut state, event)
        };
        if let Effect::Wake(waker) = effect {
            REV.fetch_add(1, Ordering::Release);
            if let Some(wake) = waker {
                wake();
            }
        }
    }

    fn spawn_fetch() {
        let started = opencode_kit::async_task::spawn_async("about-notices", async {
            let fetched = opencode_kit::client::Server::anonymous("")
                .get_bytes_with_limit(URL, MAX_BYTES)
                .await
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .map(|raw| Arc::<[Section]>::from(parse_notices(&raw).into_boxed_slice()));
            let event = match fetched {
                Some(sections) if !sections.is_empty() => Event::Loaded(sections),
                _ => Event::Failed,
            };
            finish(event);
        });
        if started.is_err() {
            finish(Event::Failed);
        }
    }
}

trait NoticesOps {
    fn window_size(&self, zoom: f32) -> [f32; 2];
    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El;
    fn close_button(&self, p: &Pal) -> El;
    fn wire_modal_close(&self, card: El) -> El;
    fn wire_link(&self, el: El) -> El;
    fn wire_open_href(&self, el: El, href: String) -> El;
    fn wire_toggle(&self, el: El, id: usize) -> El;
}

const _: Option<&dyn NoticesOps> = None;

struct HostNoticesOps<'a, H> {
    cx: &'a Cx<H>,
}

impl<H: SettingsHost + 'static> NoticesOps for HostNoticesOps<'_, H> {
    fn window_size(&self, zoom: f32) -> [f32; 2] { dialog_window(self.cx, zoom) }
    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El { scroller("settings-about-notices").build::<H>(p, viewport, content) }
    fn close_button(&self, p: &Pal) -> El { crate::dialog_close_button::<H>(p, "about-notices-close", |s: &mut H, tx: &mut Tx| close_tx(s, tx)) }
    fn wire_modal_close(&self, card: El) -> El { card.modal_tx(true, |s: &mut H, tx: &mut Tx| close_tx(s, tx)) }
    fn wire_link(&self, el: El) -> El { el.on_link(|s: &mut H, u: &str, tx: &mut Tx| crate::open_external(s, u, tx)) }
    fn wire_open_href(&self, el: El, href: String) -> El { el.on_press(move |s: &mut H, tx: &mut Tx| crate::open_external(s, &href, tx)) }
    fn wire_toggle(&self, el: El, id: usize) -> El { el.on_press(move |s: &mut H, tx: &mut Tx| toggle_disclosure(s, id, tx)) }
}

/// The Third-party notices modal dialog, while open.
pub fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    dialog_inner(s, &HostNoticesOps { cx }, p)
}

#[inline(never)]
fn dialog_inner(s: &dyn SettingsHost, ops: &dyn NoticesOps, p: &Pal) -> Vec<El> {
    let st = &s.settings_pages().about_notices;
    if !st.open {
        return Vec::new();
    }
    let mut list = col().key("settings-notices").w_full().px(20.0).pb(20.0).gap(20.0);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let secs = sections();
        if secs.is_empty() {
            list = list.child(text(t!("settings.about.notices.loadFailed")).font(BODY).color(p.muted).wrap().w_full());
        } else {
            for (idx, sec) in secs.iter().enumerate() {
                if idx > 0 {
                    list = list.child(rule(0.5, p.border));
                }
                list = list.child(render_section(ops, p, idx, sec, &st.expanded));
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    match web::snapshot(s.waker()) {
        web::Snapshot::Ready(secs) => {
            for (idx, sec) in secs.iter().enumerate() {
                if idx > 0 {
                    list = list.child(rule(0.5, p.border));
                }
                list = list.child(render_section(ops, p, idx, sec, &st.expanded));
            }
        }
        web::Snapshot::Loading => {
            list = list.child(text(t!("rune.web.loading")).font(BODY).color(p.muted).wrap().w_full());
        }
        web::Snapshot::Failed => {
            list = list.child(text(t!("settings.about.notices.loadFailed")).font(BODY).color(p.muted).wrap().w_full());
        }
    }
    let scroll = ops.scroll(
        p,
        col().key("settings-notices-scroll").w_full().grow(1.0).shrink().min_h(0.0).scroll_margin(16.0),
        list,
    );
    let title = t!("settings.about.notices.title");
    let header = row()
        .key("about-notices-header")
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .items_start()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(text(title).key("about-notices-title").font(TITLE).color(p.text).wrap().w_full())
                .child(
                    text(t!("settings.about.notices.description"))
                        .key("about-notices-description")
                        .font(DESC)
                        .color(p.muted)
                        .wrap()
                        .w_full(),
                ),
        )
        .child(ops.close_button(p));
    let inner = col().w_full().grow(1.0).shrink().min_h(0.0).clip_rounded(12.0).child(header).child(scroll);
    let card = ops
        .wire_modal_close(
            col()
                .key("about-notices-card")
                .role("dialog")
                .label_static(title)
                .labelled_by("about-notices-title")
                .described_by("about-notices-description")
                .radius(12.0)
                .fill(p.bg_base)
                .elevate(p.overlay),
        )
        .child(inner);
    widgets::sized_modal("about-notices", p, DialogSize::XLarge, Fit::Fixed, ops.window_size(s.zoom()), card)
}

#[inline(never)]
fn render_section(ops: &dyn NoticesOps, p: &Pal, idx: usize, sec: &Section, expanded: &BTreeSet<usize>) -> El {
    let mut out = with_u64_key("notice-sec-", idx as u64, |k| col().key(k)).w_full().gap(8.0);
    out = out.child(text(sec.title.clone()).font(HEADING).color(p.text).wrap().w_full());
    for (bi, block) in sec.blocks.iter().enumerate() {
        let el_block = match block {
            Block::Subheading(h) => text(h.clone()).font(HEADING).color(p.text).wrap().w_full().mt(6.0),
            Block::Paragraph(body) => text(body.clone()).font(BODY).color(p.muted).wrap().w_full(),
            Block::Entry(e) => render_entry(ops, p, idx, bi, e),
            Block::Pre(body) => text(body.clone()).font(PRE).color(p.muted).wrap_anywhere().w_full(),
            Block::Disclosure(d) => render_disclosure(ops, p, d.id, &d.title, &d.text, expanded.contains(&d.id)),
        };
        out = out.child(el_block);
    }
    out
}

#[inline(never)]
fn render_entry(ops: &dyn NoticesOps, p: &Pal, sec_idx: usize, bi: usize, item: &NoticeEntry) -> El {
    let (name, url, version, license, notes) =
        (item.name.as_str(), item.url.as_deref(), item.version.as_deref(), item.license.as_deref(), item.notes.as_slice());
    let (mut sec_buf, mut bi_buf) = ([0u8; 20], [0u8; 20]);
    let sec_s = format_u64(sec_idx as u64, &mut sec_buf);
    let bi_s = format_u64(bi as u64, &mut bi_buf);
    let lead = match (url, version) {
        (Some(href), Some(ver)) => {
            let full = format!("{name} {ver}");
            let end = name.len();
            ops.wire_link(
                text(full)
                    .font(COMPACT)
                    .color(p.faint)
                    .spans(vec![Span::new(0, end).color(p.text).underline(p.text)])
                    .link(Link::new(0..end, href).role("link").hover(LinkPaint::new().color(p.text).underline(p.text)))
                    // An `ExternalLink` outside `.settings-about-content`: `a { cursor: default }` (`base.css:84`).
                    .cursor(rune::Cursor::Default),
            )
            .wrap()
        }
        (Some(href), None) => ops
            .wire_open_href(
                with_stack_key_parts(&["notice-link-", sec_s, "-", bi_s], |k| {
                    text(name.to_owned()).key(k)
                })
                .role("link")
                .label(name.to_owned())
                .font(HEADING)
                .color(p.text)
                .spans(vec![Span::new(0, name.len()).underline(p.text)])
                .cursor(rune::Cursor::Default)
                .focus_default(p),
                href.to_owned(),
            )
            .wrap(),
        (None, Some(ver)) => text(format!("{name} {ver}")).font(COMPACT).color(p.text).wrap(),
        (None, None) => text(name.to_owned()).font(HEADING).color(p.text).wrap(),
    };
    let heading = row()
        .w_full()
        .gap(12.0)
        .items_start()
        .child(col().grow(1.0).shrink().min_w(0.0).child(lead))
        .children(license.map(|lic| text(lic.to_owned()).font(COMPACT).color(p.faint)));
    let mut entry = with_stack_key_parts(&["notice-entry-", sec_s, "-", bi_s], |k| col().key(k))
        .w_full()
        .gap(2.0)
        .child(heading);
    if !notes.is_empty() {
        entry = entry.child(text(notes.join("\n")).font(META).color(p.faint).wrap_anywhere().w_full());
    }
    entry
}

#[inline(never)]
fn render_disclosure(ops: &dyn NoticesOps, p: &Pal, id: usize, title: &str, body: &str, open: bool) -> El {
    let glyph = if open { "▾ " } else { "▸ " };
    let label = [glyph, title].concat();
    let summary = ops
        .wire_toggle(
            with_u64_key("notice-disclosure-", id as u64, |k| row().key(k))
                .role("button")
                .label(title.to_owned())
                .expanded(open)
                .cursor(Cursor::Pointer)
                .focus_default(p)
                .hover_group_focus()
                .radius(4.0),
            id,
        )
        .child(text(label).font(BODY).color(p.faint).group_color(p.text));
    let mut out = col().w_full().gap(8.0).child(summary);
    if open {
        out = out.child(
            with_u64_key("notice-license-", id as u64, |k| col().key(k))
                .w_full()
                .padding(12.0)
                .radius(8.0)
                .fill(p.layer2)
                .child(text(body.to_owned()).font(PRE).color(p.muted).wrap_anywhere().w_full()),
        );
    }
    out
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
            if let Some(sec) = current.take() {
                sections.push(sec);
            }
            pending_heading = None;
            current = Some(Section { title: strip_leading_number(rest).to_owned(), blocks: Vec::new() });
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

    if let Some(sec) = current {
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
