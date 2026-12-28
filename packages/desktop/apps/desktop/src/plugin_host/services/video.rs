//! `Video` service and `ui.video`: hardware-accelerated native video playback backed by
//! `opencode_plugin_runtime::video::Videos` and `rune::Player`. Supports `http:`/`https:` URLs,
//! live server `/api/...` paths, plugin-relative files, and local workspace-confined files, with
//! optional poster images and native overlay playback controls.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, services::video as binding};
use opencode_plugin_runtime::video::{ScrubEvent, VideoIntent, VideoSource, VideoStatus, Videos};
use opencode_plugin_spec as spec;
use rune::{Color, Drag, El, Icon, Phase, SurfaceFit, TextStyle, Transition, Tx, el, icon, row};
use rune_psychoscript::NodeArgs;

use super::{HostCtx, JsResult, Val, lazy_signals, spec_half, with_app};
use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::images::load::Load;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::sources::Origin;
use crate::plugin_host::vm::Vmx;

const SCRUB_TRACK_H: f32 = 4.0;
const CONTROL_BAR_H: f32 = 34.0;

static PLAY_ICON: Icon = Icon {
    name: "oc-plugin-video-play",
    view: 24.0,
    body: r#"<path d="M8 5v14l11-7z" fill="currentColor"/>"#,
};

static PAUSE_ICON: Icon = Icon {
    name: "oc-plugin-video-pause",
    view: 24.0,
    body: r#"<path d="M6 19h4V5H6v14zm8-14v14h4V5h-4z" fill="currentColor"/>"#,
};

static SOUND_ICON: Icon = Icon {
    name: "oc-plugin-video-sound",
    view: 24.0,
    body: r#"<path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77s-2.99-7.86-7-8.77z" fill="currentColor"/>"#,
};

static MUTED_ICON: Icon = Icon {
    name: "oc-plugin-video-muted",
    view: 24.0,
    body: r#"<path d="M16.5 12c0-1.77-1.02-3.29-2.5-4.03v2.21l2.45 2.45c.03-.2.05-.41.05-.63zm2.5 0c0 .94-.2 1.82-.54 2.64l1.51 1.51C20.63 14.91 21 13.5 21 12c0-4.28-2.99-7.86-7-8.77v2.06c2.89.86 5 3.54 5 6.71zM4.27 3L3 4.27 7.73 9H3v6h4l5 5v-6.73l4.25 4.25c-.67.52-1.42.93-2.25 1.18v2.06c1.38-.31 2.63-.95 3.69-1.81L19.73 21 21 19.73l-9-9L4.27 3zM12 4L9.91 6.09 12 8.18V4z" fill="currentColor"/>"#,
};

struct VideoHost {
    vmx: Rc<Vmx>,
}

impl VideoHost {
    /// Runs `f` on the shared `Videos` registry with this plugin's id under `what`.
    fn edit(&self, what: &str, f: impl FnOnce(&mut Videos, &str)) -> JsResult<()> {
        with_app(what, |app| {
            f(&mut app.plugins.shared.videos.borrow_mut(), &self.vmx.half.id);
            Ok(())
        })
    }
}

impl binding::Service for VideoHost {
    fn open(
        &self,
        _ctx: &mut HostCtx<'_>,
        src: String,
        opts: Option<spec::VideoOpenOptions>,
    ) -> JsResult<Option<spec::VideoId>> {
        let mut intent = VideoIntent::default();
        if let Some(opts) = opts {
            intent.playing = opts.playing.unwrap_or(intent.playing);
            intent.muted = opts.muted.unwrap_or(intent.muted);
            intent.looping = opts.r#loop.unwrap_or(intent.looping);
            if let Some(v) = opts.volume.filter(|v| v.is_finite()) {
                intent.volume = (v as f32).clamp(0.0, 1.0);
            }
        }
        let vm_id = Some(self.vmx.vm.get());
        with_app("Video.Open", |app| {
            let source = resolve_video_source(app, &self.vmx.half.id, self.vmx.half.server.as_deref(), &src);
            let id = app.plugins.shared.videos.borrow_mut().open(&self.vmx.half.id, vm_id, source, intent);
            Ok(id.map(spec::VideoId))
        })
    }

    fn play(&self, _ctx: &mut HostCtx<'_>, video: spec::VideoId) -> JsResult<()> {
        self.edit("Video.Play", |v, p| v.play(p, video.0))
    }

    fn pause(&self, _ctx: &mut HostCtx<'_>, video: spec::VideoId) -> JsResult<()> {
        self.edit("Video.Pause", |v, p| v.pause(p, video.0))
    }

    fn seek(&self, _ctx: &mut HostCtx<'_>, video: spec::VideoId, seconds: f64) -> JsResult<()> {
        self.edit("Video.Seek", |v, p| v.seek(p, video.0, seconds))
    }

    fn set_rate(&self, _ctx: &mut HostCtx<'_>, video: spec::VideoId, rate: f64) -> JsResult<()> {
        self.edit("Video.SetRate", |v, p| v.set_rate(p, video.0, rate as f32))
    }

    fn set_muted(&self, _ctx: &mut HostCtx<'_>, video: spec::VideoId, on: bool) -> JsResult<()> {
        self.edit("Video.SetMuted", |v, p| v.set_muted(p, video.0, on))
    }

    fn set_volume(&self, _ctx: &mut HostCtx<'_>, video: spec::VideoId, vol: f64) -> JsResult<()> {
        self.edit("Video.SetVolume", |v, p| v.set_volume(p, video.0, vol as f32))
    }

    fn set_loop(&self, _ctx: &mut HostCtx<'_>, video: spec::VideoId, on: bool) -> JsResult<()> {
        self.edit("Video.SetLoop", |v, p| v.set_loop(p, video.0, on))
    }

    fn state(
        &self,
        _ctx: &mut HostCtx<'_>,
        video: spec::VideoId,
    ) -> JsResult<Encoded<spec::VideoState>> {
        let plugin = &self.vmx.half.id;
        cx::read(Dep::VideoHandle(plugin.clone(), video.0));
        with_app("Video.State", |app| {
            let videos = app.plugins.shared.videos.borrow();
            let state = match videos.info(plugin, video.0) {
                Some(info) => {
                    let status = match &info.status {
                        VideoStatus::Loading => spec::VideoStatus::Loading,
                        VideoStatus::Ready => spec::VideoStatus::Ready,
                        VideoStatus::Playing => spec::VideoStatus::Playing,
                        VideoStatus::Ended => spec::VideoStatus::Ended,
                        VideoStatus::Failed(_) => spec::VideoStatus::Failed,
                    };
                    spec::VideoState {
                        status,
                        playing: info.playing,
                        muted: info.muted,
                        r#loop: info.looping,
                        volume: f64::from(info.volume),
                        rate: f64::from(info.rate),
                        time: info.time,
                        duration: info.duration,
                        width: i64::from(info.width),
                        height: i64::from(info.height),
                        error: info.status.error().map(str::to_owned),
                    }
                }
                None => spec::VideoState {
                    status: spec::VideoStatus::Failed,
                    playing: false,
                    muted: false,
                    r#loop: false,
                    volume: 0.0,
                    rate: 1.0,
                    time: 0.0,
                    duration: 0.0,
                    width: 0,
                    height: 0,
                    error: Some("no such video handle".to_owned()),
                },
            };
            Ok(state.into())
        })
    }

    fn release(&self, _ctx: &mut HostCtx<'_>, video: spec::VideoId) -> JsResult<()> {
        self.edit("Video.Release", |v, p| v.release(p, video.0))
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(VideoHost { vmx: vmx.clone() }))?;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

/// Resolved media source shared by `Video` and `Audio` services.
pub(crate) enum ResolvedMedia {
    Url(String),
    #[cfg(not(target_arch = "wasm32"))]
    File(PathBuf),
    #[cfg(not(target_arch = "wasm32"))]
    AuthServer { server: opencode_kit::client::Server, path: String, ext: String },
    Invalid(String),
}

/// Validates a live-server `/api/...` media path: must start with `/api/`, contain no control
/// characters, and have no `..` path segments before query/fragment.
fn is_safe_api_path(src: &str) -> bool {
    if !src.starts_with("/api/") || src.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let path_only = src.split(['?', '#']).next().unwrap_or(src);
    !path_only.split('/').any(|seg| seg == "..")
}

/// Resolves `src` safely for `plugin`: `http://`/`https://` URL, live server `/api/...` path,
/// plugin-relative file inside the plugin directory, or local workspace-confined file inside the
/// active session/composer directory (only on local servers).
pub(crate) fn resolve_media(app: &App, plugin: &str, origin: Option<&str>, src: &str) -> ResolvedMedia {
    let src = src.trim();
    if src.is_empty() || src.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return ResolvedMedia::Invalid("invalid media source".into());
    }
    // Zero-alloc ASCII case-insensitive scheme check on bytes (no char-boundary concerns).
    let head = src.as_bytes();
    if head.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
        || head.get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
    {
        return ResolvedMedia::Url(src.to_owned());
    }
    if src.starts_with("/api/") {
        if !is_safe_api_path(src) {
            return ResolvedMedia::Invalid("invalid server media path".into());
        }
        if !super::origin_matches_app(origin, app) {
            return ResolvedMedia::Invalid("remote plugin cannot load media from another server".into());
        }
        let server = match &*app.source {
            crate::Source::Live { server, .. } => Some(server.clone()),
            _ => None,
        };
        let Some(server) = server else {
            return ResolvedMedia::Invalid("this window has no live server".into());
        };
        if let Some(url) = server.stream_url(src) {
            return ResolvedMedia::Url(url);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path_only = src.split(['?', '#']).next().unwrap_or(src);
            let is_extensionless = path_only.starts_with("/api/experimental/media/")
                || (path_only.starts_with("/api/experimental/blob/") && path_only.ends_with("/content"));
            let ext = if is_extensionless {
                String::new()
            } else {
                path_only
                    .rsplit('/')
                    .next()
                    .and_then(|seg| seg.rsplit_once('.'))
                    .map(|(_, e)| e.to_ascii_lowercase())
                    .unwrap_or_default()
            };
            return ResolvedMedia::AuthServer { server, path: src.to_owned(), ext };
        }
        #[cfg(target_arch = "wasm32")]
        {
            return ResolvedMedia::Invalid(
                "authenticated server media is unavailable on web".into(),
            );
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let normalized = src.replace('\\', "/");
        let is_relative = !normalized.starts_with('/')
            && !normalized.contains(':')
            && normalized.split('/').all(|part| !part.is_empty() && part != "..");

        // 1. Plugin-relative file inside the plugin's own folder.
        if is_relative
            && let Some(Origin::Dir { dir, .. }) = app
                .plugins
                .list
                .iter()
                .find(|p| *p.half.id == *plugin && p.half.server.as_deref() == origin)
                .map(|p| &p.origin)
        {
            let candidate = dir.join(&normalized);
            let root = dir.to_string_lossy();
            let cand = candidate.to_string_lossy();
            if let Some(verified) = browser_policy::verify_within_root(&cand, &root, true) {
                return ResolvedMedia::File(PathBuf::from(verified));
            }
        }

        // 2. Local workspace-confined file (strictly gated on local servers so remote sessions
        //    never probe local disk; accepts both relative and Unix/Windows absolute paths within root).
        if super::origin_matches_app(origin, app) && app.can_reveal_outside() {
            let root = super::workspace::raw_workspace_dir(app);
            if !root.is_empty() {
                let candidate = if is_relative {
                    std::path::Path::new(&root).join(&normalized).to_string_lossy().into_owned()
                } else {
                    src.to_owned()
                };
                if let Some(verified) = browser_policy::verify_within_root(&candidate, &root, true) {
                    return ResolvedMedia::File(PathBuf::from(verified));
                }
            }
        }
    }

    let _ = (app, plugin, origin);
    ResolvedMedia::Invalid(format!("unresolved or disallowed media source: {src}"))
}

pub fn resolve_video_source(app: &App, plugin: &str, origin: Option<&str>, src: &str) -> VideoSource {
    match resolve_media(app, plugin, origin, src) {
        ResolvedMedia::Url(u) => VideoSource::Url(u),
        #[cfg(not(target_arch = "wasm32"))]
        ResolvedMedia::File(p) => VideoSource::File(p),
        #[cfg(not(target_arch = "wasm32"))]
        ResolvedMedia::AuthServer { server, path, ext } => {
            VideoSource::AuthServer { server, path, ext }
        }
        ResolvedMedia::Invalid(e) => VideoSource::Invalid(e),
    }
}

fn opt_bool(a: &NodeArgs, name: &str) -> Option<bool> {
    if let Some(rune_psychoscript::Prop::Bool(b)) = a.get(name) { Some(*b) } else { None }
}

/// `ui.video(props)`: renders a native hardware-accelerated video player bound to either a
/// `Video` handle (`video`) or a source string (`src`), with edge-triggered playback overrides,
/// optional `poster` image, and native overlay `controls`.
pub fn video_node(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        let plugin = cx::rendering().ok_or("ui.video draws only while a plugin renders")?;
        let vm = app
            .plugins
            .list
            .iter()
            .find(|p| p.half.id == plugin)
            .and_then(|p| p.script().and_then(|s| s.vm_id()));
        let videos = &app.plugins.shared.videos;

        let playing = opt_bool(a, "playing");
        let muted = opt_bool(a, "muted");
        let looping = opt_bool(a, "loop");
        let volume = a.number("volume").filter(|v| v.is_finite()).map(|v| (v as f32).clamp(0.0, 1.0));
        let controls = a.flag("controls");
        let poster_src = a.string("poster").map(str::to_owned);
        let fit = match a.string("fit") {
            Some("cover" | "fill") => SurfaceFit::Fill,
            _ => SurfaceFit::Fit,
        };
        let radius = a.number("radius").unwrap_or(0.0) as f32;
        let label = a.string("label").map(str::to_owned);

        let id = match (a.number("video"), a.string("src").map(str::to_owned)) {
            (Some(handle), _) => {
                let id = handle as u32;
                videos.borrow_mut().sync_props(&plugin, id, playing, muted, looping, volume);
                Some(id)
            }
            (None, Some(src)) => {
                cx::read(Dep::Video(plugin.clone(), src.clone()));
                let mut defaults = VideoIntent::inline_defaults();
                defaults.playing = playing.unwrap_or(defaults.playing);
                defaults.muted = muted.unwrap_or(defaults.muted);
                defaults.looping = looping.unwrap_or(defaults.looping);
                defaults.volume = volume.unwrap_or(defaults.volume);
                let opened = videos.borrow_mut().open_inline(
                    &plugin,
                    vm,
                    &src,
                    || resolve_video_source(app, &plugin, super::window_plugin_origin(app, &plugin), &src),
                    defaults,
                );
                if let Some(id) = opened {
                    videos.borrow_mut().sync_props(&plugin, id, playing, muted, looping, volume);
                }
                opened
            }
            (None, None) => return Err("give it a video handle or a src".into()),
        };

        let mut out = el().role("img");
        if let Some(lbl) = label {
            out = out.label(lbl);
        }
        if radius > 0.0 {
            out = out.radius(radius).clip_rounded(radius);
        }

        let Some(id) = id else {
            return opencode_plugin_runtime::ui_nodes::media_shadow(a, out);
        };

        cx::read(Dep::VideoHandle(plugin.clone(), id));
        videos.borrow_mut().set_controls_active(&plugin, id, controls);
        if controls {
            cx::read(Dep::VideoControls(plugin.clone(), id));
        }
        let (player, info, failed) = {
            let v = videos.borrow();
            (v.player(&plugin, id), v.info(&plugin, id), v.is_failed(&plugin, id))
        };

        let video_ready = player.is_some()
            && !failed
            && info
                .as_ref()
                .is_some_and(|i| !matches!(i.status, VideoStatus::Loading | VideoStatus::Failed(_)));

        // Render poster only while the video is still loading or failed (never covering live video).
        if !video_ready
            && let Some(poster) = poster_src.filter(|s| !s.is_empty())
        {
            let img_id = super::images::load_src(app, &plugin, &poster);
            cx::read(Dep::Image(plugin.clone(), img_id));
            let mut images = app.plugins.shared.images.borrow_mut();
            if let Some(pixels) = images.get(&plugin, img_id).and_then(Load::pixels) {
                let pic = el()
                    .key("video-poster")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .transition(Transition::none())
                    .pixels_fit(pixels, fit);
                out = out.child(pic);
            }
        }

        if let Some(player) = player
            && !failed
        {
            out = out.child(
                el().key("video-frame")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .video(&player, fit),
            );
            if controls && let Some(info) = info {
                out = out.child(controls_bar(&plugin, id, &info));
            }
        }

        opencode_plugin_runtime::ui_nodes::media_shadow(a, out)
    })
    .ok_or_else(|| "ui.video draws only in a window".to_owned())?
}

fn format_time(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0.0 { seconds.floor() as u64 } else { 0 };
    format!("{}:{:02}", total / 60, total % 60)
}

/// 26 px round overlay button that runs `toggle` on the plugin's video `id` when pressed.
fn control_button(
    key: &'static str,
    label: &'static str,
    glyph: &'static Icon,
    plugin: &Rc<str>,
    id: u32,
    toggle: fn(&mut Videos, &str, u32),
) -> El {
    let plugin = plugin.clone();
    el().key(key)
        .role("button")
        .label(label)
        .size(26.0, 26.0)
        .radius(4.0)
        .hover(Color::WHITE.alpha(0.16))
        .center()
        .child(icon(glyph, 16.0).color(Color::WHITE))
        .on_press(move |app: &mut App, tx: &mut Tx| {
            tx.instant();
            toggle(&mut app.plugins.shared.videos.borrow_mut(), &plugin, id);
        })
}

fn controls_bar(plugin: &Rc<str>, id: u32, info: &opencode_plugin_runtime::video::VideoInfo) -> El {
    let playing = info.playing;
    let muted = info.muted;
    let duration = info.duration;
    let frac = if duration > 0.0 { (info.time / duration).clamp(0.0, 1.0) as f32 } else { 0.0 };

    let (play_label, play_icon) = if playing { ("Pause", &PAUSE_ICON) } else { ("Play", &PLAY_ICON) };
    let play_btn =
        control_button("plugin-video-play", play_label, play_icon, plugin, id, Videos::toggle_play);
    let (mute_label, mute_icon) = if muted { ("Unmute", &MUTED_ICON) } else { ("Mute", &SOUND_ICON) };
    let mute_btn =
        control_button("plugin-video-mute", mute_label, mute_icon, plugin, id, Videos::toggle_muted);

    let scrub_plugin = plugin.clone();
    let scrub_track = el()
        .key("plugin-video-scrub")
        .grow(1.0)
        .h(20.0)
        .center_y()
        .child(
            el().w_full()
                .h(SCRUB_TRACK_H)
                .radius(SCRUB_TRACK_H * 0.5)
                .fill(Color::WHITE.alpha(0.28))
                .child(
                    el().w_frac(frac)
                        .h_full()
                        .radius(SCRUB_TRACK_H * 0.5)
                        .fill(Color::WHITE),
                ),
        )
        .drag_threshold(0.0)
        .on_drag(move |app: &mut App, d: &mut Drag, tx: &mut Tx| {
            let live_duration =
                app.plugins.shared.videos.borrow().info(&scrub_plugin, id).map_or(0.0, |i| i.duration);
            if !live_duration.is_finite() || live_duration <= 0.0 || d.w <= 0.0 {
                tx.live_only();
                return;
            }
            let target = ((d.x / d.w).clamp(0.0, 1.0) as f64) * live_duration;
            let event = match d.phase {
                Phase::Down => ScrubEvent::Down { target },
                Phase::Move => ScrubEvent::Move { target },
                Phase::Up => ScrubEvent::Up { target, cancelled: d.cancelled() },
            };
            app.plugins.shared.videos.borrow_mut().scrub(&scrub_plugin, id, event);
            if d.phase == Phase::Move {
                tx.wake_at(tx.clock());
            }
            tx.instant();
        });

    let time_label = rune::el::text_fmt(format_args!("{} / {}", format_time(info.time), format_time(duration)))
        .font(TextStyle::new(11.0, 440.0).lh(14.0).features("\"tnum\""))
        .color(Color::WHITE.alpha(0.9))
        .single_line();

    row()
        .key("plugin-video-controls")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(CONTROL_BAR_H)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .fill(Color::BLACK.alpha(0.62))
        .child(play_btn)
        .child(scrub_track)
        .child(time_label)
        .child(mute_btn)
}
