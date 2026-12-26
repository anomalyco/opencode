//! Rendering, per-section memoization, and `wasm32` notice fetching for Third-party notices.

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::any::TypeId;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;

use opencode_i18n::t;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::scroller::scroller;
use opencode_ui::virtual_key::{format_u64, with_stack_key_parts, with_u64_key};
use opencode_ui::widgets::{self, DialogSize, Fit, dialog_window};
use rune::{Color, Cx, El, TextStyle, Tx, col, row, rule, text};

use super::{
    Block, COMPACT, HEADING, NoticeEntry, Section, close_tx, disclosure_summary_row,
    name_link_text, toggle_disclosure, versioned_link_text,
};
#[cfg(target_arch = "wasm32")]
use super::super::split_bridge;
use super::super::{AboutHost, wire_external_link};
use crate::host::SettingsHost;

const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const PRE: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).mono();

#[cfg(target_arch = "wasm32")]
pub(super) mod web {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use rune::Waker;

    use super::super::{Section, parse_notices};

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

    pub(in super::super) fn revision() -> u64 {
        REV.load(Ordering::Acquire)
    }

    pub(in super::super) fn request_on_open(waker: Option<Waker>) {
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

impl<H: AboutHost> NoticesOps for HostNoticesOps<'_, H> {
    fn window_size(&self, zoom: f32) -> [f32; 2] { dialog_window(self.cx, zoom) }
    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El { scroller("settings-about-notices").build::<H>(p, viewport, content) }
    fn close_button(&self, p: &Pal) -> El { <H as AboutHost>::dialog_close_button(p, "about-notices-close", close_tx) }
    fn wire_modal_close(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| <H as AboutHost>::with_host_mut(s, |h| close_tx(h, tx)))
    }
    fn wire_link(&self, el: El) -> El { wire_external_link::<H>(el) }
    fn wire_open_href(&self, el: El, href: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| {
            <H as AboutHost>::with_host_mut(s, |h| <H as AboutHost>::open_external(h, &href, tx));
        })
    }
    fn wire_toggle(&self, el: El, id: usize) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| <H as AboutHost>::with_host_mut(s, |h| toggle_disclosure(h, id, tx)))
    }
}

#[derive(Hash)]
struct SectionEnv {
    host_type: TypeId,
    pal_stamp: u64,
    font_epoch: u64,
    metrics_stamp: Option<(u64, u64)>,
    system_fonts: bool,
    locale: (&'static str, u64),
    direction: u8,
    width_bits: u32,
}

fn f32_bits(v: f32) -> u32 {
    if v.is_nan() { f32::NAN.to_bits() } else if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

fn color_bits(c: Color) -> [u32; 4] {
    [f32_bits(c.r), f32_bits(c.g), f32_bits(c.b), f32_bits(c.a)]
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn pal_key(p: &Pal) -> (usize, u64, bool, bool, bool, u16) { crate::pages::pal_key(p) }

#[cfg(target_arch = "wasm32")]
#[inline]
fn pal_key(p: &Pal) -> (usize, u64, bool, bool, bool, u16) { split_bridge::pal_key(p) }

fn pal_stamp(p: &Pal) -> u64 {
    let mut h = DefaultHasher::new();
    pal_key(p).hash(&mut h);
    (
        color_bits(p.text),
        color_bits(p.muted),
        color_bits(p.faint),
        color_bits(p.layer2),
        color_bits(opencode_ui::focus::color(p)),
    )
        .hash(&mut h);
    h.finish()
}

fn section_expanded_hash(range: &Range<usize>, expanded: &[usize]) -> (u64, u64) {
    if expanded.is_empty() || range.is_empty() {
        return (0, 0);
    }
    let start = expanded.partition_point(|&id| id < range.start);
    let slice = &expanded[start..];
    let end = slice.partition_point(|&id| id < range.end);
    if end == 0 {
        return (0, 0);
    }
    let mut h = DefaultHasher::new();
    for &id in &slice[..end] {
        id.hash(&mut h);
    }
    (end as u64, h.finish())
}

fn push_sections(
    mut list: El,
    ops: &dyn NoticesOps,
    p: &Pal,
    secs: &[Section],
    expanded: &[usize],
    env: &SectionEnv,
    content_rev: u64,
) -> El {
    for (idx, sec) in secs.iter().enumerate() {
        if idx > 0 {
            list = list.child(rule(0.5, p.border));
        }
        let expanded_sig = section_expanded_hash(&sec.disclosures, expanded);
        let version = (idx, content_rev, expanded_sig, env);
        list = list.child(with_u64_key("notice-sec-", idx as u64, |k| {
            rune::memo(k, version, || render_section(ops, p, idx, sec, expanded))
        }));
    }
    list
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    dialog_inner(s, &HostNoticesOps { cx }, p, TypeId::of::<H>())
}

#[cfg(target_arch = "wasm32")]
pub(super) fn dialog_any<H: 'static>(host: &dyn Any, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(s) = split_bridge::as_settings_host(host) else {
        return Vec::new();
    };
    dialog_inner(s, &HostNoticesOps { cx }, p, TypeId::of::<H>())
}

#[inline(never)]
fn dialog_inner(s: &dyn SettingsHost, ops: &dyn NoticesOps, p: &Pal, host_type: TypeId) -> Vec<El> {
    let st = &s.settings_pages().about_notices;
    if !st.open {
        return Vec::new();
    }
    let win = ops.window_size(s.zoom());
    let env = SectionEnv {
        host_type,
        pal_stamp: pal_stamp(p),
        font_epoch: rune::text::font_epoch(),
        metrics_stamp: rune::text::metrics_stamp(),
        system_fonts: rune::text::system_fonts_enabled(),
        locale: (opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision()),
        direction: opencode_i18n::direction() as u8,
        width_bits: if win[0].is_finite() { win[0].round().to_bits() } else { 0 },
    };
    let list = col().key("settings-notices").w_full().px(20.0).pb(20.0).gap(20.0);
    #[cfg(not(target_arch = "wasm32"))]
    let list = {
        let secs = super::sections();
        if secs.is_empty() {
            list.child(text(t!("settings.about.notices.loadFailed")).font(BODY).color(p.muted).wrap().w_full())
        } else {
            push_sections(list, ops, p, secs, &st.expanded, &env, 0)
        }
    };
    #[cfg(target_arch = "wasm32")]
    let list = match web::snapshot(s.waker()) {
        web::Snapshot::Ready(secs) => push_sections(list, ops, p, &secs, &st.expanded, &env, web::revision()),
        web::Snapshot::Loading => list.child(text(t!("rune.web.loading")).font(BODY).color(p.muted).wrap().w_full()),
        web::Snapshot::Failed => list.child(text(t!("settings.about.notices.loadFailed")).font(BODY).color(p.muted).wrap().w_full()),
    };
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
    widgets::sized_modal("about-notices", p, DialogSize::XLarge, Fit::Fixed, win, card)
}

#[inline(never)]
fn render_section(ops: &dyn NoticesOps, p: &Pal, idx: usize, sec: &Section, expanded: &[usize]) -> El {
    let mut out = with_u64_key("notice-sec-", idx as u64, |k| col().key(k)).w_full().gap(8.0);
    out = out.child(text(sec.title.as_str()).font(HEADING).color(p.text).wrap().w_full());
    for (bi, block) in sec.blocks.iter().enumerate() {
        let el_block = match block {
            Block::Subheading(h) => text(h.as_str()).font(HEADING).color(p.text).wrap().w_full().mt(6.0),
            Block::Paragraph(body) => text(body.as_str()).font(BODY).color(p.muted).wrap().w_full(),
            Block::Entry(e) => render_entry(ops, p, idx, bi, e),
            Block::Pre(body) => text(body.as_str()).font(PRE).color(p.muted).wrap_anywhere().w_full(),
            Block::Disclosure(d) => render_disclosure(ops, p, d.id, &d.title, &d.text, expanded.binary_search(&d.id).is_ok()),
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
        (Some(href), Some(ver)) => ops.wire_link(versioned_link_text(p, name, ver, href)).wrap(),
        (Some(href), None) => ops
            .wire_open_href(
                with_stack_key_parts(&["notice-link-", sec_s, "-", bi_s], |k| name_link_text(p, k, name)),
                href.to_owned(),
            )
            .wrap(),
        (None, Some(ver)) => text(format!("{name} {ver}")).font(COMPACT).color(p.text).wrap(),
        (None, None) => text(name).font(HEADING).color(p.text).wrap(),
    };
    let heading = row()
        .w_full()
        .gap(12.0)
        .items_start()
        .child(col().grow(1.0).shrink().min_w(0.0).child(lead))
        .children(license.map(|lic| text(lic).font(COMPACT).color(p.faint)));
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
            with_u64_key("notice-disclosure-", id as u64, |k| disclosure_summary_row(p, k, title, open)),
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
                .child(text(body).font(PRE).color(p.muted).wrap_anywhere().w_full()),
        );
    }
    out
}
