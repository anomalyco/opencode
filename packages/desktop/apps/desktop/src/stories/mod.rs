//! The storybook (⌘⇧D), on Rune's `App::playground`: one story per component, grouped by type,
//! each alone on a plain stage with only its knobs (the values ⌥⇧⌘K tunes) and its triggers
//! beside it. A story is a scene: a fresh fixture world, with its R step setting the component
//! up and starting its motion, so a replay runs the same every time. The app as it was waits
//! beside the playground untouched and comes back on Esc or ⌘⇧D, with the knobs as the stories
//! left them. Answers and sends in a story go nowhere.

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod composer;
#[cfg(not(target_arch = "wasm32"))]
pub mod demo;
#[cfg(not(target_arch = "wasm32"))]
pub mod demo_script;
#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
pub mod fixture_ids;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod open;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod order;
pub mod scenes;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod shell;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod prototypes;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod timeline;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod usage;

#[cfg(target_arch = "wasm32")]
pub mod demo {
    use rune::{KeyEvent, Tx};
    use serde_json::Value;

    use crate::App;

    #[derive(Default)]
    pub struct Demo;

    pub fn requested() -> bool { false }
    pub fn apply(_s: &mut App, _ty: &str, _data: &Value, _tx: &mut Tx) {}
    pub fn key(_s: &mut App, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }
    pub fn poll(_s: &mut App) {}
}

#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
pub(crate) fn sid(s: &crate::App) -> String {
    match &*s.route {
        crate::Route::Session { id, .. } => id.clone(),
        _ => String::new(),
    }
}

/// `items` with those named in `order` first, in that order; the rest keep their place after them.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn ordered<T>(mut items: Vec<T>, order: &[&str], name: impl Fn(&T) -> &str) -> Vec<T> {
    items.sort_by_key(|i| order.iter().position(|n| *n == name(i)).unwrap_or(usize::MAX));
    items
}

#[cfg(not(target_arch = "wasm32"))]
fn has_scene_arg() -> bool {
    std::env::args().any(|a| {
        matches!(a.as_str(), "--scene" | "--list-scenes") || a.starts_with("--scene=")
    })
}

#[cfg(not(any(all(not(target_arch = "wasm32"), feature = "stories"), all(target_arch = "wasm32", feature = "web-preview"))))]
mod disabled {
    use rune::{El, col};

    use crate::{App, palette::Pal};

    #[derive(Clone, Copy)]
    pub struct Stage;

    impl Stage {
        #[allow(dead_code)]
        pub fn watch(&self) -> bool { false }
    }

    pub type SceneEntry = (&'static str, fn(&mut App));

    pub fn scenes() -> &'static [SceneEntry] {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !super::has_scene_arg() {
                return &[];
            }
            static SCENES: std::sync::OnceLock<Box<[SceneEntry]>> = std::sync::OnceLock::new();
            SCENES.get_or_init(|| super::scenes::all().into_boxed_slice())
        }
        #[cfg(target_arch = "wasm32")]
        {
            &[]
        }
    }

    pub fn page(_s: &App, _p: &Pal, _st: Stage) -> El { col() }
}

#[cfg(not(any(all(not(target_arch = "wasm32"), feature = "stories"), all(target_arch = "wasm32", feature = "web-preview"))))]
pub use disabled::{Stage, page, scenes};

#[cfg(any(all(not(target_arch = "wasm32"), feature = "stories"), all(target_arch = "wasm32", feature = "web-preview")))]
mod enabled {
    use std::sync::OnceLock;

    use opencode_kit::model::{Delivery, InboxItem};
    use rune::{Cx, El, Play, Playground, Step, TextEdit, col};
    use rune_knobs::Group;
    use serde_json::{Value, json};

    use super::fixture_ids::CHILD;
    use super::scenes::open_scene;
    use super::sid;
    use crate::knobs::{CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING};
    use crate::palette::{Pal, pal};
    use crate::{App, FIXTURE, view};

    /// What a story's scene draws, and whether it only plays (its composer never takes the keys).
    #[derive(Clone, Copy)]
    pub struct Stage {
        pub(super) view: fn(&App, &Pal) -> El,
        pub(super) watch: bool,
    }

    impl Stage {
        pub fn watch(&self) -> bool { self.watch }
    }

    /// A trigger beside a story: its letter, what it does, and its step.
    pub struct Trigger {
        pub key: char,
        pub label: &'static str,
        pub run: Step<App>,
    }

    impl Trigger {
        pub const fn key(key: char, label: &'static str, run: Step<App>) -> Self {
            Self { key, label, run }
        }
    }

    /// The R trigger: sets the story up in its fresh world and starts its motion; it runs when the
    /// story is chosen and on each replay.
    pub const fn replay(run: Step<App>) -> Trigger {
        Trigger::key('r', "Replay", run)
    }

    #[derive(Clone, Copy)]
    pub struct Story {
        /// "Group/Name".
        pub(crate) path: &'static str,
        /// Sets up its stage in the fresh world, with [`stage`].
        pub(crate) scene: fn(&mut App),
        /// The knobs beside it, which the keyboard reaches with → from the list.
        pub(crate) knobs: &'static [Group],
        pub(crate) keys: &'static [Trigger],
        /// Each variant's name and the value of `App::variant` it sets (1 to 9 pick them).
        pub(crate) variants: &'static [(&'static str, usize)],
    }

    impl Story {
        /// A story on the session stage.
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        pub(crate) const fn session(path: &'static str, keys: &'static [Trigger]) -> Story {
            Story { path, scene: |s| stage(s, native::session_view), knobs: &[], keys, variants: &[] }
        }

        /// A story on the composer stage.
        pub(crate) const fn composer(path: &'static str, keys: &'static [Trigger]) -> Story {
            Story { path, scene: |s| stage(s, composer_view), knobs: &[], keys, variants: &[] }
        }

        pub(crate) const fn knobs(self, knobs: &'static [Group]) -> Story {
            Story { knobs, ..self }
        }

        pub(crate) const fn variants(self, variants: &'static [(&'static str, usize)]) -> Story {
            Story { variants, ..self }
        }
    }

    /// Shared descriptor for the interactive Composer story (also included in the opt-in wasm preview).
    pub(crate) const COMPOSER_STORY_PATH: &str = "Composer/Composer";
    pub(super) const COMPOSER_STORY: Story = Story::composer(COMPOSER_STORY_PATH, &[replay(composer_open)])
        .knobs(&[Group::new("Composer", "stage", &[CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING])])
        .variants(&[("Empty", 0), ("Draft", 1), ("Queued", 2), ("Subagent running", 3), ("Long paste", 4)]);

    /// Every story, in the storybook's order.
    pub fn stories() -> &'static [Story] {
        static ALL: OnceLock<Vec<Story>> = OnceLock::new();
        ALL.get_or_init(|| {
            #[cfg(all(target_arch = "wasm32", feature = "web-preview"))]
            {
                vec![COMPOSER_STORY]
            }
            #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
            {
                super::ordered(rune_register::collect(&native::STORY_LIST), super::order::ORDER, |st| st.path)
            }
        })
    }

    const DRAFT: &str = "Also check that the sidebar recovers after the stream reconnects, and add a test for it";
    pub(super) const STEER_TEXT: &str = "Use the fake clock from the test utils, not a new one";
    pub(super) const QUEUED_TEXT: &str = "Then write up what changed in the PR description";

    // The playground.

    #[cfg(not(target_arch = "wasm32"))]
    fn has_playground_arg() -> bool {
        std::env::args().any(|a| {
            matches!(
                a.as_str(),
                "--playground" | "--plan" | "--list-stories" | "--stories" | "--story"
            ) || a.starts_with("--playground=")
                || a.starts_with("--plan=")
                || a.starts_with("--list-stories=")
                || a.starts_with("--story=")
        })
    }

    #[cfg(target_arch = "wasm32")]
    fn has_playground_arg() -> bool {
        false
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn hidden_by_env() -> bool {
        std::env::var_os("RUNE_PLAYGROUND").is_some_and(|v| v == "0")
    }

    #[cfg(target_arch = "wasm32")]
    fn hidden_by_env() -> bool {
        false
    }

    /// Whether the storybook is enabled for this run: the opt-in static browser playground
    /// (`web-preview`), an explicit playground/story CLI flag (`--playground`, `--plan`,
    /// `--list-stories`, `--stories`, `--story`), or a windowed debug build without
    /// `RUNE_PLAYGROUND=0`. Normal release windowed launches and headless captures without
    /// playground/story flags skip collecting `STORY_LIST` and boxing storybook closures before
    /// window creation.
    pub(crate) fn playground_enabled() -> bool {
        if cfg!(all(target_arch = "wasm32", feature = "web-preview")) {
            return true;
        }
        if has_playground_arg() {
            return true;
        }
        if crate::headless() {
            return false;
        }
        cfg!(debug_assertions) && !hidden_by_env()
    }

    /// Whether this launch needs the collected scene/story tables (`--scene`, `--list-scenes`,
    /// `--list-stories`, `--playground`, `--plan`, `--stories`, `--story`, or an enabled
    /// storybook). Normal windowed release launches and non-scene headless runs skip allocating
    /// `STORY_LIST`, `SCENE_LIST`, and boxed storybook closures at boot.
    pub(crate) fn scenes_needed() -> bool {
        if playground_enabled() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            super::has_scene_arg()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// The window's storybook: each story a scene, its triggers, knobs and variants.
    pub fn playground() -> Playground<App> {
        if !playground_enabled() {
            return Playground::<App>::new().enabled(false);
        }
        let mut pg = Playground::<App>::new()
            .enabled(true)
            .scenes(|name| name.contains('/'))
            .fresh(fresh)
            .keep(keep)
            .typing(|s| {
                !s.fixture_run.stage.is_some_and(|st| st.watch)
                    && (s.composer.focused
                        || s.question_takes_text()
                        || crate::plugin_host::field_focused(s)
                        || s.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).search.focused
                        || s.search.focused
                        || s.kernel.slots.get(&crate::switcher::SWITCHER).search.focused
                        || s.kernel.slots.get(&crate::fork::FORK).search.focused
                        || s.find_focused())
            })
            .folds(
                || dev_json("storybook").and_then(|mut v| serde_json::from_value(v["folded"].take()).ok()).unwrap_or_default(),
                |folded: &[String]| set_dev_json("storybook", json!({ "folded": folded })),
            )
            .widths(
                || {
                    let v = dev_json("storybook.widths");
                    let w = |k: &str| v.as_ref().and_then(|v| v[k].as_f64()).map_or(0.0, |w| w as f32);
                    (w("list"), w("side"))
                },
                |list: f32, side: f32| set_dev_json("storybook.widths", json!({ "list": list, "side": side })),
            );
        for st in stories() {
            for t in st.keys {
                pg = pg.trigger(st.path, t.key, t.label, t.run);
            }
            for &(name, v) in st.variants {
                pg = pg.variant(st.path, name, move |s: &mut App| *s.fixture_run.variant = v);
            }
            if !st.knobs.is_empty() {
                let knobs = st.knobs;
                pg = pg.side_keys(st.path, move |s, active, cx| side(s, knobs, active, cx), rune_knobs::side_key(knobs, |s: &mut App| &mut s.diag.knobs));
            }
        }
        pg
    }

    /// Whether storybook folds and column widths read/write persistent storage (`rune.dev`).
    /// Disabled in headless runs and in the opt-in static browser playground (`web-preview`).
    fn persist_storybook() -> bool {
        !crate::headless() && !cfg!(all(target_arch = "wasm32", feature = "web-preview"))
    }

    fn dev_json(key: &str) -> Option<Value> {
        persist_storybook().then(|| crate::storage::json(crate::storage::DEV, key)).flatten()
    }

    fn set_dev_json(key: &str, value: Value) {
        if persist_storybook() {
            crate::storage::set_json(crate::storage::DEV, key, &value);
        }
    }

    pub type SceneEntry = (&'static str, fn(&mut App));

    /// The app's scenes, then a scene per story under its path.
    pub fn scenes() -> &'static [SceneEntry] {
        if !scenes_needed() {
            return &[];
        }
        static SCENES: OnceLock<Box<[SceneEntry]>> = OnceLock::new();
        SCENES.get_or_init(|| super::scenes::all().into_iter().chain(stories().iter().map(|st| (st.path, st.scene))).collect())
    }

    /// A story's world: the fixture, opened on its session, with what stays the same between the
    /// app and its stories.
    fn fresh(real: &App) -> App {
        let mut w = App::empty();
        w.load_fixture(FIXTURE);
        w.diag.knobs = real.diag.knobs.clone();
        *w.zoom = *real.zoom;
        *w.sidebar_w = *real.sidebar_w;
        *w.sidebar_open = *real.sidebar_open;
        *w.appearance_state.reduced_motion = *real.appearance_state.reduced_motion;
        *w.diag.debug = *real.diag.debug;
        w.settings.scheme = real.settings.scheme;
        w.settings.theme = real.settings.theme.clone();
        (w.settings.ui_font, w.settings.code_font) = (real.settings.ui_font, real.settings.code_font);
        w.settings.text_renderer = real.settings.text_renderer;
        w.settings.renderer = real.settings.renderer;
        w.set_active_renderer(real.active_renderer());
        w.set_render_tier(real.render_tier());
        w.settings.readability = real.settings.readability;
        *w.clock = *real.clock;
        // Relative times read as the fixture has them, however long the app has run.
        *w.fixture_run.base_ms -= (*real.clock * 1000.0) as i64;
        *w.now_ms = *w.fixture_run.base_ms + (*real.clock * 1000.0) as i64;
        w.waker = real.waker.clone();
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        native::serve_pictures(&w);
        if let Some(waker) = (*w.waker).clone() {
            w.composer_ext.attach.set_waker(waker.clone());
            w.appearance_state.icons.set_waker(waker.clone());
            w.kernel.slots.get(&crate::app::MATH).set_waker(waker.clone());
            w.kernel.slots.get_mut(&crate::mentions::MENTIONS).set_waker(waker.clone());
            w.kernel.slots.get_mut(&crate::switcher::SWITCHER).set_waker(waker.clone());
            w.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.set_waker(waker);
        }
        open_scene(&mut w);
        w
    }

    /// What the stories tuned stays in the app.
    fn keep(stage: &App, real: &mut App) {
        real.diag.knobs = stage.diag.knobs.clone();
        crate::knobs::reseed_mirrors(real);
    }

    /// Sets up a story's stage: `view` alone on it.
    pub(crate) fn stage(s: &mut App, view: fn(&App, &Pal) -> El) {
        *s.fixture_run.stage = Some(Stage { view, watch: false });
    }

    fn knobs_style(p: &Pal) -> rune_knobs::Style {
        if p.dark {
            return rune_knobs::Style::dark();
        }
        rune_knobs::Style {
            bg: p.bg_base,
            inset: p.bg_deep,
            raised: p.pressed,
            fg: p.text,
            fg2: p.muted,
            fg3: p.faint,
            fill: p.layer1,
            fill_hover: p.hover,
            fill_selected: p.pressed,
            slider: p.faint.alpha(0.55),
            slider_hover: p.faint.alpha(0.7),
            slider_active: p.muted.alpha(0.8),
            handle: p.text,
            border: p.ring,
            rule: p.text.alpha(0.03),
            rim: p.ring,
            shadow: p.shadow,
            outline: p.text.alpha(0.55),
        }
    }

    /// The story's knobs, beside its stage; `active` with the keyboard on them.
    fn side(s: &App, knobs: &'static [Group], active: bool, cx: &mut Cx<App>) -> El {
        let p = &pal(s.dark(cx));
        rune_knobs::inline(&s.diag.knobs, knobs, knobs_style(p), |s: &mut App| &mut s.diag.knobs, active)
    }

    /// The stage: the story's component alone on the window's ground (`zoom` provides opaque `p.bg_deep`).
    pub fn page(s: &App, p: &Pal, st: Stage) -> El {
        let stage = col().key("story-stage").w_full().h_full().padding(24.0).center().child((st.view)(s, p));
        if p.bg_deep.a < 1.0 { stage.fill(p.bg_deep) } else { stage }
    }

    /// A component's frame on the stage: the panel's surface, as wide as the timeline's column.
    pub(crate) fn frame(p: &Pal, key: &str) -> El {
        col().key(key).w_full().max_w(820.0).radius(10.0).fill(p.bg_base).shadow(1.0, 2.0, p.shadow).box_shadow(Pal::ring_out(p.ring)).clip_soft(0.0)
    }

    pub(crate) fn composer_view(s: &App, p: &Pal) -> El {
        frame(p, "story-composer").pt(16.0).child(view::story_composer(s, p))
    }

    fn composer_open(s: &mut App, tx: &mut Play<App>) {
        s.finish_stream();
        match *s.fixture_run.variant {
            1 => *s.composer = TextEdit::new(DRAFT),
            2 => pending(s),
            3 => {
                s.running.insert(CHILD.into());
            }
            // A call transcript pasted whole: the editor stops at its cap and shows the end.
            4 => {
                *s.composer = TextEdit::new(long_paste());
                tx.scroll_to_bottom_instant("editor");
            }
            _ => {}
        }
    }

    /// Three hundred lines of a call transcript.
    pub(crate) fn long_paste() -> String {
        (1..=300).map(|i| format!("[{:02}:{:02}] {}: so the composer grows with every line we paste, line {i} of the call transcript",
            i / 60, i % 60, if i % 2 == 0 { "Kit" } else { "Dax" })).collect::<Vec<_>>().join("\n")
    }

    /// The open session still running, with a steer and a queued prompt waiting for it.
    fn pending(s: &mut App) {
        let id = sid(s);
        s.running.insert(id.clone());
        let inbox = s.inboxes.entry(id).or_default();
        let item = |id: &str, text: &str, delivery| InboxItem { id: id.into(), text: text.into(), delivery, files: vec![] };
        inbox.upsert(item("msg_story_steer", STEER_TEXT, Delivery::Steer));
        inbox.upsert(item("msg_story_queue", QUEUED_TEXT, Delivery::Queue));
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(super) mod native {
        use std::sync::{Arc, OnceLock};

        use opencode_kit::model::{Attachment, Message};
        use rune::{El, Play, TextEdit, Tx};
        use rune_knobs::Group;
        use rune_register::{register, slice};
        use serde_json::{Value, json};

        use super::super::{fixture_ids::CHILD, sid};
        use super::{COMPOSER_STORY, QUEUED_TEXT, STEER_TEXT, Story, Trigger, frame, replay, stage};
        use crate::knobs::{ACTIONS_TAIL, CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING, IMAGE_FLIGHT, ROW_GROWTH, WORKING};
        use crate::palette::Pal;
        use crate::turns::{self, Block};
        use crate::{App, view};

        pub(crate) const ROW_KNOBS: &[Group] = &[Group::new("Rows", "stage", &[ROW_GROWTH])];

        slice!(pub STORY_LIST: Story);

        register!(STORY_LIST: Story = [
            Story { path: "Composer/Composer", ..COMPOSER_STORY },
            Story::session("Composer/Queue dock", &[replay(queue_open), Trigger::key('q', "Queue one", queue), Trigger::key('d', "Deliver the oldest", deliver_queued)]).knobs(ROW_KNOBS),
            Story { path: "Header/Session header", scene: |s| stage(s, header_view), knobs: &[], keys: &[replay(|s, _| s.finish_stream())], variants: &[] },
            Story::session("Timeline/Remote prompt", &[replay(|s, tx| { s.finish_stream(); tx.after(0.4, arrive); }), Trigger::key('a', "Another arrives", arrive)]),
            Story::session("Timeline/Send", &[replay(|s, tx| { s.finish_stream(); *s.composer = TextEdit::new(SEND_TEXT); tx.after(0.6, send); }), Trigger::key('s', "Send", send)]).knobs(ROW_KNOBS),
            Story::session("Timeline/Streaming text", &[replay(stream_open), Trigger::key('f', "Finish the stream", |s, _| while let Some((_, ty, d)) = s.fixture_run.playback.pop_front() { s.apply_event(&ty, &d); })]).knobs(ROW_KNOBS),
            Story::session("Timeline/Tool rows", &[replay(|s, tx| { s.finish_stream(); tx.after(0.4, send); tx.after(4.6, fold_tools); tx.after(6.2, fold_tools); }), Trigger::key('t', "Fold or unfold the tools", fold_tools)]).knobs(ROW_KNOBS),
            Story::session("Timeline/Working", &[Trigger::key('r', "Restart the run", |s, tx| { s.finish_stream(); tx.after(0.4, start); }), Trigger::key('l', "Change the label", relabel), Trigger::key('d', "End the run", finish)]).knobs(&[WORKING]),
            Story::session("Timeline/Steer and Pending", &[
                replay(steer_open),
                Trigger::key('s', "Steer", steer),
                Trigger::key('d', "Deliver", |s, tx| deliver_next(s, false, tx)),
                Trigger::key('q', "Queue one", |s, tx| prompt(s, QUEUED_TEXT, true, tx)),
                Trigger::key('f', "Finish the turn", finish),
            ]).knobs(ROW_KNOBS),
            Story::session("Timeline/Subagent", &[replay(subagent_open), Trigger::key('s', "Start the subagent", |s, tx| child_exec(s, false, tx)), Trigger::key('f', "Finish it", |s, tx| child_exec(s, true, tx))])
                .knobs(&[Group::new("Subagent", "stage", &[CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING])]),
            Story::session("Timeline/Images", &[
                replay(images_open),
                Trigger::key('o', "Open the first image", view_image),
                Trigger::key('z', "Zoom in", |s, tx| s.composer_ext.attach.store.zoom.zoom_in(tx)),
                Trigger::key('e', "Escape", |_, tx| tx.press(rune::Key::Escape)),
            ]).knobs(&[Group::new("Images", "stage", &[IMAGE_FLIGHT, ROW_GROWTH])]),
            Story::session("Timeline/Turn actions", &[replay(|s, tx| { finish_running(s); tx.after(1.0, finish); }), Trigger::key('w', "Start working", start), Trigger::key('f', "Finish", finish)])
                .knobs(&[Group::new("Turn actions", "stage", &[ACTIONS_TAIL])]),
            Story::session("Timeline/Copy tick", &[replay(copy_last)]),
        ]);

        const SEND_TEXT: &str = "Can you also check the reconnect jitter?";
        const STEER_AGAIN: &str = "And keep the retry budget as it is";
        const ARRIVED: &str = "msg_zzzzstory0000";
        const LABELS: &[&str] = &["Working", "Thinking", "Running the tests", "Searching the codebase"];
        const REPLY_PICTURE: &str = "after.png";

        /// [`stage`] for a story that only plays.
        pub(crate) fn watch(s: &mut App, view: fn(&App, &Pal) -> El) {
            *s.fixture_run.stage = Some(super::Stage { view, watch: true });
        }

        pub(crate) fn header_view(s: &App, p: &Pal) -> El {
            frame(p, "story-header").child(view::story_header(s, p))
        }

        pub(crate) fn ticking_view(s: &App, p: &Pal) -> El {
            frame(p, "story-ticking").h_full().max_h(680.0).child(view::story_header(s, p)).child(view::story_session(s, p))
        }

        pub(crate) fn session_view(s: &App, p: &Pal) -> El {
            // With the drawn menus' layer, so a story can show one (a right-click's).
            frame(p, "story-session").h_full().max_h(680.0).child(view::story_session(s, p)).children(crate::popup::view(s, p))
        }

        pub(crate) fn opening_view(s: &App, p: &Pal) -> El {
            frame(p, "story-opening").h_full().max_h(680.0).child(super::super::open::view(s, p))
        }

        pub(crate) fn history_view(s: &App, p: &Pal) -> El {
            frame(p, "story-history").h_full().max_h(680.0).child(super::super::shell::history::view(s, p))
        }

        pub(crate) fn scroll_key(s: &App) -> String { format!("scroll-{}", sid(s)) }

        /// Plays a server event in the next poll.
        pub(crate) fn emit(s: &mut App, ty: &str, mut data: Value, tx: &mut Tx) {
            if data["sessionID"].is_null() {
                data["sessionID"] = sid(s).into();
            }
            s.schedule(*s.clock, ty, data);
            tx.wake_after(std::time::Duration::ZERO);
        }

        fn copy_last(s: &mut App, tx: &mut Play<App>) {
            s.finish_stream();
            *s.timeline_fx.copied = crate::copied::Copied::default();
            let last = s
                .transcripts
                .get(&sid(s))
                .and_then(|t| t.messages.iter().rev().find(|m| matches!(m, Message::Assistant(_))))
                .map(|m| m.id().to_owned());
            if let Some(m) = last {
                tx.after(0.4, move |s, tx| s.mark_copied(format!("copy-{m}"), tx));
            }
        }

        fn arrive(s: &mut App, tx: &mut Play<App>) {
            let sends = s.kernel.slots.get_mut(&crate::app::FIXTURE_SENDS);
            *sends += 1;
            let n = *sends as usize;
            let text = ["Sent from my phone: does this cover the laptop waking on battery too?", "And on a flaky hotel network?", "One more: what about a VPN dropping?"];
            emit(s, "session.prompted", json!({ "messageID": format!("{ARRIVED}{n}"), "text": text[(n - 1) % text.len()] }), tx);
        }

        fn send(s: &mut App, tx: &mut Play<App>) { prompt(s, SEND_TEXT, false, tx); }

        pub(crate) fn prompt(s: &mut App, text: &str, queue: bool, tx: &mut Tx) {
            *s.composer = TextEdit::new(text);
            s.submit(queue, tx);
        }

        pub(crate) fn stream_open(s: &mut App, _: &mut Play<App>) {
            let id = sid(s);
            s.start_stream_if_due(&id);
        }

        pub(crate) fn last_tool_group_key(s: &App) -> Option<String> {
            let t = s.transcripts.get(&sid(s))?;
            let mut steps = Vec::new();
            for m in &t.messages {
                match m {
                    Message::Assistant(a) => steps.push(a),
                    _ => steps.clear(),
                }
            }
            turns::fold(&steps, false).into_iter().rev().find_map(|b| match b {
                Block::Group { key, .. } => Some(key),
                _ => None,
            })
        }

        fn fold_tools(s: &mut App, _: &mut Play<App>) {
            if let Some(k) = last_tool_group_key(s) {
                s.toggle_expanded(&k);
            }
        }

        fn finish_running(s: &mut App) {
            s.finish_stream();
            let id = sid(s);
            s.running.insert(id);
        }

        fn start(s: &mut App, tx: &mut Play<App>) { emit(s, "session.execution.started", json!({}), tx); }
        fn finish(s: &mut App, tx: &mut Play<App>) { emit(s, "session.execution.succeeded", json!({}), tx); }

        fn relabel(s: &mut App, _: &mut Play<App>) {
            let at = LABELS.iter().position(|l| *l == s.timeline_fx.working.label()).unwrap_or(0);
            let now = *s.clock;
            s.timeline_fx.working.relabel(LABELS[(at + 1) % LABELS.len()], now);
        }

        fn steer_open(s: &mut App, tx: &mut Play<App>) {
            finish_running(s);
            *s.composer = TextEdit::new(STEER_TEXT);
            tx.after(0.5, |s, tx| prompt(s, STEER_TEXT, false, tx));
            tx.after(2.3, |s, tx| deliver_next(s, false, tx));
        }

        fn steer(s: &mut App, tx: &mut Play<App>) {
            let steering = s.inbox_for(&sid(s)).map_or(0, |i| i.steering().count());
            prompt(s, if steering == 0 { STEER_TEXT } else { STEER_AGAIN }, false, tx);
        }

        fn deliver_next(s: &mut App, queued: bool, tx: &mut Tx) {
            if let Some(id) = s.inbox_for(&sid(s)).and_then(|i| if queued { i.queued().next() } else { i.steering().next() }).map(|i| i.id.clone()) {
                emit(s, "session.inbox.delivered", json!({ "inboxID": id }), tx);
            }
        }

        fn queue_open(s: &mut App, tx: &mut Play<App>) {
            finish_running(s);
            tx.after(0.4, queue);
            tx.after(1.2, queue);
            tx.after(2.4, deliver_queued);
            tx.after(3.2, deliver_queued);
        }

        pub(crate) fn queue(s: &mut App, tx: &mut Play<App>) {
            let queued = s.inbox_for(&sid(s)).map_or(0, |i| i.queued().count());
            prompt(s, [QUEUED_TEXT, STEER_AGAIN][queued % 2], true, tx);
        }

        pub(crate) fn deliver_queued(s: &mut App, tx: &mut Play<App>) { deliver_next(s, true, tx); }

        fn subagent_open(s: &mut App, tx: &mut Play<App>) {
            s.finish_stream();
            s.running.remove(CHILD);
            tx.after(0.4, |s, tx| child_exec(s, false, tx));
            tx.after(2.8, |s, tx| child_exec(s, true, tx));
        }

        fn child_exec(s: &mut App, succeeded: bool, tx: &mut Tx) {
            let ty = if succeeded { "session.execution.succeeded" } else { "session.execution.started" };
            emit(s, ty, json!({ "sessionID": CHILD }), tx);
        }

        fn pictures() -> &'static [Attachment] {
            static PICS: OnceLock<Vec<Attachment>> = OnceLock::new();
            PICS.get_or_init(|| {
                let shot = |name: &str, size, a, b| Attachment { mime: "image/png".into(), name: name.into(), bytes: Arc::from(gradient(size, a, b)), media: None };
                vec![
                    shot("sidebar.png", (640, 400), [0.22, 0.36, 0.86], [0.62, 0.32, 0.78]),
                    shot("reconnect.png", (480, 480), [0.95, 0.55, 0.25], [0.86, 0.24, 0.42]),
                ]
            })
        }

        pub(crate) fn serve_pictures(w: &App) {
            w.composer_ext.attach.store.markdown.set_fetch(
                Arc::new(|_: &str, path: &str| {
                    let res = if path == REPLY_PICTURE { Ok(reply_picture().to_vec()) } else { Err("not in the storybook".into()) };
                    Box::pin(async move { res })
                }),
                Arc::new(|_: &str| Box::pin(async { Err("offline".into()) })),
            );
        }

        pub(crate) fn add_picture_reply(s: &mut App) {
            let text = format!("Fixed: the first heartbeat after a wake now waits for the socket. Here it is after the fix:\n\n![The sidebar after the fix](/story/{REPLY_PICTURE})\n");
            let reply = opencode_kit::model::Assistant { id: format!("{ARRIVED}imgreply"), completed: Some(1).into(), parts: vec![opencode_kit::model::Part::Text { text: text.into() }].into(), ..Default::default() };
            let session = sid(s);
            if let Some(t) = s.transcripts.get_mut(&session) { t.messages.push(Message::Assistant(reply)); }
        }

        fn reply_picture() -> &'static [u8] {
            static PIC: OnceLock<Vec<u8>> = OnceLock::new();
            PIC.get_or_init(|| gradient((1200, 760), [0.16, 0.62, 0.52], [0.18, 0.30, 0.70]))
        }

        fn gradient((w, h): (u32, u32), a: [f32; 3], b: [f32; 3]) -> Vec<u8> {
            let mut rgba = Vec::with_capacity((w as usize).saturating_mul(h as usize).saturating_mul(4));
            for y in 0..h {
                for x in 0..w {
                    let t = (x as f32 / w as f32 * 0.7 + y as f32 / h as f32 * 0.3).clamp(0.0, 1.0);
                    let c = |i: usize| ((a[i] + (b[i] - a[i]) * t) * 255.0) as u8;
                    rgba.extend_from_slice(&[c(0), c(1), c(2), 255]);
                }
            }
            rune::ClipboardImage::from_rgba(w, h, &rgba).map(|img| img.png().to_vec()).unwrap_or_default()
        }

        fn images_open(s: &mut App, tx: &mut Play<App>) {
            s.finish_stream();
            tx.after(0.4, |s, tx| {
                let id = format!("{ARRIVED}img");
                opencode_kit::model::set_user_files(&id, pictures().to_vec());
                let quote = "One call for you: the sidebar reconnects on wake, but it drops the first heartbeat after the socket comes back";
                opencode_kit::model::set_user_comments(&id, vec![opencode_kit::model::Quote { text: quote.into(), comment: None, source: None }.into()]);
                emit(s, "session.prompted", json!({ "messageID": id, "text": "Here's the sidebar after a wake, and the reconnect log" }), tx);
            });
            tx.after(0.7, |s, tx| {
                add_picture_reply(s);
                tx.animated();
            });
            tx.after(1.6, view_image);
            tx.after(2.6, |s, tx| s.composer_ext.attach.store.zoom.zoom_in(tx));
            tx.after(3.6, |_, tx| tx.press(rune::Key::Escape));
            tx.after(3.8, |_, tx| tx.press(rune::Key::Escape));
        }

        fn view_image(s: &mut App, tx: &mut Play<App>) {
            let id = format!("{ARRIVED}img");
            crate::attachments::view_image(s, &format!("user-attachments:{id}"), &opencode_kit::model::user_files(&id), 0, tx);
        }
    }
}

#[cfg(any(all(not(target_arch = "wasm32"), feature = "stories"), all(target_arch = "wasm32", feature = "web-preview")))]
pub use enabled::{Stage, page, playground, scenes};
#[cfg(all(feature = "knobs", any(all(not(target_arch = "wasm32"), feature = "stories"), all(target_arch = "wasm32", feature = "web-preview"))))]
pub use enabled::stories;
#[cfg(any(all(not(target_arch = "wasm32"), feature = "stories"), all(target_arch = "wasm32", feature = "web-preview")))]
pub(crate) use enabled::playground_enabled;
#[cfg(all(feature = "knobs", any(all(not(target_arch = "wasm32"), feature = "stories"), all(target_arch = "wasm32", feature = "web-preview"))))]
pub(crate) use enabled::scenes_needed;
#[cfg(any(all(not(target_arch = "wasm32"), feature = "stories"), all(target_arch = "wasm32", feature = "web-preview")))]
#[allow(unused_imports)]
pub(crate) use enabled::{COMPOSER_STORY_PATH, composer_view, frame, long_paste, stage};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use enabled::{Story, Trigger, replay};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use enabled::native::STORY_LIST;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
#[allow(unused_imports)]
pub(crate) use enabled::native::{
    ROW_KNOBS, add_picture_reply, deliver_queued, emit, header_view, history_view,
    last_tool_group_key, opening_view, prompt, queue, scroll_key, serve_pictures,
    session_view, stream_open, ticking_view, watch,
};
