//! Storybook stage for the shared Compact Square keycap primitive (`Components/Keycaps`):
//! command-palette column alignment (`⌥ ↑`, `⌥ ↓`, `⌃ \``, `⌥ ⌘ B`, `⌘ K`, `⌘ ,`, `Esc`) across
//! resting and highlighted rows, `Size::Md` (`18×18`) vs `Size::Sm` (`15×15`), multi-character
//! chords (`Ctrl Shift B`, `Alt ↑`, `Ctrl \``), and optical glyph centering (`\``, `⌃`, `~`, `-`,
//! `'`, `,`, `.`, `⏎`, `⇧`, `⌘`, `⌥`).

use std::cell::Cell;

use opencode_ui::keycap::{self, Size, Tone};
use rune::{Color, El, Play, TextStyle, col, el, row, spacer, text};

use crate::App;
use crate::palette::{Elevate as _, Pal, pal};
use crate::stories::{Story, Trigger, replay, stage};
use crate::view::UI;

const GROUP_LABEL: TextStyle = TextStyle::new(11.5, 500.0).lh(16.0);
const CAPTION: TextStyle = TextStyle::new(10.5, 530.0).lh(14.0).tracking(0.04);
const PILL_TEXT: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);

const VARIANTS: &[(&str, usize)] = &[
    ("Dark & light", 0),
    ("Dark", 1),
    ("Light", 2),
];

const KEYS: &[Trigger] = &[
    replay(|_, _| ACTIVE.set(2)),
    Trigger { key: 'n', label: "Step highlighted row", run: step_row },
];

thread_local! {
    static ACTIVE: Cell<usize> = const { Cell::new(2) };
}

const PALETTE_ROWS: &[(&str, &[&str])] = &[
    ("Previous session", &["⌥", "↑"]),
    ("Next session", &["⌥", "↓"]),
    ("Toggle terminal", &["⌃", "`"]),
    ("Toggle review", &["⌥", "⌘", "B"]),
    ("Search sessions", &["⌘", "K"]),
    ("Open settings", &["⌘", ","]),
    ("Close", &["Esc"]),
];

const SYMBOLS: &[&str] = &["`", "⌃", "~", "-", "'", ",", ".", "⏎", "⇧", "⌘", "⌥", "↑", "↓", "B"];

fn step_row(_: &mut App, _: &mut Play<App>) {
    ACTIVE.set((ACTIVE.get() + 1) % PALETTE_ROWS.len());
}

fn specimen(p: &Pal, id: &str, active: usize) -> El {
    let mut list = col().key(format!("{id}-palette")).w_full().padding(6.0).radius(10.0).fill(p.bg_base).elevate(p.floating);
    list = list.child(row().h(22.0).px(8.0).center_y().child(text("Commands").font(GROUP_LABEL).color(p.faint)));
    for (idx, &(title, keys)) in PALETTE_ROWS.iter().enumerate() {
        let lit = idx == active;
        let tone = if lit { Tone::Selected } else { Tone::Row };
        list = list.child(
            row()
                .key(format!("{id}-row-{idx}"))
                .w_full()
                .h(28.0)
                .pl(8.0)
                .pr(6.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(if lit { p.row_active } else { Color::TRANSPARENT })
                .child(text(title).font(UI).color(p.text))
                .child(spacer())
                .child(keycap::chord(p, keys, Size::Md, tone)),
        );
    }

    let pill = |label: &'static str, keys: &[&str], tone: Tone| {
        row()
            .h(24.0)
            .px(6.0)
            .gap(6.0)
            .center_y()
            .radius(4.0)
            .fill(p.hover)
            .child(text(label).font(PILL_TEXT).color(p.faint))
            .child(keycap::chord(p, keys, Size::Sm, tone))
    };

    let compact_row = row()
        .w_full()
        .gap(8.0)
        .flex_wrap()
        .center_y()
        .child(pill("Queue", &["⌘", "⏎"], Tone::Row))
        .child(pill("Main session", &["Esc"], Tone::Row))
        .child(pill("Group", &["⌘", "G"], Tone::Quiet))
        .child(keycap::cap(p, "1", Size::Sm, Tone::Row))
        .child(keycap::cap(p, "2", Size::Sm, Tone::Outline));

    let multi_row = row()
        .w_full()
        .gap(10.0)
        .flex_wrap()
        .center_y()
        .child(keycap::chord(p, ["Ctrl", "Shift", "B"], Size::Md, Tone::Row))
        .child(keycap::chord(p, ["Alt", "↑"], Size::Md, Tone::Row))
        .child(keycap::chord(p, ["Ctrl", "`"], Size::Md, Tone::Selected));

    let symbols_row = SYMBOLS.iter().fold(row().w_full().gap(3.0).flex_wrap().center_y(), |r, &g| {
        r.child(keycap::cap(p, g, Size::Md, Tone::Row))
    });

    let section = |title: &'static str, body: El| {
        col()
            .w_full()
            .gap(6.0)
            .child(text(title).font(CAPTION).color(p.faint))
            .child(body)
    };

    col()
        .key(id.to_owned())
        .w(360.0)
        .padding(14.0)
        .gap(12.0)
        .radius(12.0)
        .fill(p.bg_deep)
        .child(el().w_full().child(list))
        .child(section("COMPACT (15×15 SM) & BADGES", compact_row))
        .child(section("MULTI-CHAR (WIN / LINUX)", multi_row))
        .child(section("OPTICAL GLYPH CENTERING (18×18 MD)", symbols_row))
}

fn view(s: &App, p: &Pal) -> El {
    let active = ACTIVE.get();
    match *s.fixture_run.variant {
        1 => specimen(&pal(true), "story-keycaps-dark", active),
        2 => specimen(&pal(false), "story-keycaps-light", active),
        _ => {
            let _ = p;
            row()
                .key("story-keycaps")
                .gap(20.0)
                .items_start()
                .child(specimen(&pal(true), "story-keycaps-dark", active))
                .child(specimen(&pal(false), "story-keycaps-light", active))
        }
    }
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Components/Keycaps", scene: |s| stage(s, view), knobs: &[], keys: KEYS, variants: VARIANTS },
]);
