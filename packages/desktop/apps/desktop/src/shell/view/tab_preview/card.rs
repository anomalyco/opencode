//! Shared session-tab hover card model and unanchored `El` tree (`tab-popover.tsx`,
//! `tab-popover.css`), rendered identically inside both the native floating `PopupHost` surface
//! and the in-window fallback overlay.

#![forbid(unsafe_code)]

use opencode_ui::palette::Pal;
use rune::{El, Spring, TextStyle, col, row, text};

use crate::App;

/// The card (`width: 256px; padding: 12px; gap: 4px; border-radius: 6px`).
pub(super) const W: f32 = 256.0;
pub(super) const PAD: f32 = 12.0;
pub(super) const GAP: f32 = 4.0;
pub(super) const ANCHOR_GAP: f32 = 6.0;
pub(super) const INNER_W: f32 = W - 2.0 * PAD;
/// Transparent margin (in view points) around the native popup card so `p.floating`
/// (`far`: `y = 8`, `blur = 16` => `sigma = 8`, `3 * sigma = 24`) renders unclipped on all sides.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const FLOATING_SHADOW_INSET: f32 = 32.0;
// The card's `font-variant-numeric: tabular-nums` reaches every line.
pub(super) const PROJECT: TextStyle = TextStyle::new(13.0, 440.0)
    .lh(19.5)
    .tracking(-0.04)
    .features("\"tnum\"");
pub(super) const TITLE: TextStyle = TextStyle::new(13.0, 530.0)
    .lh(19.5)
    .tracking(-0.04)
    .features("\"tnum\"");
/// The server's line (`[data-slot="server"]`: 13 at 440 on `--line-height-compact`, 16).
pub(super) const SERVER: TextStyle = TextStyle::new(13.0, 440.0)
    .lh(16.0)
    .tracking(-0.04)
    .features("\"tnum\"");

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CardContent {
    pub(super) project: String,
    pub(super) title: String,
    pub(super) detail: String,
    pub(super) server: Option<String>,
}

#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
impl CardContent {
    pub(super) fn heap_bytes(&self) -> usize {
        self.project
            .capacity()
            .saturating_add(self.title.capacity())
            .saturating_add(self.detail.capacity())
            .saturating_add(self.server.as_ref().map_or(0, String::capacity))
    }
}

pub(super) fn card_body(content: &CardContent, p: &Pal) -> El {
    col()
        .key("tab-preview")
        .a11y_hidden()
        .padding(PAD)
        .gap(GAP)
        .radius(6.0)
        .fill(p.bg_base)
        .transition(rune::Transition::none())
        .motion(Spring::NONE)
        .child(
            col()
                .key("header")
                .w_full()
                .max_w(INNER_W)
                .gap(GAP)
                .children((!content.project.is_empty()).then(|| {
                    // Wrap multi-word project names (matching official) and also break unbroken folder/worktree
                    // names mid-word: official `tab-popover.css:55-61` omits `overflow-wrap`, overflowing the 256 px card.
                    text(content.project.clone())
                        .key("project-name")
                        .font(PROJECT)
                        .color(p.muted)
                        .wrap_anywhere()
                }))
                .children((!content.title.is_empty()).then(|| {
                    // Official `tab-popover.css:63-70` sets `overflow-wrap: anywhere` on `[data-slot="title"]`.
                    text(content.title.clone())
                        .key("title")
                        .font(TITLE)
                        .color(p.text)
                        .wrap_anywhere()
                })),
        )
        .children((!content.detail.is_empty()).then(|| {
            row().key("row").w_full().max_w(INNER_W).min_w(0.0).child(
                text(content.detail.clone())
                    .key("detail")
                    .label(content.detail.replace('\u{200B}', ""))
                    .font(PROJECT)
                    .color(p.muted)
                    .wrap_anywhere()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
        }))
        .children(content.server.as_ref().map(|name| {
            text(name.clone())
                .key("server")
                .font(SERVER)
                .color(p.muted)
                .w_full()
                .max_w(INNER_W)
                .truncate()
        }))
}

pub(super) fn resolve_card(s: &App) -> Option<(String, String, bool, CardContent)> {
    let (id, anchor, vertical) = s.resolved_previewed()?;
    let tab = s.tab(id)?;
    // Its session, on its own server (`props.session`): none, no card.
    let face = crate::view::tab_strip::face(s, tab);
    let title = face.session_title?;
    let dir = if face.dir.is_empty() {
        tab.directory.as_str()
    } else {
        face.dir
    };
    let project = crate::view::project_or_dir(face.project, dir);
    // Paths prefer breaking after separators (`<wbr>`, `tab-popover.tsx:124-128`); a single folder
    // name wider than the card still breaks mid-word via `wrap_anywhere` (`tab-popover.css:81-82`).
    let detail = breakable(&s.tilde(&tab.server, dir));
    // The server, only while several are listed in the registry and it isn't the app's own (`servers.tag`, `tab-nav.tsx:202-207`).
    let server = crate::servers::registry::tag_of(s, &tab.server);
    Some((
        id.to_owned(),
        anchor,
        vertical,
        CardContent {
            project,
            title: title.to_owned(),
            detail,
            server,
        },
    ))
}

/// `path` with a break allowed after each separator.
fn breakable(path: &str) -> String {
    // One pass into one pre-sized buffer (no per-char `Vec`): each ASCII separator gains a
    // 3-byte U+200B, and every other `char` (multi-byte included) copies through unchanged.
    let seps = path.bytes().filter(|&b| b == b'/' || b == b'\\').count();
    let mut out = String::with_capacity(path.len() + seps * '\u{200B}'.len_utf8());
    for c in path.chars() {
        out.push(c);
        if c == '/' || c == '\\' {
            out.push('\u{200B}');
        }
    }
    out
}
