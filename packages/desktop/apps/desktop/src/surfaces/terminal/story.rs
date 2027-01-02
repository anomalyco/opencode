//! Storybook stage (`⌘⇧D`) for `"Terminal/Pane"` with recorded streams (`Build output`, `htop`,
//! `Colors & Unicode`, and `Scrollback`).

use opencode_feature_terminal_surface::TerminalTab;
use rune::{El, Play, col, el};
use rune_knobs::Group;
use terminal::{RestoreState, ScrollOp, TerminalConfig};

use super::grid::{
    PAD_X, PAD_Y, cell_metrics, cell_metrics_at, render_terminal_pane, scale_cell_height,
    terminal_font_style,
};
use super::streams::{
    BUILD_BURST, BUILD_STREAM, COLORS_UNICODE_STREAM, HTOP_STREAM, HTOP_TICK_STREAM,
    cat_lines_stream, editor_stream, editor_tick_stream,
};
use super::{StoryStageEvent, TERM_LINE_HEIGHT, TERM_SIZE, TERMINAL_KNOBS, theme_from_pal};
use crate::App;
use crate::palette::{Pal, pal};
use crate::stories::{Story, Trigger, replay, stage};

pub const TERMINAL_VARIANTS: &[(&str, usize)] = &[
    ("Build output", 0),
    ("htop", 1),
    ("Colors & Unicode", 2),
    ("Scrollback", 3),
    ("Editor", 4),
];

const STORY_GROUPS: &[Group] = &[Group::new("Terminal", "stage", TERMINAL_KNOBS)];

pub const TERMINAL_KEYS: &[Trigger] = &[
    replay(setup_story),
    Trigger::key('u', "Stream update", stream_update),
    Trigger::key('s', "Scroll up", scroll_up),
    Trigger::key('b', "Scroll to bottom", scroll_bottom),
    Trigger::key('n', "New terminal tab", new_tab),
    Trigger::key('p', "Paste a script", paste_script),
    Trigger::key('l', "Confirm OSC 8 link", spoofed_osc8_link),
];

const STORY_WS: &str = "story\0/workspace/lumen";
const STORY_MAX_W: f32 = 720.0;
const STORY_MAX_H: f32 = 440.0;

fn story_card_size(zoom: f32) -> (f32, f32) {
    let z = zoom.max(0.5);
    let w = ((814.0 / z) - 48.0).clamp(320.0, STORY_MAX_W);
    let h = ((820.0 / z) - 48.0).clamp(240.0, STORY_MAX_H);
    (w, h)
}

pub fn init_story(s: &mut App) {
    crate::open_scene(s);
    s.finish_stream();
    let term = s.kernel.slots.get_mut(&super::TERMINAL);
    term.workspaces.clear();
    term.lru_order.clear();
    term.story.step(StoryStageEvent::Build { variant: *s.fixture_run.variant });
    term.reset_blink(*s.clock);

    let theme = theme_from_pal(&pal(s.terminal_dark()));
    let (font_size, line_height) = if cfg!(feature = "knobs") {
        (s.diag.knobs.get(&TERM_SIZE), s.diag.knobs.get(&TERM_LINE_HEIGHT))
    } else {
        (f32::from(s.settings.terminal_font_size), f32::from(s.settings.terminal_line_height) / 100.0)
    };
    let (choice, style) = terminal_font_style(&s.diag.knobs, font_size);
    let (card_w, card_h) = story_card_size(*s.zoom);
    let (cw, ch, cols, rows) = if *s.fixture_run.variant == 4 {
        // Match `render_terminal_pane`'s 2x grid fit so the static editor frame fills every row.
        let (cw, ch) = cell_metrics_at(choice, style, 2.0);
        let ch = scale_cell_height(ch, line_height, 2.0);
        let cols = (((card_w - PAD_X * 2.0) / cw).floor() as u16).clamp(10, 500);
        let rows = (((card_h - PAD_Y * 2.0) / ch).floor() as u16).clamp(2, 240);
        (cw, ch, cols, rows)
    } else {
        let (cw, ch) = cell_metrics(choice, style);
        let ch = scale_cell_height(ch, line_height, 1.0);
        let cols = (((card_w - 32.0) / cw).floor() as u16).clamp(36, 200);
        let rows = (((card_h - 54.0) / ch).floor() as u16).clamp(8, 80);
        (cw, ch, cols, rows)
    };
    let restore = |buffer, scroll_y| Some(RestoreState { buffer, cols: Some(cols), rows: Some(rows), scroll_y, cursor: None });
    let config = |theme| TerminalConfig {
        cols,
        rows,
        cell_w_px: (cw * 2.0).round() as u32,
        cell_h_px: (ch * 2.0).round() as u32,
        scrollback_lines: 10_000,
        theme,
    };

    let (title, bytes): (&str, Vec<u8>) = match *s.fixture_run.variant {
        1 => ("htop", HTOP_STREAM.to_vec()),
        2 => ("Colors & Unicode", COLORS_UNICODE_STREAM.to_vec()),
        3 => ("build.log", cat_lines_stream(1_500)),
        4 => ("hx src/main.rs", editor_stream(cols, rows)),
        _ => ("Terminal 1", BUILD_STREAM.to_vec()),
    };
    let scroll_y = (s.fixture_run.variant == 3).then_some(720);
    s.insert_stream_terminal(STORY_WS, "term_1", title, 1, config(theme.clone()), restore(bytes, scroll_y), b"");

    if s.fixture_run.variant == 0 {
        let log = b"\x1b[32mINFO\x1b[0m listening on http://127.0.0.1:4096\r\n".to_vec();
        s.insert_stream_terminal(STORY_WS, "term_2", "Server log", 2, config(theme), restore(log, None), b"");
        s.select_terminal_tab(STORY_WS, "term_1");
    }
}

fn setup_story(s: &mut App, _play: &mut Play<'_, App>) {
    init_story(s);
}

/// The story workspace's active tab.
fn active_tab(s: &App) -> Option<&TerminalTab> {
    let ws = s.kernel.slots.get(&super::TERMINAL).workspaces.get(STORY_WS)?;
    let active = ws.active.as_deref()?;
    ws.tabs.iter().find(|t| t.id == active)
}

fn stream_update(s: &mut App, _play: &mut Play<'_, App>) {
    let Some(tab) = active_tab(s) else { return };
    let Some(stream) = tab.backend.stream() else { return };
    if s.fixture_run.variant == 4 {
        let snap = tab.session.peek();
        stream.feed(editor_tick_stream(snap.cols, snap.rows));
        return;
    }
    let payload = if s.fixture_run.variant == 1 { HTOP_TICK_STREAM } else { BUILD_BURST };
    stream.feed(payload);
}

fn scroll_up(s: &mut App, _play: &mut Play<'_, App>) {
    if let Some(tab) = active_tab(s) {
        tab.session.scroll(ScrollOp::Delta(-12));
    }
}

fn scroll_bottom(s: &mut App, _play: &mut Play<'_, App>) {
    if let Some(tab) = active_tab(s) {
        tab.session.scroll(ScrollOp::Bottom);
    }
}

/// A three-line script pasted into the story's shell, which hasn't asked for bracketed paste:
/// the terminal asks before it runs (`paste.rs`).
fn paste_script(s: &mut App, play: &mut Play<'_, App>) {
    let Some(tab) = s.kernel.slots.get(&super::TERMINAL).workspaces.get(STORY_WS).and_then(|ws| ws.active.clone()) else { return };
    let script = "git fetch origin\r\ngit reset --hard origin/main\r\ncargo build --release\r\n".to_owned();
    s.paste_into_terminal(STORY_WS, &tab, script, play);
}

/// A mismatched OSC 8 hyperlink clicked in the terminal (`osc8.rs`).
fn spoofed_osc8_link(s: &mut App, play: &mut Play<'_, App>) {
    use opencode_feature_terminal_surface::osc8;
    let pending = osc8::Pending {
        ws: STORY_WS.to_owned(),
        sid: "story".to_owned(),
        visible: "https://docs.example.com".to_owned(),
        url: "https://evil.example/phish?next=login".to_owned(),
        shift: false,
    };
    osc8::ask(s, pending, play);
}

fn new_tab(s: &mut App, _play: &mut Play<'_, App>) {
    s.new_terminal_in(STORY_WS);
}

pub fn view_card(s: &App, p: &Pal) -> El {
    let term = s.kernel.slots.get(&super::TERMINAL);
    term.painted_dark.set(Some(p.dark));
    let (card_w, card_h) = story_card_size(*s.zoom);
    let inner = render_terminal_pane(s, p, STORY_WS, None, (card_w, card_h), 2.0, term.story.is_focused(), true);
    col()
        .key("story-terminal")
        .w_full()
        .max_w(card_w)
        .h_full()
        .max_h(card_h)
        .radius(10.0)
        .fill(p.bg_base)
        .shadow(2.0, 4.0, p.shadow)
        .shadow(1.0, 2.0, p.shadow)
        .child(col().w_full().h_full().clip_rounded(10.0).child(inner))
        .child(el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(10.0).box_shadow(Pal::ring_out(p.ring)).inert())
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story {
        path: "Terminal/Pane",
        scene: |s| {
            init_story(s);
            stage(s, view_card);
        },
        knobs: STORY_GROUPS,
        keys: TERMINAL_KEYS,
        variants: TERMINAL_VARIANTS,
    },
]);
