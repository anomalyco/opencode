//! The prompt footer's context ring as a pixel image in one cell.
//!
//! Where the terminal has shown it draws kitty graphics Unicode placeholders and OpenTUI sends the cell as plain
//! text, the ring is text: the host sends each image once with a virtual placement, and the footer writes U+10EEEE
//! with row and column diacritics in a foreground colour that carries the image's id. That holds in Ghostty, and
//! inside tmux when tmux passes the images through to kitty or Ghostty. In kitty the footer shows the image
//! through OpenTUI's direct placement. Everywhere else it draws glyphs: a terminal may answer the graphics
//! query and still show no image placed this way, as xterm.js does, which would leave the cell empty.

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine;
use opencode_local::cli_config::{Info, SpinnerStyle};
use opencode_plugin::abi;
use opencode_tui_ui::motion::{KittyTarget, encode_kitty_command};
use opentui::native::{CapabilityFlags, Multiplexer};

use crate::prelude::*;

/// The images sent to the terminal for placeholders, and what the footer was last told.
#[derive(Default)]
pub(crate) struct Images {
    /// The cell size the images were drawn at.
    cell: Cell<Option<(u16, u16)>>,
    /// The id of each image sent, by its percent and colour.
    sent: RefCell<HashMap<(u8, abi::Rgba), u32>>,
    next: Cell<u32>,
    /// Inside tmux: whether it passes the images to a terminal that draws placeholders, once asked.
    tmux: Cell<Option<bool>>,
    asking: Cell<bool>,
    /// The answer the footer last read, so a cell size or capability the terminal reports later shows without
    /// another change.
    told: RefCell<Option<Value>>,
    /// The placeholder target and dimmed flag last observed by Quiet's live line.
    told_activity: Cell<Option<(Option<KittyTarget>, bool)>>,
    poll_timer: Cell<Option<TimerId>>,
    watching: Cell<bool>,
}

/// How the footer draws its context ring: `{ "placeholders": [w, h] }` or `{ "pixels": [w, h] }` with the cell's size in
/// pixels, or `"quarters"` where no image shows.
pub(crate) fn context_ring(tui: &Tui) -> Value {
    let first = tui.frame.ring.told.borrow().is_none();
    let answer = answer(tui);
    *tui.frame.ring.told.borrow_mut() = Some(answer.clone());
    if first && tui.frame.ring.poll_timer.get().is_none() {
        poll(tui, 20);
    }
    answer
}

fn answer(tui: &Tui) -> Value {
    watch(tui);
    if dimmed(tui) { Way::Glyphs.answer() } else { way(tui).answer() }
}

/// Whether a translucent layer dims the footer: a dialog's backdrop, the lost connection's, or the sidebar over the
/// transcript. No image dims with the cells around it: OpenTUI keeps a placeholder's foreground, which is its image's
/// id, and cuts a directly placed image out of the cells such a layer covers. A glyph dims as the text beside it does.
fn dimmed(tui: &Tui) -> bool {
    tui.dialogs.is_open() || crate::features::overlays::reconnecting_shown(tui) || tui.frame.sidebar_floats()
}

/// A layer that may dim the footer showed or went: before the next frame, has the footer ask again if the answer changed.
pub(crate) fn layered(tui: &Tui) {
    tui.app.defer(bind!(tui, |tui, _| {
        retell(&tui);
    }));
}

/// Whether spinners may use Kitty `U=1` Unicode placeholders (`terminal.spinner` is not `"braille"`).
pub(crate) fn graphic_spinner(tui: &Tui) -> bool {
    graphic_spinner_in(&tui.config().info)
}

fn graphic_spinner_in(info: &Info) -> bool {
    info.terminal.as_ref().and_then(|terminal| terminal.spinner) != Some(SpinnerStyle::Braille)
}

/// Reconciles placeholder watching and uploaded Kitty sprites when `terminal.spinner` changes live.
pub(crate) fn sync_spinner(tui: &Tui, before: &Info) {
    let graphic = graphic_spinner(tui);
    if graphic == graphic_spinner_in(before) {
        return;
    }
    if graphic {
        watch_placeholders(tui);
    } else {
        forget_placeholders(tui);
        let sprites = &tui.frame.activity;
        if !sprites.clear() && sprites.has_pending_deletes() {
            crate::routes::session::quiet::retry_flush(tui.app.clone(), sprites.clone(), tui.weak(), 40);
        }
    }
    tui.app.request_redraw();
}

/// Starts watching terminal capabilities, cell size, and tmux passthrough for Quiet's live line.
pub(crate) fn watch_placeholders(tui: &Tui) {
    if !graphic_spinner(tui) {
        return;
    }
    let _ = way(tui);
    tui.frame.ring.told_activity.set(Some(current_placeholders(tui)));
    watch(tui);
    poll(tui, 20);
}

/// The current Kitty `U=1` placeholder target (matching `decide`, plus `EXPLICIT_WIDTH` since OpenTUI 0.9.14 /
/// `opentui#2268` stopped wrapping single-cell `U+10EEEE` placeholders in OSC 66) and whether a translucent backdrop
/// currently dims the screen. Pure lookup safe to call during paint.
pub(crate) fn activity_placeholders(tui: &Tui) -> (Option<KittyTarget>, bool) {
    if !graphic_spinner(tui) {
        return (None, dimmed(tui));
    }
    let current = current_placeholders(tui);
    tui.frame.ring.told_activity.set(Some(current));
    current
}

/// Stops requesting redraws for Quiet's live line while no activity indicator is active.
pub(crate) fn forget_placeholders(tui: &Tui) {
    tui.frame.ring.told_activity.set(None);
    if tui.frame.ring.told.borrow().is_none()
        && let Some(timer) = tui.frame.ring.poll_timer.take()
    {
        tui.app.cancel_timer(timer);
    }
}

fn current_placeholders(tui: &Tui) -> (Option<KittyTarget>, bool) {
    if !graphic_spinner(tui) {
        return (None, dimmed(tui));
    }
    let fallback = tui.frame.ring.cell.get().or_else(|| tui.frame.activity.cell());
    // OpenTUI 0.9.14 (opentui#2268) leaves single-cell U+10EEEE placeholders outside OSC 66 explicit width.
    let target = match way_cached(tui, fallback, true) {
        Way::Placeholders(cell, tmux) => Some(KittyTarget { cell, tmux }),
        Way::Direct(_) | Way::Glyphs => None,
    };
    (target, dimmed(tui))
}

/// Has the footer (and Quiet's live line, when active) update if the answer changed; whether either did.
fn retell(tui: &Tui) -> bool {
    let told = tui.frame.ring.told.borrow().clone();
    let footer = told.is_some_and(|told| told != answer(tui));
    let activity = tui.frame.ring.told_activity.get().is_some_and(|prev| {
        let now = current_placeholders(tui);
        if prev != now {
            tui.frame.ring.told_activity.set(Some(now));
            true
        } else {
            false
        }
    });
    if footer {
        tell(tui);
    } else if activity {
        tui.app.request_redraw();
    }
    footer || activity
}

/// The id of the ring image at `percent` in `color`, sent to the terminal first if it has not been; `None` where
/// placeholders do not show or the terminal's queue refused the image.
pub(crate) fn image(tui: &Tui, percent: u8, color: abi::Rgba) -> Option<u32> {
    let Way::Placeholders(cell, tmux) = way(tui) else { return None };
    let images = &tui.frame.ring;
    if images.cell.get() != Some(cell) {
        forget(tui, tmux);
        images.cell.set(Some(cell));
    }
    if let Some(id) = images.sent.borrow().get(&(percent, color)) {
        return Some(*id);
    }
    // Themes switched back and forth: start over rather than keep every colour.
    if images.sent.borrow().len() >= 256 {
        forget(tui, tmux);
    }
    let id = image_id(std::process::id(), images.next.get());
    images.next.set(images.next.get() + 1);
    let rgba = crate::plugins::prompt_footer::ring_arc(cell.0, cell.1, color, percent.into());
    let payload = base64::engine::general_purpose::STANDARD.encode(rgba);
    let chunks: Vec<&[u8]> = payload.as_bytes().chunks(4096).collect();
    let mut bytes = Vec::with_capacity(payload.len() + 256);
    for (index, chunk) in chunks.iter().enumerate() {
        let more = u8::from(index + 1 < chunks.len());
        let control = match index {
            0 => format!("a=t,q=2,f=32,s={},v={},i={id},m={more}", cell.0, cell.1),
            _ => format!("m={more}"),
        };
        command(&mut bytes, &control, chunk, tmux);
    }
    // The virtual placement the placeholders show: one cell.
    command(&mut bytes, &format!("a=p,U=1,i={id},c=1,r=1,q=2"), b"", tmux);
    tui.app.session().write(&bytes).ok()?;
    images.sent.borrow_mut().insert((percent, color), id);
    Some(id)
}

/// The id of this process's `count`th image: 24 bits, which the placeholder's foreground carries whole, never 0. The
/// process id keeps two clients in one terminal (tmux panes share it) apart.
pub(crate) fn image_id(process: u32, count: u32) -> u32 {
    0x40_0000 | ((process & 0x3ff) << 12) | (count & 0xfff)
}

/// A program had the terminal: the images went with the alternate screen it left, except inside tmux, where the outer
/// terminal keeps them. Deletes them and has the footer ask again.
pub(crate) fn lost(tui: &Tui) {
    forget(tui, matches!(way(tui), Way::Placeholders(_, true)));
    tui.frame.activity.lost();
    tell(tui);
}

/// How the ring can show here.
enum Way {
    /// Unicode placeholders in a cell this size, through tmux when true.
    Placeholders((u16, u16), bool),
    /// OpenTUI's direct placement.
    Direct((u16, u16)),
    Glyphs,
}

impl Way {
    fn answer(&self) -> Value {
        match self {
            Way::Placeholders((width, height), _) => json!({ "placeholders": [width, height] }),
            Way::Direct((width, height)) => json!({ "pixels": [width, height] }),
            Way::Glyphs => json!("quarters"),
        }
    }
}

fn way(tui: &Tui) -> Way {
    let Ok(capabilities) = tui.app.session().capabilities() else { return Way::Glyphs };
    if tui.frame.ring.tmux.get().is_none() && capabilities.multiplexer == Multiplexer::Tmux {
        ask_tmux(tui);
    }
    way_cached(tui, tui.frame.ring.cell.get(), false)
}

fn way_cached(tui: &Tui, fallback_cell: Option<(u16, u16)>, allow_explicit_width: bool) -> Way {
    let Ok(capabilities) = tui.app.session().capabilities() else { return Way::Glyphs };
    let flags = capabilities.flags;
    let told = Told {
        multiplexer: capabilities.multiplexer,
        graphics: flags.contains(CapabilityFlags::KITTY_GRAPHICS),
        explicit_width: flags.contains(CapabilityFlags::EXPLICIT_WIDTH),
        true_colour: flags.contains(CapabilityFlags::RGB),
        named: capabilities
            .from_xtversion
            .then_some((capabilities.terminal_name.as_str(), capabilities.terminal_version.as_str())),
    };
    decide_way(&told, measured_cell(tui).or(fallback_cell), tui.frame.ring.tmux.get(), allow_explicit_width)
}

fn decide_way(told: &Told<'_>, cell: Option<(u16, u16)>, tmux: Option<bool>, allow_explicit_width: bool) -> Way {
    let told = Told { explicit_width: !allow_explicit_width && told.explicit_width, ..*told };
    decide(&told, cell, tmux)
}

/// What the terminal has told about itself, from OpenTUI's capabilities.
#[derive(Clone, Copy)]
struct Told<'a> {
    multiplexer: Multiplexer,
    /// It answered the kitty graphics query.
    graphics: bool,
    /// OpenTUI writes text to it with an explicit width (OSC 66).
    explicit_width: bool,
    /// OpenTUI writes colours to it in 24 bits.
    true_colour: bool,
    /// Its name and version, from its XTVERSION reply.
    named: Option<(&'a str, &'a str)>,
}

/// How the ring can show, from what the terminal `told`, the cell's size in pixels, and, inside tmux, whether tmux
/// passes images to a terminal that draws placeholders (`None` until asked). A placeholder's image id is its
/// foreground's 24-bit colour, so a placeholder needs true colour.
fn decide(told: &Told<'_>, cell: Option<(u16, u16)>, tmux: Option<bool>) -> Way {
    let Some(cell) = cell else { return Way::Glyphs };
    match told.multiplexer {
        // The terminal answered the graphics query and named itself in XTVERSION as one that draws placeholders.
        // Where OpenTUI sends text with an explicit
        // width (OSC 66: kitty since 0.40) it wraps every cell that is not ASCII in it, and inside it kitty draws no
        // image, so the image takes OpenTUI's direct placement there.
        Multiplexer::None if told.graphics => match told.named {
            Some((name, version)) if told.true_colour && !told.explicit_width && placeholders(name, version) => {
                Way::Placeholders(cell, false)
            }
            Some((name, _)) if DIRECT.iter().any(|known| name.eq_ignore_ascii_case(known)) => Way::Direct(cell),
            _ => Way::Glyphs,
        },
        // Only tmux directly around the client, as its own XTVERSION reply says: a multiplexer inside tmux would hide
        // it.
        Multiplexer::Tmux
            if told.true_colour
                && told.named.is_some_and(|(name, _)| name.eq_ignore_ascii_case("tmux"))
                && tmux == Some(true) =>
        {
            Way::Placeholders(cell, true)
        }
        _ => Way::Glyphs,
    }
}

/// The terminals seen to show a directly placed image, by their XTVERSION name.
const DIRECT: [&str; 2] = ["kitty", "ghostty"];

/// Whether the terminal `name` at `version`, from its XTVERSION reply, draws Unicode placeholders: kitty since 0.28,
/// and every public Ghostty (its nightly builds say `0.0.0-<date>`).
fn placeholders(name: &str, version: &str) -> bool {
    let number = |part: Option<&str>| part.and_then(|part| part.parse::<u32>().ok()).unwrap_or(0);
    let mut parts = version.split(['.', '-', '+', ' ']);
    match name.to_ascii_lowercase().as_str() {
        "kitty" => (number(parts.next()), number(parts.next())) >= (0, 28),
        "ghostty" => true,
        _ => false,
    }
}

/// The cell's size in pixels, as the terminal last reported it (before falling back to a cached image cell).
fn measured_cell(tui: &Tui) -> Option<(u16, u16)> {
    let (columns, rows) = tui.app.size();
    tui.app
        .session()
        .resolution()
        .filter(|_| columns > 0 && rows > 0)
        .map(|(width, height)| (width / u32::from(columns), height / u32::from(rows)))
        .filter(|(width, height)| (1..=256).contains(width) && (1..=256).contains(height))
        .map(|(width, height)| (width as u16, height as u16))
}

/// Asks tmux, once, which terminal its client runs in and whether it passes the images through. tmux answers the
/// graphics query for no pane, so the outer terminal's own XTVERSION reply, which tmux keeps as `client_termtype`,
/// has to name kitty or Ghostty; tmux has to pass escape sequences through (`allow-passthrough`) and give the client
/// true colour (`RGB`), which carries the image id.
fn ask_tmux(tui: &Tui) {
    if tui.frame.ring.asking.replace(true) {
        return;
    }
    let pane = std::env::var("TMUX_PANE").unwrap_or_default();
    // A tmux that cannot be asked passes nothing; that is no error to show.
    let ask = async move {
        let tmux = |args: &[&str]| {
            let mut command = tokio::process::Command::new("tmux");
            opencode_util::strip_otel_env(command.as_std_mut());
            command.args(args).output()
        };
        let client = tmux(&["display-message", "-p", "-t", &pane, "#{client_termtype}\t#{client_termfeatures}"]).await;
        let passthrough = tmux(&["show-options", "-Apv", "-t", &pane, "allow-passthrough"]).await;
        Ok::<_, std::convert::Infallible>(match (client, passthrough) {
            (Ok(client), Ok(passthrough)) => {
                passes(&String::from_utf8_lossy(&client.stdout), &String::from_utf8_lossy(&passthrough.stdout))
            }
            _ => false,
        })
    };
    tui.request(ask, |tui, through| {
        tui.frame.ring.tmux.set(Some(through));
        if through {
            tell(tui);
        }
    });
}

/// Whether tmux's answers qualify: `client` is `#{client_termtype}\t#{client_termfeatures}`, such as
/// `kitty(0.49.2)\tRGB,sync` or `ghostty 1.2.3\tRGB`, and `passthrough` the value of `allow-passthrough`.
fn passes(client: &str, passthrough: &str) -> bool {
    let (termtype, features) = client.trim_end().split_once('\t').unwrap_or_default();
    let (name, version) = termtype.split_once(['(', ' ']).unwrap_or((termtype, ""));
    placeholders(name, version.trim_end_matches(')'))
        && features.split(',').any(|feature| feature == "RGB")
        && matches!(passthrough.lines().last().unwrap_or_default().trim(), "on" | "all")
}

/// Deletes the images sent, with their data.
fn forget(tui: &Tui, tmux: bool) {
    let mut bytes = Vec::new();
    for id in tui.frame.ring.sent.borrow_mut().drain().map(|(_, id)| id) {
        command(&mut bytes, &format!("a=d,d=I,i={id},q=2"), b"", tmux);
    }
    if !bytes.is_empty() {
        let _ = tui.app.session().write(&bytes);
    }
}

/// Appends a kitty graphics command, inside tmux's passthrough when `tmux`.
fn command(bytes: &mut Vec<u8>, control: &str, payload: &[u8], tmux: bool) {
    encode_kitty_command(bytes, control, payload, tmux);
}

/// Once at start and after each resize, waits a while for the terminal to report its cell size and capabilities,
/// which OpenTUI reports as no event, and has the footer ask again when the answer changed.
fn watch(tui: &Tui) {
    if tui.frame.ring.watching.replace(true) {
        return;
    }
    poll(tui, 20);
    tui.app.on_resize(bind!(tui, |tui, _, _, _| poll(&tui, 10)));
}

fn poll(tui: &Tui, left: u8) {
    if let Some(timer) = tui.frame.ring.poll_timer.take() {
        tui.app.cancel_timer(timer);
    }
    if tui.frame.ring.told.borrow().is_none() && tui.frame.ring.told_activity.get().is_none() {
        return;
    }
    let timer = tui.app.set_timeout(
        Duration::from_millis(150),
        bind!(tui, |tui, _| {
            tui.frame.ring.poll_timer.set(None);
            if !retell(&tui) && left > 1 {
                poll(&tui, left - 1);
            }
        }),
    );
    tui.frame.ring.poll_timer.set(Some(timer));
}

/// Has the footer ask again.
fn tell(tui: &Tui) {
    crate::plugins::host::tell_size(tui);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A placeholder cell goes only to a terminal that qualified, over every combination of what it tells: its
    /// XTVERSION name and version, the graphics answer, explicit width, true colour, the multiplexer, the cell size,
    /// and inside tmux what tmux says of its client and passthrough.
    #[test]
    fn placeholders_show_only_where_the_terminal_qualified() {
        let terminals = [
            ("kitty", "0.49.2"),
            ("kitty", "0.27.0"),
            ("ghostty", "1.2.3"),
            ("ghostty", "0.0.0-20261116.r18851"),
            ("WezTerm", "20240203-110809-5046fc22"),
            ("tmux", "3.8"),
            ("foot", "1.28.0"),
            ("xterm.js", "6.1.0"),
        ];
        let draws = ["kitty 0.49.2", "ghostty 1.2.3", "ghostty 0.0.0-20261116.r18851"];
        let clients = [
            "kitty(0.49.2)\tRGB,sync",
            "kitty(0.27.0)\tRGB",
            "ghostty 1.2.3\tsync,RGB",
            "ghostty 1.2.3\tsync",
            "WezTerm 20240203\tRGB",
            "\t",
        ];
        let answers: Vec<Option<bool>> = clients
            .iter()
            .flat_map(|client| ["on\n", "all\n", "off\n", ""].map(|passthrough| Some(passes(client, passthrough))))
            .chain([None])
            .collect();
        let multiplexers =
            [Multiplexer::None, Multiplexer::Tmux, Multiplexer::Zellij, Multiplexer::Screen, Multiplexer::Unknown];
        let (mut outside, mut through) = (0, 0);
        for named in terminals.map(Some).into_iter().chain([None]) {
            for multiplexer in multiplexers {
                for bits in 0..8 {
                    let told = Told {
                        multiplexer,
                        graphics: bits & 1 != 0,
                        explicit_width: bits & 2 != 0,
                        true_colour: bits & 4 != 0,
                        named,
                    };
                    for (tmux, cell) in answers.iter().flat_map(|tmux| [(*tmux, None), (*tmux, Some((19, 40)))]) {
                        let qualified = cell.is_some()
                            && told.true_colour
                            && match (multiplexer, named) {
                                (Multiplexer::None, Some((name, version))) => {
                                    told.graphics
                                        && !told.explicit_width
                                        && draws.contains(&format!("{name} {version}").as_str())
                                }
                                (Multiplexer::Tmux, Some((name, _))) => name == "tmux" && tmux == Some(true),
                                _ => false,
                            };
                        match decide(&told, cell, tmux) {
                            Way::Placeholders(_, inside) => {
                                assert!(qualified, "{named:?} {multiplexer:?} {bits} {cell:?} {tmux:?}");
                                assert_eq!(inside, multiplexer == Multiplexer::Tmux);
                                outside += usize::from(!inside);
                                through += usize::from(inside);
                            }
                            Way::Direct(_) => {
                                assert!(multiplexer == Multiplexer::None && told.graphics);
                                let shows = |(name, _): (&str, &str)| ["kitty", "ghostty"].contains(&name);
                                assert!(named.is_some_and(shows), "{named:?} may leave the cell empty");
                            }
                            Way::Glyphs => {}
                        }
                    }
                }
            }
        }
        // The terminals that do qualify get them: Ghostty, and kitty or Ghostty through tmux with passthrough.
        assert!(outside > 0 && through > 0, "{outside} {through}");
        for client in ["kitty(0.49.2)\tRGB,sync", "ghostty 1.2.3\tsync,RGB"] {
            assert!(passes(client, "on\n") && passes(client, "all\n") && !passes(client, "off\n"));
        }
    }

    #[test]
    fn activity_placeholders_allow_explicit_width_on_ghostty_and_kitty() {
        let way_of = |name, version, rgb, allow_explicit_width| {
            let told = Told {
                multiplexer: Multiplexer::None,
                graphics: true,
                explicit_width: true,
                true_colour: rgb,
                named: Some((name, version)),
            };
            decide_way(&told, Some((19, 40)), None, allow_explicit_width)
        };
        for (name, version) in [("ghostty", "0.0.0-20261116.r18851"), ("kitty", "0.49.2")] {
            assert!(matches!(way_of(name, version, true, false), Way::Direct((19, 40))));
            assert!(matches!(way_of(name, version, true, true), Way::Placeholders((19, 40), false)));
        }
        assert!(!matches!(way_of("kitty", "0.27.0", true, true), Way::Placeholders(..)));
        assert!(!matches!(way_of("ghostty", "0.0.0-20261116.r18851", false, true), Way::Placeholders(..)));
        assert!(!matches!(way_of("xterm.js", "6.1.0", true, true), Way::Placeholders(..)));
    }

    #[test]
    fn braille_spinner_skips_placeholders_and_clears_on_live_toggle() {
        let mount = |spinner: Option<SpinnerStyle>| {
            let app = opentui::testing::TestApp::new(40, 12);
            let mut info = Info { animations: Some(false), ..Info::default() };
            if spinner.is_some() {
                info.terminal = Some(opencode_local::cli_config::Terminal { spinner, ..Default::default() });
            }
            let client = opencode_api::client::Client::with_transport(
                "http://opencode.local",
                std::sync::Arc::new(opencode_api::memory::Memory::new(Vec::new())),
            )
            .unwrap();
            let deps = crate::app::Deps {
                client,
                directory: "/project".into(),
                config: opencode_local::cli_config::Resolved::new(info, |_| None),
                roots: None,
                route: Route::Home,
                continue_: false,
                events: false,
                builtins: Vec::new(),
            };
            let tui = crate::app::mount(&app, deps);
            (app, tui)
        };

        let (_braille_app, braille) = mount(Some(SpinnerStyle::Braille));
        assert!(!graphic_spinner(&braille));
        assert!(!braille.frame.ring.asking.get());
        watch_placeholders(&braille);
        assert!(activity_placeholders(&braille).0.is_none());
        assert!(braille.frame.ring.told_activity.get().is_none());
        assert_eq!(braille.frame.ring.watching.get(), braille.frame.ring.told.borrow().is_some());
        assert!(braille.frame.ring.told.borrow().is_some() || braille.frame.ring.poll_timer.get().is_none());

        let (_auto_app, auto) = mount(None);
        assert!(graphic_spinner(&auto));
        assert!(auto.frame.ring.told_activity.get().is_some());
        let target = KittyTarget { cell: (10, 20), tmux: false };
        assert!(auto.frame.activity.pump_colored(
            opencode_tui_ui::motion::ActivityState::Thinking,
            Color::rgb(200, 200, 200),
            Color::rgb(0, 0, 0),
            Some(target),
            false,
        ));
        assert_eq!(auto.frame.activity.cell(), Some((10, 20)));

        crate::dialogs::settings::update(&auto, |draft| {
            crate::dialogs::settings::set_path(draft, &["terminal", "spinner"], json!("braille"));
        });
        assert!(!graphic_spinner(&auto));
        assert!(auto.frame.ring.told_activity.get().is_none());
        assert!(auto.frame.ring.told.borrow().is_some() || auto.frame.ring.poll_timer.get().is_none());
        assert_eq!(auto.frame.activity.cell(), None);

        crate::dialogs::settings::update(&auto, |draft| {
            crate::dialogs::settings::set_path(draft, &["terminal", "spinner"], json!("auto"));
        });
        assert!(graphic_spinner(&auto));
        assert!(auto.frame.ring.told_activity.get().is_some());
    }
}
