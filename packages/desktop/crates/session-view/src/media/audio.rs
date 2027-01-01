//! Click-to-load inline audio players for reply and turn media galleries
//! (`opencode#68464`). No audio file ever loads into OS decoders without a user click:
//! before clicking Play, each entry renders a compact control disclosing the sanitized path;
//! clicking Play verifies the target through `TimelineHost::load_reply_media` and starts
//! `rune::Player`.

use std::cell::Cell;

use opencode_kit::path::basename;
use rune::{El, Tx, WakeKey};

use super::{
    ClipFace, ClipKey, ClipSlots, PLAY_ICON, ReplyMediaLoad,
    inline_play_pill, parse::middle_truncate,
};
use crate::TimelineHost;
use crate::video::Clip;
use crate::palette::Pal;
use crate::style::UI_SMALL;

const MAX_BAR_W: f32 = 576.0;
/// Replaceable, cancellable per-window wake key (`b"aud_pll0"`, LSB `0`) for 4 Hz active
/// audio-clip playback polls.
const AUDIO_POLL_WAKE_KEY: WakeKey = WakeKey::new(0x6175_645f_706c_6c30);

#[derive(Default)]
pub(crate) struct AudioClips {
    slots: ClipSlots<Clip>,
    poll_wake_armed: Cell<bool>,
}

impl AudioClips {
    #[inline]
    pub(crate) fn slots_bytes(&self) -> usize {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.slots_bytes_impl() }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { super::split_bridge::audio_slots_bytes(self) }
    }

    pub(super) fn slots_bytes_impl(&self) -> usize {
        self.slots.estimated_bytes()
    }

    pub(crate) fn version(&self) -> u64 {
        self.slots.version()
    }

    /// Pauses any playing audio clips owned by galleries whose key starts with `key_prefix`.
    pub(crate) fn pause_prefix(&self, session: Option<&str>, key_prefix: &str) {
        self.slots.pause_prefix(session, key_prefix, |c| &c.player);
    }

    #[inline]
    pub(crate) fn finish_loading(&self, key: &super::ClipKey, token: u64, href: String, source: Option<String>) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.finish_loading_impl(key, token, href, source) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { super::split_bridge::audio_finish_loading(self, key, token, href, source) }
    }

    pub(super) fn finish_loading_impl(&self, key: &super::ClipKey, token: u64, href: String, source: Option<String>) -> bool {
        self.slots.finish_loading(key, token, href, source)
    }

    #[inline]
    pub(crate) fn has_active_work(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.has_active_work_impl() }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { super::split_bridge::audio_has_active_work(self) }
    }

    pub(super) fn has_active_work_impl(&self) -> bool {
        self.poll_wake_armed.get() || self.slots.any_active(Clip::active_audio)
    }

    #[inline]
    pub(crate) fn poll(&self, active: Option<&str>, tx: &mut Tx) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.poll_impl(active, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { super::split_bridge::audio_poll(self, active, tx) }
    }

    pub(super) fn poll_impl(&self, active: Option<&str>, tx: &mut Tx) -> bool {
        let mut any_playing = false;
        let changed = self.slots.poll_slots(active, |c| &c.player, |is_active, c| {
            if is_active && c.player.is_playing() {
                any_playing = true;
            }
            c.poll_audio(is_active, tx)
        });
        match any_playing.then(|| tx.clock() + 0.25).filter(|d| d.is_finite()) {
            Some(due) => {
                self.poll_wake_armed.set(true);
                tx.wake_at_key(AUDIO_POLL_WAKE_KEY, due);
            }
            None if self.poll_wake_armed.replace(false) => tx.cancel_wake(AUDIO_POLL_WAKE_KEY),
            None => {}
        }
        changed
    }

    pub(crate) fn invalidate(&self, tx: &mut Tx) {
        self.slots.invalidate();
        if !self.slots.any_active(Clip::active_audio) && self.poll_wake_armed.replace(false) {
            tx.cancel_wake(AUDIO_POLL_WAKE_KEY);
        }
    }

    #[inline(never)]
    fn view_inner(&self, s: &dyn ops::AudioOps, p: &Pal, a: AudioViewArgs<'_>) -> El {
        let (key, resolved) = s.resolve(self, &a);
        let name = basename(a.path).to_owned();
        if let Some(clip) = resolved {
            if ClipFace::of(&clip.player) == ClipFace::Failed {
                return s.failed_button(p, format!("audio-failed-{}", a.index), a.path.to_owned(), &name, clip);
            }
            return s.bar(p, a.index, name, clip);
        }
        let loading = self.slots.is_loading(&key, a.path);
        s.wire_load(
            unloaded_pill(p, a.index, a.display_path, name, loading),
            key,
            a.path.to_owned(),
            a.folder_hint.map(str::to_owned),
            a.lookup,
        )
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn view<S: TimelineHost>(
        &self, s: &S, p: &Pal, session: &str, gallery_key: &str, index: usize,
        display_path: &str, path: &str, folder_hint: Option<&str>, lookup: bool,
    ) -> El {
        self.view_inner(s, p, AudioViewArgs { session, gallery_key, index, display_path, path, folder_hint, lookup })
    }
}

struct AudioViewArgs<'a> {
    session: &'a str,
    gallery_key: &'a str,
    index: usize,
    display_path: &'a str,
    path: &'a str,
    folder_hint: Option<&'a str>,
    lookup: bool,
}

mod ops {
    use std::rc::Rc;

    use rune::{El, Tx, col, text};

    use super::{AudioClips, AudioViewArgs, Clip, MAX_BAR_W, UI_SMALL, on_load};
    use crate::TimelineHost;
    use crate::media::{ClipFace, ClipKey, ClipKind, ReplyMediaLoad, failed_clip_button};
    use crate::palette::Pal;

    pub(super) trait AudioOps: 'static {
        fn resolve(&self, clips: &AudioClips, a: &AudioViewArgs<'_>) -> (ClipKey, Option<Rc<Clip>>);
        fn failed_button(&self, p: &Pal, key: String, target: String, name: &str, clip: Rc<Clip>) -> El;
        fn bar(&self, p: &Pal, index: usize, name: String, clip: Rc<Clip>) -> El;
        fn wire_load(&self, btn: El, key: ClipKey, path: String, folder: Option<String>, lookup: bool) -> El;
        fn begin_loading(&mut self, key: ClipKey, path: String) -> Option<u64>;
        fn load_reply_media(&mut self, key: &ClipKey, token: u64, path: &str, folder: Option<&str>, lookup: bool, tx: &mut Tx) -> ReplyMediaLoad;
        fn finish_loading(&mut self, key: &ClipKey, token: u64, path: String, source: Option<String>);
    }

    const _: Option<&dyn AudioOps> = None;

    impl<S: TimelineHost> AudioOps for S {
        fn resolve(&self, clips: &AudioClips, a: &AudioViewArgs<'_>) -> (ClipKey, Option<Rc<Clip>>) {
            clips.slots.resolve_player(self, a.session, a.gallery_key, a.index, a.path, ClipKind::Audio, Clip::new)
        }
        fn failed_button(&self, p: &Pal, key: String, target: String, name: &str, clip: Rc<Clip>) -> El {
            failed_clip_button::<S>(p, key, target, name, true, move || ClipFace::of(&clip.player) == ClipFace::Failed)
        }
        fn bar(&self, p: &Pal, index: usize, name: String, clip: Rc<Clip>) -> El {
            col().key(format!("audio-bar-{index}")).w_full().max_w(MAX_BAR_W).gap(4.0)
                .child(clip.audio_bar::<S>(p, &name))
                .child(text(name).font(UI_SMALL).color(p.muted).truncate_fade())
        }
        fn wire_load(&self, btn: El, key: ClipKey, path: String, folder: Option<String>, lookup: bool) -> El {
            btn.on_press(move |s: &mut S, tx: &mut Tx| on_load(s, &key, &path, folder.as_deref(), lookup, tx))
        }
        fn begin_loading(&mut self, key: ClipKey, path: String) -> Option<u64> {
            <S as TimelineHost>::media_store_mut(self).audio.slots.begin_loading(key, path)
        }
        fn load_reply_media(&mut self, key: &ClipKey, token: u64, path: &str, folder: Option<&str>, lookup: bool, tx: &mut Tx) -> ReplyMediaLoad {
            <S as TimelineHost>::load_reply_media(self, ClipKind::Audio, key, token, path, folder, lookup, tx)
        }
        fn finish_loading(&mut self, key: &ClipKey, token: u64, path: String, source: Option<String>) {
            <S as TimelineHost>::media_store_mut(self).audio.slots.finish_loading(key, token, path, source);
        }
    }
}

#[inline(never)]
fn on_load(s: &mut dyn ops::AudioOps, key: &ClipKey, path: &str, folder: Option<&str>, lookup: bool, tx: &mut Tx) {
    let Some(token) = s.begin_loading(key.clone(), path.to_owned()) else {
        tx.live_only();
        return;
    };
    let source = match s.load_reply_media(key, token, path, folder, lookup, tx) {
        ReplyMediaLoad::Ready(verified) => Some(Some(verified)),
        ReplyMediaLoad::Pending => None,
        ReplyMediaLoad::Failed => Some(None),
    };
    if let Some(source) = source {
        s.finish_loading(key, token, path.to_owned(), source);
    }
    tx.instant();
}

#[inline(never)]
fn unloaded_pill(p: &Pal, index: usize, display_path: &str, name: String, loading: bool) -> El {
    let play = opencode_i18n::t!("lab.play");
    let shown_path = middle_truncate(display_path, 56);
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
}
