//! Settings › About (`settings/about/about.tsx`): the version (pressing it copies it), the
//! licence, the wordmark, the credits with the count of other contributors, where it was first
//! published and illustrated, the site, the trademark, the typefaces, the third-party notices,
//! the tagline, the MIT and globe marks and the copyright over Anomaly's brush mark, centred in
//! a 560 pt column.

#[cfg(not(target_arch = "wasm32"))]
mod brush_native;
pub mod notices;
#[cfg(target_arch = "wasm32")]
pub mod split_bridge;

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::cell::Cell;
#[cfg(not(debug_assertions))]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_i18n::t;
use rune::{Cursor, El, Icon, Link, LinkPaint, TextStyle, Tx, WakeKey, col, el, icon, row, text};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::{format_u64, with_stack_key_parts};

pub use self::notices::NoticesState;
#[cfg(not(target_arch = "wasm32"))]
pub use self::notices::{close as close_notices, dialog as notices_dialog};
use crate::host::SettingsHost;

/// Closes the Third-party notices dialog if open (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn close_notices(host: &mut dyn SettingsHost) {
    split_bridge::close_notices(host);
}

/// The Third-party notices modal dialog, while open (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn notices_dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &rune::Cx<H>) -> Vec<El> {
    split_bridge::notices_dialog(s, p, cx)
}

/// `.settings-about-content`: 13 on 20 at 440, -0.04 tracking.
const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

/// `FALLBACK_OTHER_CONTRIBUTORS`, until GitHub answers.
pub const FALLBACK_OTHERS: u32 = 935;

/// The 16 credited writers on Settings › About (hosts subtract `WRITERS_COUNT` from total contributors).
pub const WRITERS_COUNT: u32 = WRITERS.len() as u32;

const WRITERS: [&str; 16] = [
    "thdxr", "adamdotdev", "rekram1-node", "kitlangton", "iamdavidhill", "jayair", "fwang", "brendonovich", "nexxeln", "hona", "kommander", "jlongster", "vimtor", "r44vcorp", "simonklee", "arvsrn",
];
const ILLUSTRATORS: [&str; 4] = ["usrnk1", "ludvigrask_", "arvsrn", "iamdavidhill"];

const LEGAL_NAME: &str = "about-legal";
const LEGAL_VIEW: f32 = 91.0;

#[cfg(debug_assertions)]
static LEGAL: Icon = Icon { name: LEGAL_NAME, view: LEGAL_VIEW, body: include_str!("../../assets/legal.svg.body") };

#[cfg(debug_assertions)]
fn legal_icon() -> Option<&'static Icon> {
    Some(&LEGAL)
}

#[cfg(not(debug_assertions))]
opencode_kit::pack_raw_deflate!(packed_legal, include_str!("../../assets/legal.svg.body").as_bytes());

#[cfg(not(debug_assertions))]
#[cold]
#[inline(never)]
fn decode_legal() -> Option<Icon> {
    let text = opencode_kit::json::decompress_raw_utf8_exact(&packed_legal::DATA, packed_legal::RAW_LEN)?;
    Some(Icon { name: LEGAL_NAME, view: LEGAL_VIEW, body: Box::leak(text.into_boxed_str()) })
}

#[cfg(not(debug_assertions))]
fn legal_icon() -> Option<&'static Icon> {
    static ICON: OnceLock<Option<Icon>> = OnceLock::new();
    ICON.get_or_init(decode_legal).as_ref()
}

fn copy_version(host: &mut dyn SettingsHost, value: &str, tx: &mut Tx) {
    tx.copy(value.to_owned());
    host.mark_copied("settings-about-version", tx);
}

fn profile(name: &str) -> String {
    match name {
        "r44vcorp" => "https://github.com/R44VC0RP".to_owned(),
        "ludvigrask_" => "https://x.com/ludvigrask_".to_owned(),
        _ => format!("https://github.com/{name}"),
    }
}

fn open_notices(host: &mut dyn SettingsHost, tx: &mut Tx) {
    notices::open(host, tx);
}

// Associated functions only (no `self` receiver): the `wasm32` blanket impl covers every
// `H: 'static`, so call sites use explicit UFCS `<H as AboutHost>::...` to avoid E0521.
trait AboutHost: 'static + Sized {
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost));
    fn open_external(host: &mut dyn SettingsHost, url: &str, tx: &mut Tx);
    fn dialog_close_button(p: &Pal, key: &'static str, press: fn(&mut dyn SettingsHost, &mut Tx)) -> El;
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + 'static> AboutHost for H {
    #[inline]
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost)) { f(host); }
    #[inline]
    fn open_external(host: &mut dyn SettingsHost, url: &str, tx: &mut Tx) { crate::open_external(host, url, tx); }
    #[inline]
    fn dialog_close_button(p: &Pal, key: &'static str, press: fn(&mut dyn SettingsHost, &mut Tx)) -> El {
        crate::dialog_close_button::<H>(p, key, move |s: &mut H, tx: &mut Tx| press(s, tx))
    }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> AboutHost for H {
    #[inline]
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost)) {
        split_bridge::with_settings_host_mut(host, f);
    }
    #[inline]
    fn open_external(host: &mut dyn SettingsHost, url: &str, tx: &mut Tx) {
        split_bridge::open_external(host, url, tx);
    }
    #[inline]
    fn dialog_close_button(p: &Pal, key: &'static str, press: fn(&mut dyn SettingsHost, &mut Tx)) -> El {
        split_bridge::dialog_close_button(p, key, press)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn build_version() -> &'static str { crate::build_version() }

#[cfg(target_arch = "wasm32")]
#[inline]
fn build_version() -> &'static str { split_bridge::build_version() }

fn wire_external_link<H: AboutHost>(el: El) -> El {
    el.on_link(|s: &mut H, url: &str, tx: &mut Tx| {
        <H as AboutHost>::with_host_mut(s, |h| <H as AboutHost>::open_external(h, url, tx));
    })
}

fn credit_line(p: &Pal, key: &str, words: String, entries: &[(String, String)], wire_link: fn(El) -> El) -> El {
    let hover = LinkPaint::new().color(p.text).underline(p.text);
    let mut el = text(words.clone()).key(key.to_owned()).font(BODY).color(p.faint).wrap().align(rune::Align::Center);
    let mut cursor = 0usize;
    for (label, url) in entries {
        if let Some(rel) = words[cursor..].find(label.as_str()) {
            let start = cursor + rel;
            let end = start + label.len();
            el = el.link(Link::new(start..end, url.clone()).role("link").label(label.clone()).hover(hover));
            cursor = end;
        }
    }
    wire_link(el)
}

pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::view(s, p)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view_impl::<H>(s, p)
    }
}

#[cfg(target_arch = "wasm32")]
#[inline]
fn view_any<H: 'static>(host: &dyn Any, p: &Pal) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else {
        return el();
    };
    view_impl::<H>(s, p)
}

fn view_impl<H: AboutHost>(s: &dyn SettingsHost, p: &Pal) -> El {
    let info = s.about_info();
    let version = if info.version.is_empty() { build_version().to_owned() } else { info.version };
    let label = t!("settings.about.version", version = version);
    let copied = s.is_copied("settings-about-version");
    let copy = label.clone();
    let version_button = row()
        .key("settings-about-version")
        .role("button")
        .label(if copied { t!("common.copied").to_owned() } else { format!("{label}, {}", t!("ui.message.copy")) })
        .help(if copied { t!("common.copied") } else { t!("ui.message.copy") })
        .help_above()
        .help_open(copied)
        .h(24.0)
        .my(-2.0)
        .px(6.0)
        .mx(-6.0)
        .radius(4.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .hover_group_focus()
        .hover(p.layer2)
        // The ring follows the hover fill, which reaches past the label (`settings.css`, opencode#65215).
        .focus_default(p)
        .on_press(move |s: &mut H, tx: &mut Tx| {
            <H as AboutHost>::with_host_mut(s, |h| copy_version(h, &copy, tx));
        })
        .child(text(label).font(BODY).color(p.muted).group_color(p.text));
    let link_hover = LinkPaint::new().color(p.text).underline(p.text);
    let site_words = t!("settings.about.website");
    let site = wire_external_link::<H>(
        text(site_words)
            .key("settings-about-site")
            .dir(rune::Direction::Ltr)
            .font(BODY)
            .color(p.faint)
            .link(Link::new(0..site_words.len(), "https://opencode.ai").role("link").label(site_words).hover(link_hover)),
    );
    let notices_words = t!("settings.about.notices.title");
    let notices = row()
        .key(notices::TRIGGER_KEY)
        .role("button")
        .label_static(notices_words)
        .cursor(Cursor::Pointer)
        .focus_default(p)
        .hover_group_focus()
        .radius(4.0)
        .on_press(|s: &mut H, tx: &mut Tx| {
            <H as AboutHost>::with_host_mut(s, |h| open_notices(h, tx));
        })
        .child(
            col()
                .child(text(notices_words).font(BODY).color(p.muted).group_color(p.text))
                .child(
                    el()
                        .pin(Some(0.0), None, Some(0.0), Some(1.0))
                        .h(1.0)
                        .fill(p.text)
                        .group_opacity(0.0, 1.0),
                ),
        );
    build_about_page(s, p, info.other_contributors, [version_button, site, notices], wire_external_link::<H>)
}

#[inline(never)]
fn build_about_page(s: &dyn SettingsHost, p: &Pal, others: u32, parts: [El; 3], wire_link: fn(El) -> El) -> El {
    let [version_button, site, notices] = parts;
    let line = |key: &str, words: &str, faint: bool| {
        text(words.to_owned())
            .key(key.to_owned())
            .font(BODY)
            .color(if faint { p.faint } else { p.muted })
            .wrap()
            .align(rune::Align::Center)
    };
    let others_label = opencode_i18n::plural!("settings.about.otherContributor", others);
    let mut writers: Vec<String> = WRITERS.iter().map(|w| (*w).to_owned()).collect();
    writers.push(others_label.clone());
    let mut writer_links: Vec<(String, String)> = WRITERS.iter().map(|w| ((*w).to_owned(), profile(w))).collect();
    writer_links.push((others_label, "https://github.com/anomalyco/opencode/graphs/contributors".to_owned()));
    let illustrator_links: Vec<(String, String)> = ILLUSTRATORS.iter().map(|w| ((*w).to_owned(), profile(w))).collect();
    let ink = p.muted;
    let (stem, weak) = (ink.alpha(ink.a * 0.2), ink.alpha(ink.a * 0.2 * 0.3));
    let wordmark = wordmark(&s.settings_pages().wordmark.letters, 178.0 / 234.0, stem, weak).key("settings-about-wordmark");
    let clipped = |key: &str, glyph: rune::IconSource, w: f32, h: f32| el().key(key.to_owned()).size(w, h).clip_soft(0.0).child(icon(glyph, w));
    #[cfg(not(target_arch = "wasm32"))]
    let brush = brush_native::icon().map(|ic| clipped("settings-about-anomaly-brush", ic.into(), 126.72, 48.384));
    #[cfg(target_arch = "wasm32")]
    let brush = brush_web::icon_for(s.waker()).map(|ic| clipped("settings-about-anomaly-brush", ic.into(), 126.72, 48.384));
    let heading = el()
        .key("settings-about-heading")
        .absolute(0.0, 0.0).w(1.0).h(1.0).clip_soft(0.0)
        .role("heading").level(1).label_static(t!("settings.tab.about"))
        .child(text(t!("settings.tab.about")).color(rune::Color::TRANSPARENT).nowrap());
    let content = col()
        .key("settings-about-content")
        .child(heading)
        .w_full()
        .max_w(560.0)
        .min_h(462.0)
        .pt(80.0)
        .pb(80.0)
        .gap(24.0)
        .items_center()
        .child(col().key("settings-about-intro").items_center().gap(14.0).child(version_button).child(line("license", t!("settings.about.license"), false)))
        .child(wordmark)
        .child(
            col()
                .key("settings-about-credits")
                .w_full()
                .items_center()
                .gap(16.0)
                .child(credit_line(p, "writers", t!("settings.about.writtenByNames", names = opencode_i18n::list(&writers)), &writer_links, wire_link))
                .child(credit_line(p, "illustrators", t!("settings.about.illustratedByNames", names = opencode_i18n::list(&ILLUSTRATORS)), &illustrator_links, wire_link)),
        )
        .child(
            col()
                .w_full()
                .items_center()
                .gap(16.0)
                .child(line("published", t!("settings.about.firstPublished"), false))
                .child(line("illustrated", t!("settings.about.firstIllustrated"), false)),
        )
        .child(site)
        .child(
            col()
                .key("settings-about-details")
                .w_full()
                .items_center()
                .gap(16.0)
                .child(line("description", t!("settings.about.description"), false))
                .child(line("trademark", t!("settings.about.trademark"), false))
                .child(line("typeset", t!("settings.about.typeset"), false))
                .child(notices),
        )
        .child(line("tagline", t!("settings.about.tagline"), false))
        .children(legal_icon().map(|ic| clipped("settings-about-legal", ic.into(), 109.2, 19.2)))
        .child(
            col()
                .key("settings-about-copyright")
                .w_full()
                .items_center()
                .gap(12.0)
                .child(line("copyright", t!("settings.about.copyright"), false))
                .children(brush),
        );
    col().key("settings-about").w_full().px(24.0).items_center().child(content)
}

/// The wordmark's letters, as `AnimatedWordmark` spells it: o p e n c o d e.
const TARGET: [u8; 8] = [0, 1, 2, 3, 4, 0, 5, 2];
/// The letters a scramble draws from: o, p, e, n, c, d.
const CHOICES: u8 = 6;
/// Each letter's rects in its 24 by 42 cell (`settings-about-letter-*`), `true` for its shadow.
type LetterRect = (u8, u8, u8, u8, bool);

const LETTERS: [&[LetterRect]; 6] = [
    &[(0, 6, 24, 6, false), (0, 12, 6, 24, false), (18, 12, 6, 24, false), (6, 30, 12, 6, false), (6, 18, 12, 12, true)],
    &[(0, 6, 24, 6, false), (0, 12, 6, 30, false), (18, 12, 6, 24, false), (6, 30, 12, 6, false), (6, 18, 12, 12, true)],
    &[(0, 6, 24, 6, false), (0, 12, 6, 24, false), (18, 12, 6, 12, false), (6, 18, 12, 6, false), (6, 30, 18, 6, false), (6, 24, 18, 6, true)],
    &[(0, 6, 18, 6, false), (0, 12, 6, 24, false), (18, 12, 6, 24, false), (6, 18, 12, 18, true)],
    &[(0, 6, 24, 6, false), (0, 12, 6, 18, false), (0, 30, 24, 6, false), (6, 18, 18, 12, true)],
    &[(0, 6, 18, 6, false), (18, 0, 6, 36, false), (0, 12, 6, 24, false), (6, 30, 12, 6, false), (6, 18, 12, 12, true)],
];
/// A scramble's step (`tick * 75` ms).
const TICK: f64 = 0.075;

/// Per-instance even `WakeKey` allocator (`0x0700_0A00_...`, step `+2`) for wordmark scramble ticks.
static NEXT_ABOUT_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0700_0A00_0000_0000);

/// The wordmark's letters while the page shows (`AnimatedWordmark`'s `active`): each opening
/// starts every letter on a random one, which changes each 75 ms tick until its own settle tick,
/// 6 to 13, then stays right. Under Reduce Motion it is spelled at once.
#[derive(Clone)]
pub struct Wordmark {
    pub letters: [u8; 8],
    scramble: Scramble,
    /// Interior-mutable so idle `poll` frames update the clock without dirtying `SETTINGS_PAGES`.
    clock: Cell<f64>,
    /// Preserved across `Clone` so `poll`'s scratch clone keeps the same runtime wake slot.
    wake_key: WakeKey,
    wake_armed: Cell<bool>,
    #[cfg(target_arch = "wasm32")]
    brush_rev: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scramble {
    Still,
    Pending { since: f64 },
    Running { start: f64, settles: [u8; 8], drawn: u8 },
}

#[derive(Default)]
struct Effects {
    drew: bool,
    wake: Option<f64>,
}

impl Default for Wordmark {
    fn default() -> Self {
        Wordmark {
            letters: TARGET,
            scramble: Scramble::Still,
            clock: Cell::new(0.0),
            wake_key: WakeKey::new(NEXT_ABOUT_WAKE_KEY.fetch_add(2, Ordering::Relaxed)),
            wake_armed: Cell::new(false),
            #[cfg(target_arch = "wasm32")]
            brush_rev: 0,
        }
    }
}

impl Wordmark {
    pub fn activate(&mut self, active: bool, now: f64) {
        self.clock.set(now);
        // Inline so eager `show_page` / `open_page` callers do not pull `step` into `settings.wasm`.
        self.scramble = if active { Scramble::Pending { since: now } } else { Scramble::Still };
        self.letters = TARGET;
    }

    /// Formats the current 8 letters as a string (for diagnostic traces).
    pub fn letters_string(&self) -> String {
        const NAMES: [char; 6] = ['o', 'p', 'e', 'n', 'c', 'd'];
        self.letters.iter().map(|&l| NAMES[usize::from(l) % NAMES.len()]).collect()
    }

    fn step(&mut self, now: f64, reduced: bool, mut next_unit: impl FnMut(u64) -> f64) -> Effects {
        match self.scramble {
            Scramble::Still => Effects::default(),
            _ if reduced => {
                self.scramble = Scramble::Still;
                let drew = self.letters != TARGET;
                self.letters = TARGET;
                Effects { drew, wake: None }
            }
            Scramble::Pending { since } => {
                let seed = now.to_bits();
                let starts: [u8; 8] = std::array::from_fn(|_| pick(&mut next_unit, seed, CHOICES));
                let settles: [u8; 8] = std::array::from_fn(|_| 6 + pick(&mut next_unit, seed, 8));
                self.letters = starts;
                self.scramble = Scramble::Running { start: since, settles, drawn: 0 };
                let fx = self.step(now, false, next_unit);
                Effects { drew: true, wake: fx.wake }
            }
            Scramble::Running { start, settles, drawn } => {
                let tick = ((now - start + 1e-9) / TICK).floor().clamp(0.0, 255.0) as u8;
                let last = settles.iter().copied().max().unwrap_or(0);
                let tick = tick.min(last);
                let seed = now.to_bits();
                for at in drawn + 1..=tick {
                    for i in 0..8 {
                        self.letters[i] = if at >= settles[i] { TARGET[i] } else { pick(&mut next_unit, seed, CHOICES) };
                    }
                }
                let drew = tick > drawn;
                if tick >= last {
                    self.scramble = Scramble::Still;
                    return Effects { drew, wake: None };
                }
                self.scramble = Scramble::Running { start, settles, drawn: tick.max(drawn) };
                Effects { drew, wake: Some(start + f64::from(tick + 1) * TICK) }
            }
        }
    }
}

thread_local! {
    static LOCAL_RNG: Cell<u64> = const { Cell::new(0) };
}

fn local_unit(seed: u64) -> f64 {
    LOCAL_RNG.with(|cell| {
        let mut s = cell.get();
        if s == 0 {
            s = seed | 1;
        }
        s ^= s >> 12;
        s ^= s << 25;
        s ^= s >> 27;
        cell.set(s);
        (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    })
}

fn pick(next_unit: &mut impl FnMut(u64) -> f64, seed: u64, below: u8) -> u8 {
    (next_unit(seed).clamp(0.0, 0.999_999_999_999) * f64::from(below)).floor() as u8
}

/// Runs the scramble on the app's clock: an opening's first letters, then each tick's.
pub fn poll(s: &mut dyn SettingsHost, now: f64, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::poll(s, now, tx)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        poll_impl(s, now, tx)
    }
}

fn poll_impl(s: &mut dyn SettingsHost, now: f64, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    let web_changed = poll_web_assets(s, tx);
    #[cfg(not(target_arch = "wasm32"))]
    let web_changed = false;
    let reduced = s.reduced_motion();
    let wm = &s.settings_pages().wordmark;
    if wm.scramble == Scramble::Still {
        wm.clock.set(now);
        if wm.wake_armed.get() {
            wm.wake_armed.set(false);
            tx.cancel_wake(wm.wake_key);
        }
        return web_changed;
    }
    let wake_key = wm.wake_key;
    let mut w = wm.clone();
    let fx = w.step(now, reduced, |seed| s.about_random_unit(seed).unwrap_or_else(|| local_unit(seed)));
    if fx.drew || w.scramble != wm.scramble || w.letters != wm.letters {
        w.clock.set(now);
        let letters = w.letters_string();
        s.settings_pages_mut().wordmark = w;
        s.on_wordmark_tick(now, &letters);
    } else {
        wm.clock.set(now);
    }
    if fx.drew {
        tx.instant();
    }
    let wm = &s.settings_pages().wordmark;
    match fx.wake {
        Some(due) if due.is_finite() => {
            wm.wake_armed.set(true);
            tx.wake_at_key(wake_key, due);
        }
        _ if wm.wake_armed.get() => {
            wm.wake_armed.set(false);
            tx.cancel_wake(wake_key);
        }
        _ => {}
    }
    fx.drew || web_changed
}

#[cfg(target_arch = "wasm32")]
pub(super) fn request_brush_on_open(waker: Option<rune::Waker>) {
    split_bridge::request_brush_on_open(waker);
}

#[cfg(target_arch = "wasm32")]
fn request_brush_on_open_impl(waker: Option<rune::Waker>) {
    brush_web::request_on_open(waker);
}

#[cfg(target_arch = "wasm32")]
fn poll_web_assets(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    let rev = brush_web::revision();
    if s.settings_pages().wordmark.brush_rev != rev {
        s.settings_pages_mut().wordmark.brush_rev = rev;
        changed = true;
    }
    if notices::poll(s) {
        changed = true;
    }
    if changed {
        tx.instant();
    }
    changed
}

#[cfg(target_arch = "wasm32")]
mod brush_web {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, PoisonError};

    use rune::{OwnedIcon, SvgLimits, Waker};

    const URL: &str = "assets/anomaly-brush.svg.body";
    /// Leaves room for the `<svg viewBox="0 0 110 110">...</svg>` wrapper within `LIMITS.max_svg_bytes`.
    const MAX_BYTES: u64 = (256 * 1024 - 64) as u64;
    /// Restricted sanitizer limits sized for `anomaly-brush.svg.body` (~73.0 KiB, 5 paths, max 2,411 cmds, 0.01 viewBox precision).
    const LIMITS: SvgLimits = SvgLimits {
        max_svg_bytes: 256 * 1024,
        max_output_bytes: 256 * 1024,
        max_path_bytes: 64 * 1024,
        max_path_commands: 4096,
        ..SvgLimits::DEFAULT_ICON
    };

    enum State {
        Unloaded,
        Loading(Option<Waker>),
        Ready(OwnedIcon),
        Failed,
    }

    enum Event {
        Request(Option<Waker>),
        Retry(Option<Waker>),
        Loaded(OwnedIcon),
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
            (State::Loading(waker), Event::Loaded(icon)) => {
                *state = State::Ready(icon);
                Effect::Wake(waker)
            }
            (State::Loading(_), Event::Failed) => {
                *state = State::Failed;
                Effect::None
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

    pub(super) fn icon_for(waker: Option<Waker>) -> Option<OwnedIcon> {
        let effect = {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            if let State::Ready(ic) = &*state {
                return Some(ic.clone());
            }
            step(&mut state, Event::Request(waker))
        };
        if matches!(effect, Effect::Fetch) {
            spawn_fetch();
        }
        None
    }

    fn spawn_fetch() {
        let started = opencode_kit::async_task::spawn_async("about-brush", async {
            let fetched = opencode_kit::client::Server::anonymous("")
                .get_bytes_with_limit(URL, MAX_BYTES)
                .await
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|body| {
                    let trimmed = body.trim();
                    if trimmed.is_empty() {
                        return None;
                    }
                    let wrapped = ["<svg viewBox=\"0 0 110 110\">", trimmed, "</svg>"].concat();
                    OwnedIcon::from_restricted_svg_with_limits("about-anomaly-brush", &wrapped, &LIMITS).ok()
                });
            let event = match fetched {
                Some(ic) => Event::Loaded(ic),
                None => Event::Failed,
            };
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
        });
        if started.is_err() {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            drop(step(&mut state, Event::Failed));
        }
    }
}

/// The wordmark spelling `letters`, `k` points a unit of its 234 by 42 grid, each letter 30 on.
/// Matches `.settings-about-wordmark { width: 178px; height: 32px; }` (avoiding `42 * 178/234 = 31.95`
/// flooring by 1 px at 1.5x scale).
fn wordmark(letters: &[u8; 8], k: f32, stem: rune::Color, weak: rune::Color) -> El {
    let mut logo = el().size((234.0 * k).round(), (42.0 * k).round()).dir(rune::Direction::Ltr).pixel_snap(false);
    let (mut ib, mut xb, mut yb, mut wb, mut hb) =
        ([0u8; 20], [0u8; 20], [0u8; 20], [0u8; 20], [0u8; 20]);
    for (i, &letter) in letters.iter().enumerate() {
        let idx = format_u64(i as u64, &mut ib);
        for &(x, y, w, h, shadow) in LETTERS[usize::from(letter) % LETTERS.len()] {
            logo = logo.child(
                with_stack_key_parts(
                    &[
                        "l",
                        idx,
                        "-",
                        format_u64(u64::from(x), &mut xb),
                        "-",
                        format_u64(u64::from(y), &mut yb),
                        "-",
                        format_u64(u64::from(w), &mut wb),
                        "-",
                        format_u64(u64::from(h), &mut hb),
                    ],
                    |key| el().key(key),
                )
                .absolute((f32::from(x) + i as f32 * 30.0) * k, f32::from(y) * k)
                .size(f32::from(w) * k, f32::from(h) * k)
                .fill(if shadow { weak } else { stem }),
            );
        }
    }
    logo
}
