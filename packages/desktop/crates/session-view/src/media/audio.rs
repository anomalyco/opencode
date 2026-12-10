//! Click-to-load inline audio players for reply and turn media galleries
//! (`opencode#68464`). No audio file ever loads into OS decoders without a user click:
//! before clicking Play, each entry renders a compact control disclosing the sanitized path;
//! clicking Play verifies the target through `TimelineHost::load_reply_media` and starts
//! `rune::Player`.

use std::cell::Cell;
use std::rc::Rc;

use opencode_kit::path::basename;
use rune::{El, Icon, Player, PlayerState, TextStyle, Tx, el, icon, row, text};

use super::{ClipKey, ClipSlots, inline_play_pill, parse::middle_truncate, start_player};
use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::style::{UI, UI_SMALL};

const PLAY: Icon = Icon {
    name: "audio-play",
    view: 24.0,
    body: r#"<path d="M6 4.7c0-.95 1.03-1.54 1.85-1.05l12.07 7.3a1.22 1.22 0 0 1 0 2.1l-12.07 7.3C7.03 20.84 6 20.25 6 19.3z" fill="currentColor"/>"#,
};

const PAUSE: Icon = Icon {
    name: "audio-pause",
    view: 24.0,
    body: r#"<rect x="5.4" y="3.7" width="4.7" height="16.6" rx="1.2" fill="currentColor"/><rect x="13.9" y="3.7" width="4.7" height="16.6" rx="1.2" fill="currentColor"/>"#,
};

const MAX_BAR_W: f32 = 576.0;
const BAR_H: f32 = 36.0;
const TIME_FONT: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Face {
    Paused,
    Playing,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Presentation {
    face: Face,
    second: u64,
    total: Option<u64>,
}

struct AudioClip {
    player: Player,
    reported: Cell<Option<Presentation>>,
}

impl AudioClip {
    fn face(&self) -> Face {
        if matches!(self.player.state(), PlayerState::Failed(_)) {
            Face::Failed
        } else if self.player.is_playing() {
            Face::Playing
        } else {
            Face::Paused
        }
    }

    fn presentation(&self) -> Presentation {
        Presentation {
            face: self.face(),
            second: self.player.time().max(0.0) as u64,
            total: self.player.duration().filter(|d| d.is_finite() && *d > 0.0).map(|d| d as u64),
        }
    }

    fn presentation_changed(&self) -> bool {
        let next = self.presentation();
        self.reported.replace(Some(next)) != Some(next)
    }

    fn toggle(&self) {
        if self.player.is_playing() {
            self.player.pause();
        } else {
            self.player.play();
        }
    }
}

fn format_clock(s: u64) -> String {
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

#[derive(Default)]
pub(crate) struct AudioClips {
    slots: ClipSlots<AudioClip>,
}

impl AudioClips {
    pub(crate) fn version(&self) -> u64 {
        self.slots.version()
    }

    fn invalidate(&self) {
        self.slots.invalidate();
    }

    fn activate(&self, key: ClipKey, href: String, source: String) {
        self.slots.activate(key, href, source);
    }

    /// Pauses any playing audio clips owned by galleries whose key starts with `key_prefix`.
    pub(crate) fn pause_prefix(&self, session: Option<&str>, key_prefix: &str) {
        self.slots.pause_prefix(session, key_prefix, |c| &c.player);
    }

    pub(crate) fn poll(&self, active: Option<&str>, tx: &mut Tx) -> bool {
        self.slots.poll_slots(active, |c| &c.player, |is_active, c| {
            if is_active && c.player.is_playing() {
                tx.wake_at(tx.clock() + 0.25);
            }
            c.presentation_changed()
        })
    }

    fn build_clip<S: TimelineHost>(&self, s: &S, source: &str) -> Rc<AudioClip> {
        Rc::new(AudioClip { player: start_player(s, source), reported: Cell::default() })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn view<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        session: &str,
        gallery_key: &str,
        index: usize,
        display_path: &str,
        path: &str,
        folder_hint: Option<&str>,
        lookup: bool,
    ) -> El {
        let (key, resolved) = self.slots.resolve(s.active_session_id(), session, gallery_key, index, path, |src| self.build_clip(s, src));

        let name = basename(path).to_owned();
        if let Some(clip) = resolved {
            if clip.face() == Face::Failed {
                let target = path.to_owned();
                let label = opencode_i18n::t!("common.open");
                return el()
                    .key(format!("audio-failed-{index}"))
                    .role("button")
                    .focusable(true)
                    .focus_default(p)
                    .label(format!("{label}: {name}"))
                    .child(text(label).font(UI).color(p.muted))
                    .on_press(move |s: &mut S, tx: &mut Tx| {
                        if clip.face() == Face::Failed {
                            s.open_link(&target, tx);
                        }
                    });
            }
            let pres = clip.presentation();
            let playing = pres.face == Face::Playing;
            let action = if playing { opencode_i18n::t!("lab.pause") } else { opencode_i18n::t!("lab.play") };
            let time_label = match pres.total {
                Some(total) => format!("{} / {}", format_clock(pres.second), format_clock(total)),
                None => format_clock(pres.second),
            };
            let frac = pres
                .total
                .filter(|&d| d > 0)
                .map_or(0.0, |d| (pres.second as f32 / d as f32).clamp(0.0, 1.0));
            let toggle_clip = clip.clone();
            let play_btn = el()
                .key("toggle")
                .size(26.0, 26.0)
                .center()
                .radius(6.0)
                .hover(p.hover)
                .press(p.pressed)
                .role("button")
                .focusable(true)
                .focus_default(p)
                .label(format!("{action}: {name}"))
                .child(icon(if playing { &PAUSE } else { &PLAY }, 14.0).color(p.text))
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    toggle_clip.toggle();
                    if toggle_clip.presentation_changed() {
                        s.media_store_mut().audio.invalidate();
                    }
                    tx.instant();
                });
            let track = el()
                .key("track")
                .w(0.0)
                .grow(1.0)
                .min_w(48.0)
                .h(4.0)
                .radius(2.0)
                .fill(p.border_muted)
                .child(el().key("fill").h(4.0).w_frac(frac).radius(2.0).fill(p.text));
            return row()
                .key(format!("audio-bar-{index}"))
                .w_full()
                .max_w(MAX_BAR_W)
                .h(BAR_H)
                .px(8.0)
                .gap(8.0)
                .radius(8.0)
                .fill(p.layer2)
                .border(1.0, p.border_muted)
                .center_y()
                .label(name.clone())
                .child(play_btn)
                .child(
                    text(name)
                        .font(UI_SMALL)
                        .color(p.text)
                        .shrink()
                        .min_w(0.0)
                        .max_w(160.0)
                        .truncate_fade(),
                )
                .child(track)
                .child(
                    text(time_label)
                        .font(TIME_FONT.features("'tnum' 1"))
                        .color(p.muted),
                );
        }

        let play = opencode_i18n::t!("lab.play");
        let shown_path = middle_truncate(display_path, 56);
        let click_path = path.to_owned();
        let click_folder = folder_hint.map(str::to_owned);
        inline_play_pill(
            p,
            format!("audio-play-{index}"),
            Some(MAX_BAR_W),
            true,
            format!("{play}: {display_path}"),
            display_path.to_owned(),
            &PLAY,
            name,
            shown_path,
        )
        .on_press(move |s: &mut S, tx: &mut Tx| {
            if let Some(verified) = s.load_reply_media(&key.0, &click_path, click_folder.as_deref(), lookup, tx) {
                s.media_store_mut().audio.activate(key.clone(), click_path.clone(), verified);
                tx.instant();
            }
        })
    }
}
