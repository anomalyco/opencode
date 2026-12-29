use opencode_tui_ui::motion::{
    ACTIVITY_FADE, ACTIVITY_MORPH, Activity, ActivityColors, ActivityLine, ActivitySprites, ActivityState, KittyTarget,
    SPINNER_FRAMES, SPINNER_INTERVAL, balanced_opacity, encode_kitty_command, instance_salt, resolve_spinner_ink,
    set_running, steady_image_id, transient_image_id,
};
use opentui::AppOptions;
use opentui::prelude::*;
use opentui::testing::TestApp;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

fn test_app(width: u16) -> TestApp {
    let theme = Theme { background: Color::TRANSPARENT, ..Theme::default() };
    TestApp::with_options(width, 4, AppOptions { theme, light_theme: None, ..AppOptions::default() })
}

fn dark_colors() -> ActivityColors {
    ActivityColors {
        ink: Color::rgb(238, 238, 238),
        text: Color::rgb(138, 138, 138),
        background: Color::rgb(16, 16, 20),
        warning: Color::rgb(240, 176, 80),
    }
}

fn light_colors() -> ActivityColors {
    ActivityColors {
        ink: Color::rgb(28, 32, 38),
        text: Color::rgb(104, 112, 122),
        background: Color::rgb(248, 249, 250),
        warning: Color::rgb(184, 112, 16),
    }
}

fn wcag_contrast(a: Color, b: Color) -> f64 {
    let lum = |c: Color| {
        let ch = |v: u8| {
            let s = f64::from(v) / 255.0;
            if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

fn drain_output(app: &TestApp) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = app.app().session().drain_output(1 << 20, |chunk| {
        out.extend_from_slice(chunk);
        Ok(chunk.len())
    });
    out
}

#[test]
fn opacity_envelope_periods_and_contrast_floor_hold() {
    assert!((balanced_opacity(0.0) - 0.11).abs() < 1e-12);
    assert!((balanced_opacity(1.0) - 0.88).abs() < 1e-12);
    assert!((balanced_opacity(-5.0) - 0.11).abs() < 1e-12);
    assert!((balanced_opacity(9.0) - 0.88).abs() < 1e-12);
    assert!((balanced_opacity(f64::NAN) - 0.11).abs() < 1e-12);
    assert_eq!(ACTIVITY_MORPH, Duration::from_millis(200));
    assert_eq!(ACTIVITY_FADE, Duration::from_millis(240));

    let expected = [
        (ActivityState::Thinking, 1400),
        (ActivityState::Reading, 1050),
        (ActivityState::Running, 850),
        (ActivityState::Editing, 1150),
        (ActivityState::Agents { agent_count: 3 }, 1500),
        (ActivityState::Retry, 2200),
        (ActivityState::NeedsYou, 1650),
    ];
    for (state, ms) in expected {
        assert_eq!(state.period().round() as u64, ms, "{state:?}");
    }
    let sample = |n| Activity::new(ActivityState::Agents { agent_count: n }).frame(Duration::from_millis(120)).dots();
    assert_eq!(sample(0), sample(1));
    assert_eq!(sample(99), sample(9));
    assert_ne!(sample(1), sample(5));
    assert_ne!(sample(5), sample(9));

    for bg in [Color::rgb(0, 0, 0), Color::rgb(24, 24, 28), Color::rgb(118, 118, 118), Color::rgb(255, 255, 255)] {
        let colors = ActivityColors { background: bg, ..dark_colors() };
        let (neutral, amber, _) = colors.palette();
        assert!(neutral.r == neutral.g && neutral.g == neutral.b, "neutral must be achromatic on {bg:?}: {neutral:?}");
        assert!(wcag_contrast(neutral, bg) >= 4.5, "neutral contrast < 4.5 on {bg:?}: {neutral:?}");
        assert!(wcag_contrast(amber, bg) >= 4.5, "amber contrast < 4.5 on {bg:?}: {amber:?}");
    }
    for colors in [dark_colors(), light_colors()] {
        let (neutral, amber, _) = colors.palette();
        assert_eq!((neutral.r, neutral.g), (neutral.g, neutral.b));
        assert_ne!(amber.r, amber.b, "warning ink keeps amber chroma: {amber:?}");
    }
}

#[test]
fn working_states_are_neutral_and_warning_states_are_amber_with_expected_fallback_glyphs() {
    let working = [
        ActivityState::Thinking,
        ActivityState::Reading,
        ActivityState::Running,
        ActivityState::Editing,
        ActivityState::Agents { agent_count: 2 },
    ];
    for state in working {
        assert!(!state.warning(), "{state:?}");
        assert_eq!(state.fallback_glyph(Duration::ZERO), SPINNER_FRAMES[0]);
        assert_eq!(state.fallback_glyph(SPINNER_INTERVAL * 3), SPINNER_FRAMES[3]);
    }
    assert!(ActivityState::Retry.warning());
    assert!(ActivityState::NeedsYou.warning());
    assert_eq!(ActivityState::Retry.fallback_glyph(SPINNER_INTERVAL * 5), "↻");
    assert_eq!(ActivityState::NeedsYou.fallback_glyph(SPINNER_INTERVAL * 5), "!");
}

#[test]
fn cross_blend_morphs_over_200ms_and_fade_out_holds_pose_over_240ms() {
    let mut activity = Activity::new(ActivityState::Thinking);
    let t0 = Duration::from_secs(1);
    let from_mid = Activity::new(ActivityState::Thinking).frame(t0 + ACTIVITY_MORPH / 2).dots();
    let to_mid = Activity::new(ActivityState::Running).frame(t0 + ACTIVITY_MORPH / 2).dots();

    activity.select(ActivityState::Running, t0, true);
    let mid = activity.frame(t0 + ACTIVITY_MORPH / 2);
    assert!((mid.progress - 0.5).abs() < 1e-12);
    for ((actual, a), b) in mid.dots().into_iter().zip(from_mid).zip(to_mid) {
        assert!((actual - 0.5 * (a + b)).abs() < 1e-12);
    }
    let done = activity.frame(t0 + ACTIVITY_MORPH);
    assert_eq!(done.progress, 1.0);
    assert_eq!(done.dots(), Activity::new(ActivityState::Running).frame(t0 + ACTIVITY_MORPH).dots());

    // Rapid interrupted burst stays bounded and finite with zero NaN.
    for (i, state) in [
        ActivityState::Reading,
        ActivityState::Editing,
        ActivityState::Agents { agent_count: 0 },
        ActivityState::Agents { agent_count: 99 },
        ActivityState::Retry,
    ]
    .into_iter()
    .enumerate()
    {
        activity.select(state, t0 + ACTIVITY_MORPH + Duration::from_millis(20 * i as u64), true);
        let sample = activity.frame(t0 + ACTIVITY_MORPH + Duration::from_millis(20 * i as u64 + 10));
        assert!(sample.dots().into_iter().all(|d| d.is_finite() && (0.11 - 1e-9..=0.88 + 1e-9).contains(&d)));
    }

    // 240 ms fade-out freezes the pose and ignores duplicate finish calls.
    let tf = Duration::from_secs(5);
    let frozen = activity.frame(tf).dots();
    activity.finish(tf, true);
    activity.finish(tf + Duration::from_millis(100), true);
    let fade_mid = activity.frame(tf + ACTIVITY_FADE / 2);
    assert!((fade_mid.opacity - 0.5).abs() < 1e-12);
    assert!(!fade_mid.resting());
    for (actual, base) in fade_mid.dots().into_iter().zip(frozen) {
        assert!((actual - 0.5 * base).abs() < 1e-12);
    }
    let end = activity.frame(tf + ACTIVITY_FADE);
    assert!(end.resting());
    assert_eq!(end.dots(), [0.0; 9]);
}

#[test]
fn animations_off_is_static_with_zero_timers_and_fade_in_does_not_dismiss() {
    let app = test_app(32);
    set_running(app.app(), false);
    let sprites = Rc::new(ActivitySprites::new(app.app()));
    let rested = Rc::new(Cell::new(0_u32));
    let rested_cb = rested.clone();
    let line = ActivityLine::new(app.app(), dark_colors(), sprites, Box::new(|| (None, false)), move || {
        rested_cb.set(rested_cb.get() + 1);
    });
    app.root().add(&line);
    line.show(ActivityState::Running, "Running command".into(), dark_colors());
    let first = app.render().text();
    assert!(first.contains("⠋ Running command"), "{first:?}");
    let idle = app.idle(Duration::from_secs(2));
    assert_eq!((idle.frames, idle.wakeups), (0, 0), "no timer with animations off: {idle:?}");
    assert_eq!(app.render().text(), first);

    // Turning animations on advances; fade_in starts at opacity 0 without firing on_rest; finish fires on_rest once.
    set_running(app.app(), true);
    app.render();
    line.fade_in(Duration::from_millis(200));
    app.render();
    assert!(line.is_active(), "fade_in frame 0 must keep line active");
    assert_eq!(rested.get(), 0);
    app.advance(Duration::from_millis(250));
    app.render();
    assert!(line.is_active());
    assert!(app.text().contains("Running command"), "{}", app.text());

    line.finish();
    app.advance(Duration::from_millis(120));
    app.render();
    assert!(line.is_active(), "still fading out at 120 ms");
    app.advance(Duration::from_millis(220));
    app.render();
    assert!(!line.is_active(), "finished fading out by 340 ms");
    assert_eq!(rested.get(), 1);
    let after = app.idle(Duration::from_secs(2));
    assert_eq!((after.frames, after.wakeups), (0, 0), "no timer after fade-out: {after:?}");

    // A finish fired after a long unrendered gap measures its 240 ms fade from the finish instant, not the last frame.
    line.show(ActivityState::Thinking, "Thinking".into(), dark_colors());
    app.render();
    let timer_line = line.clone();
    app.app().set_timeout(Duration::from_millis(400), move |_| timer_line.finish());
    app.advance(Duration::from_millis(450));
    app.render();
    assert!(line.is_active(), "only 50 ms into the 240 ms fade");
    app.advance(Duration::from_millis(250));
    app.render();
    assert!(!line.is_active(), "300 ms after finish must be rested");
}

#[test]
fn hidden_or_culled_activity_line_stops_ticking() {
    let app = test_app(32);
    set_running(app.app(), true);
    let sprites = Rc::new(ActivitySprites::new(app.app()));
    let line = ActivityLine::new(app.app(), dark_colors(), sprites, Box::new(|| (None, false)), || {});
    let holder = View::new(app.app()).child(&line);
    app.root().add(&holder);
    line.show(ActivityState::Thinking, "Thinking".into(), dark_colors());
    app.render();
    app.advance(Duration::from_millis(80));
    assert!(app.needs_frame(), "live animated line should tick");
    app.render();

    holder.visible(false);
    for _ in 0..5 {
        app.render();
        app.advance(Duration::from_millis(50));
    }
    let idle = app.idle(Duration::from_secs(1));
    assert_eq!((idle.frames, idle.wakeups), (0, 0), "hidden line kept ticking: {idle:?}");
}

#[test]
fn kitty_ids_are_disjoint_and_drop_emits_deletions() {
    for salt in [0_u32, 1, 7, 1023, 4095] {
        for count in [0_u32, 1, 1023, 1024] {
            let s = steady_image_id(salt, count);
            let t = transient_image_id(salt, count);
            let ring = 0x40_0000 | ((salt & 0x3ff) << 12) | (count & 0xfff);
            assert!(s != 0 && s <= 0xff_ffff && (0x80_0000..=0xbf_ffff).contains(&s));
            assert!(t != 0 && t <= 0xff_ffff && (0xc0_0000..=0xff_ffff).contains(&t));
            assert_ne!(s, ring);
            assert_ne!(t, ring);
            assert_ne!(s, t);
            assert_eq!((s >> 10) & 0xfff, salt & 0xfff);
            assert_eq!((t >> 10) & 0xfff, salt & 0xfff);
        }
    }
    // Identical `pid & 0x3ff` clients get distinct salts/IDs from full PID, TMUX_PANE, or entropy.
    let s1 = instance_salt(100, Some("%1"), 42);
    let s2 = instance_salt(1124, Some("%1"), 42);
    let s3 = instance_salt(100, Some("%2"), 42);
    let s4 = instance_salt(100, Some("%1"), 43);
    assert_eq!(100 & 0x3ff, 1124 & 0x3ff);
    assert_ne!(steady_image_id(s1, 0), steady_image_id(s2, 0));
    assert_ne!(steady_image_id(s1, 0), steady_image_id(s3, 0));
    assert_ne!(steady_image_id(s1, 0), steady_image_id(s4, 0));
    assert_ne!(transient_image_id(s1, 0), transient_image_id(s3, 0));

    // Tmux DCS passthrough doubles ESC bytes inside control and payload.
    let mut wrapped = Vec::new();
    encode_kitty_command(&mut wrapped, "a=d,d=I,i=1,q=2", b"x\x1by", true);
    assert_eq!(wrapped, b"\x1bPtmux;\x1b\x1b_Ga=d,d=I,i=1,q=2;x\x1b\x1by\x1b\x1b\\\x1b\\");

    // Static frame uploads one Kitty U=1 placeholder and emits `a=d,d=I` on release and on Drop.
    // (`TestApp::render` drains session output during headless present, so verify the uploaded ID via the
    // placeholder cell's 24-bit foreground and verify `d=I` escape bytes directly from the session output queue.)
    let id_of = |c: Color| (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b);
    let app = test_app(32);
    set_running(app.app(), false);
    let dimmed = Rc::new(Cell::new(false));
    let third_id;
    {
        let sprites = Rc::new(ActivitySprites::new(app.app()));
        let dimmed_read = dimmed.clone();
        let line = ActivityLine::new(
            app.app(),
            dark_colors(),
            sprites.clone(),
            Box::new(move || (Some(KittyTarget { cell: (10, 20), tmux: false }), dimmed_read.get())),
            || {},
        );
        app.root().add(&line);
        sprites.acquire();
        line.show(ActivityState::Thinking, "Thinking".into(), dark_colors());
        let frame = app.render();
        assert!(frame.text().starts_with('\u{10EEEE}'), "{:?}", frame.text());
        let first_id = id_of(frame.cell(0, 0).unwrap().fg);
        assert!((0xc0_0000..=0xff_ffff).contains(&first_id), "unexpected id {first_id:#x}");
        assert_eq!(sprites.cell(), Some((10, 20)));

        // While dimmed under a backdrop, stay on a Kitty placeholder (0.42x transient ID) without flashing Braille.
        dimmed.set(true);
        let dim_frame = app.render();
        assert!(dim_frame.text().starts_with('\u{10EEEE}'), "{:?}", dim_frame.text());
        let dim_id = id_of(dim_frame.cell(0, 0).unwrap().fg);
        assert_ne!(dim_id, first_id);
        assert!((0xc0_0000..=0xff_ffff).contains(&dim_id), "unexpected dimmed id {dim_id:#x}");
        assert_eq!(sprites.cell(), Some((10, 20)));
        dimmed.set(false);
        assert_eq!(id_of(app.render().cell(0, 0).unwrap().fg), first_id);

        // Theme switch replaces the uploaded image with a fresh ID.
        line.set_colors(light_colors());
        let second_id = id_of(app.render().cell(0, 0).unwrap().fg);
        assert_ne!(second_id, first_id);
        assert!((0xc0_0000..=0xff_ffff).contains(&second_id));

        // Release emits `a=d,d=I,i=<second_id>,q=2`.
        assert!(sprites.release());
        let released = String::from_utf8_lossy(&drain_output(&app)).into_owned();
        assert!(released.contains(&format!("a=d,d=I,i={second_id},q=2")), "release must delete id: {released:?}");
        assert_eq!(sprites.cell(), None);

        // Re-upload without calling release(); Drop must delete it.
        line.show(ActivityState::Editing, "Editing".into(), light_colors());
        third_id = id_of(app.render().cell(0, 0).unwrap().fg);
        assert!((0xc0_0000..=0xff_ffff).contains(&third_id));
        line.detach();
    }
    let dropped = String::from_utf8_lossy(&drain_output(&app)).into_owned();
    assert!(dropped.contains(&format!("a=d,d=I,i={third_id},q=2")), "drop must delete id: {dropped:?}");
}

#[test]
fn disabling_animations_mid_morph_settles_deterministically_and_hide_cancels_on_rest() {
    let app = test_app(32);
    set_running(app.app(), true);
    let sprites = Rc::new(ActivitySprites::new(app.app()));
    let rested = Rc::new(Cell::new(0_u32));
    let rested_cb = rested.clone();
    let line = ActivityLine::new(app.app(), dark_colors(), sprites, Box::new(|| (None, false)), move || {
        rested_cb.set(rested_cb.get() + 1);
    });
    app.root().add(&line);
    line.show(ActivityState::Thinking, "Thinking".into(), dark_colors());
    app.render();
    app.advance(Duration::from_millis(240));
    app.render();
    line.show(ActivityState::Running, "Running".into(), dark_colors());
    app.advance(Duration::from_millis(150));
    app.render();
    // Disable mid-morph at arbitrary elapsed time: must settle to exact phase-0 Running, matching a fresh mount.
    set_running(app.app(), false);
    let settled = app.render();

    let fresh_app = test_app(32);
    let fresh = ActivityLine::new(
        fresh_app.app(),
        dark_colors(),
        Rc::new(ActivitySprites::new(fresh_app.app())),
        Box::new(|| (None, false)),
        || {},
    );
    fresh_app.root().add(&fresh);
    fresh.show(ActivityState::Running, "Running".into(), dark_colors());
    let expected = fresh_app.render();
    assert_eq!(settled.text(), expected.text());
    for x in 0..9 {
        assert_eq!(settled.cell(x, 0).unwrap().fg, expected.cell(x, 0).unwrap().fg, "cell {x} mismatch");
    }

    // Hiding after rest() queued a deferred callback suppresses on_rest; re-showing also suppresses it.
    line.finish();
    line.show(ActivityState::Editing, "Editing".into(), dark_colors());
    app.render();
    assert_eq!(rested.get(), 0);
    line.finish();
    line.hide();
    app.render();
    assert_eq!(rested.get(), 0);

    // Off-screen fade-out preserves the full 240 ms deadline instead of collapsing on the first unpainted tick.
    set_running(app.app(), true);
    let holder = View::new(app.app());
    line.detach();
    holder.add(&line);
    app.root().add(&holder);
    line.show(ActivityState::Thinking, "Thinking".into(), dark_colors());
    app.render();
    line.finish();
    holder.visible(false);
    app.advance(Duration::from_millis(100));
    app.render();
    assert!(line.is_active(), "fade must not collapse early while hidden at 100 ms");
    app.advance(Duration::from_millis(220));
    app.render();
    assert!(!line.is_active(), "off-screen fade must finish by 320 ms");
    assert_eq!(rested.get(), 1);

    // Changing state while parked keeps `synced` cleared so revealing 1 s later begins the 200 ms morph at reveal.
    let parked_app = test_app(32);
    let parked_holder = View::new(parked_app.app());
    let parked_line = ActivityLine::new(
        parked_app.app(),
        dark_colors(),
        Rc::new(ActivitySprites::new(parked_app.app())),
        Box::new(|| (None, false)),
        || {},
    );
    parked_holder.add(&parked_line);
    parked_app.root().add(&parked_holder);
    parked_line.show(ActivityState::Thinking, "Thinking".into(), dark_colors());
    parked_app.render();
    parked_app.advance(Duration::from_millis(80));
    parked_app.render();
    parked_holder.visible(false);
    for _ in 0..4 {
        parked_app.render();
        parked_app.advance(Duration::from_millis(20));
    }
    // Change to Running while hidden, flush the label layout update, then wait 1 s (well past 200 ms morph).
    parked_line.show(ActivityState::Running, "Running".into(), dark_colors());
    parked_app.render();
    let idle = parked_app.idle(Duration::from_secs(1));
    assert_eq!((idle.frames, idle.wakeups), (0, 0), "parked state change must not wake loop: {idle:?}");
    let row_fgs = |app: &TestApp| {
        let frame = app.render();
        (2..9_u32).map(|x| frame.cell(x, 0).unwrap().fg).collect::<Vec<_>>()
    };
    parked_holder.visible(true);
    let at_reveal = row_fgs(&parked_app);
    // Compare against a control that revealed immediately without the 1 s hidden wait (exact same clock & progress 0).
    let ref_app = test_app(32);
    let ref_holder = View::new(ref_app.app());
    let ref_line = ActivityLine::new(
        ref_app.app(),
        dark_colors(),
        Rc::new(ActivitySprites::new(ref_app.app())),
        Box::new(|| (None, false)),
        || {},
    );
    ref_holder.add(&ref_line);
    ref_app.root().add(&ref_holder);
    ref_line.show(ActivityState::Thinking, "Thinking".into(), dark_colors());
    ref_app.render();
    ref_app.advance(Duration::from_millis(80));
    ref_app.render();
    ref_line.show(ActivityState::Running, "Running".into(), dark_colors());
    assert_eq!(at_reveal, row_fgs(&ref_app), "morph must not advance while parked");
}

#[test]
fn shared_ticker_stops_on_last_unsubscribe_and_stays_in_lockstep() {
    let app = test_app(16);
    set_running(app.app(), true);
    let sprites = Rc::new(ActivitySprites::new(app.app()));
    let now = app.app().now() + Duration::from_millis(250);
    assert_eq!(sprites.phase(ActivityState::Thinking, now), sprites.phase(ActivityState::Thinking, now));
    assert_eq!(sprites.frame_index(ActivityState::Thinking, now), sprites.frame_index(ActivityState::Thinking, now));

    let hits = Rc::new(Cell::new(0_u32));
    let (h1, h2) = (hits.clone(), hits.clone());
    let first = Rc::new(RefCell::new(Some(sprites.subscribe(move |_| {
        h1.set(h1.get() + 1);
        true
    }))));
    let drop_first = first.clone();
    let second = sprites.subscribe(move |_| {
        h2.set(h2.get() + 10);
        // Dropping an earlier subscriber during dispatch must not leave it as a zombie on subsequent ticks.
        drop(drop_first.borrow_mut().take());
        true
    });
    app.render();
    for _ in 0..4 {
        app.advance(Duration::from_millis(40));
        app.render();
    }
    let before_drop = hits.get();
    assert_eq!(before_drop % 10, 1, "first subscriber must stop after cross-cancel: {before_drop}");
    assert!(before_drop >= 20, "second subscriber must keep running: {before_drop}");
    drop(second);
    let idle = app.idle(Duration::from_secs(1));
    assert_eq!((idle.frames, idle.wakeups), (0, 0), "ticker must stop on last unsubscribe: {idle:?}");
}

#[test]
fn resolve_spinner_ink_preserves_alpha_and_transparent() {
    let neutral = Color::rgb(220, 220, 220);
    assert_eq!(resolve_spinner_ink(Color::DEFAULT_FOREGROUND, neutral), neutral);
    assert_eq!(resolve_spinner_ink(Color::TRANSPARENT, neutral), Color::TRANSPARENT);
    assert_eq!(resolve_spinner_ink(Color::rgba(200, 120, 40, 153), neutral), Color::rgba(200, 120, 40, 153));
    assert_eq!(resolve_spinner_ink(Color::rgba(100, 100, 100, 153), neutral), Color::rgba(220, 220, 220, 153));
}
