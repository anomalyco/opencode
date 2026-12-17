//! Click-to-load inline audio players for referenced reply media galleries
//! (`opencode#68464`). No audio file ever loads into OS decoders without a user click:
//! before clicking Play, each entry renders a compact control disclosing the sanitized path;
//! clicking Play verifies the target through `TimelineHost::load_reply_media` and starts
//! `rune::Player`.

use std::cell::Cell;

use opencode_kit::path::basename;
use rune::{El, Player, TextStyle, Tx, el, icon, row, text};

use super::{
    ClipFace, ClipKind, ClipSlots, PAUSE_ICON, PLAY_ICON, ReplyMediaLoad, failed_clip_button,
    format_clock, inline_play_pill, parse::middle_truncate, toggle_player,
};
use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::style::UI_SMALL;

const MAX_BAR_W: f32 = 576.0;
const BAR_H: f32 = 36.0;
const TIME_FONT: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Presentation {
    face: ClipFace,
    second: u64,
    total: Option<u64>,
}

struct AudioClip {
    player: Player,
    reported: Cell<Option<Presentation>>,
}

impl AudioClip {
    fn presentation(&self) -> Presentation {
        Presentation {
            face: ClipFace::of(&self.player),
            second: self.player.time().max(0.0) as u64,
            total: self.player.duration().filter(|d| d.is_finite() && *d > 0.0).map(|d| d as u64),
        }
    }

    fn presentation_changed(&self) -> bool {
        let next = self.presentation();
        self.reported.replace(Some(next)) != Some(next)
    }
}

#[derive(Default)]
pub(crate) struct AudioClips {
    slots: ClipSlots<AudioClip>,
}

impl AudioClips {
    pub(crate) fn slots_bytes(&self) -> usize {
        self.slots.estimated_bytes()
    }

    pub(crate) fn version(&self) -> u64 {
        self.slots.version()
    }

    /// Pauses any playing audio clips owned by galleries whose key starts with `key_prefix`.
    pub(crate) fn pause_prefix(&self, session: Option<&str>, key_prefix: &str) {
        self.slots.pause_prefix(session, key_prefix, |c| &c.player);
    }

    pub(crate) fn finish_loading(&self, key: &super::ClipKey, token: u64, href: String, source: Option<String>) -> bool {
        self.slots.finish_loading(key, token, href, source)
    }

    pub(crate) fn has_active_work(&self) -> bool {
        self.slots.any_active(|c| c.player.is_playing())
    }

    pub(crate) fn poll(&self, active: Option<&str>, tx: &mut Tx) -> bool {
        self.slots.poll_slots(active, |c| &c.player, |is_active, c| {
            if is_active && c.player.is_playing() {
                tx.wake_at(tx.clock() + 0.25);
            }
            c.presentation_changed()
        })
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
        let (key, resolved) = self.slots.resolve_player(s, session, gallery_key, index, path, ClipKind::Audio, |player| AudioClip {
            player,
            reported: Cell::default(),
        });

        let name = basename(path).to_owned();
        if let Some(clip) = resolved {
            if ClipFace::of(&clip.player) == ClipFace::Failed {
                return failed_clip_button::<S>(p, format!("audio-failed-{index}"), path.to_owned(), &name, true, move || {
                    ClipFace::of(&clip.player) == ClipFace::Failed
                });
            }
            let pres = clip.presentation();
            let playing = pres.face == ClipFace::Playing;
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
                .child(icon(if playing { &PAUSE_ICON } else { &PLAY_ICON }, 14.0).color(p.text))
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    toggle_player(&toggle_clip.player);
                    if toggle_clip.presentation_changed() {
                        s.media_store_mut().audio.slots.invalidate();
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

        let loading = self.slots.is_loading(&key, path);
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
            &PLAY_ICON,
            name,
            shown_path,
            loading,
        )
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let Some(token) = s.media_store_mut().audio.slots.begin_loading(key.clone(), click_path.clone()) else {
                tx.live_only();
                return;
            };
            match s.load_reply_media(ClipKind::Audio, &key, token, &click_path, click_folder.as_deref(), lookup, tx) {
                ReplyMediaLoad::Ready(verified) => {
                    s.media_store_mut().audio.slots.finish_loading(&key, token, click_path.clone(), Some(verified));
                    tx.instant();
                }
                ReplyMediaLoad::Pending => tx.instant(),
                ReplyMediaLoad::Failed => {
                    s.media_store_mut().audio.slots.finish_loading(&key, token, click_path.clone(), None);
                    tx.instant();
                }
            }
        })
    }
}
