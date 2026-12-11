use super::*;

/// Attaches the asymmetric instant-enter / 160 ms exit transition used so `Route::Draft` mounts
/// at once (`Transition::none()`) while fading out behind (`paint_order(-1)`) strictly during a
/// draft-to-session launch (`scope_draft_exit`).
pub(super) fn apply_draft_root_transition(s: &App, root: El) -> El {
    let root = root.paint_order(-1);
    if super::composer::composer_launch_token(s).is_some()
        && !session_view::TimelineHost::reduced_motion(s)
    {
        root.transition(rune::Transition::asymmetric(
            rune::Transition::none(),
            rune::Transition::opacity(),
        ))
        .transition_opacity_motion(
            rune::Anim::INSTANT,
            rune::Curve::tween(0.16, rune::Easing::EXIT),
        )
    } else {
        root.transition(rune::Transition::none())
    }
}

/// Allows an outgoing `Route::Draft` child's 160 ms exit fade to run strictly when this commit
/// transitions into the `Route::Session` launched from that draft, cutting `draft` removal to
/// `Transition::none()` whenever `settings_open()` toggles or another route mounts.
pub(crate) fn scope_draft_exit(s: &App, container: El) -> El {
    let launching_session = !s.settings_open()
        && matches!(rune::Tracked::untracked(&s.route), Route::Session { .. })
        && !session_view::TimelineHost::reduced_motion(s)
        && super::composer::composer_launch_token(s).is_some();
    if launching_session {
        container
    } else {
        container
            .child_exit(rune::Transition::none())
            .child_exit_opacity_motion(rune::Anim::INSTANT)
    }
}

/// The new-session page, as Desktop's `new-session/view.tsx`: the wordmark about a quarter of
/// the way down, the composer 32 below it with where the session will start under that, and the
/// wordmark's Easter egg (`egg`) about them while it's out.
/// `panel_sz`: the panel's `(width, height)` last frame, so Frame 1 positions the wordmark at
/// exact `25.375%` without waiting a frame for `layout_with("draft")` (preventing any mid-fade jump).
pub(crate) fn draft_page(s: &App, p: &Pal, panel_sz: (f32, f32)) -> El {
    let (width, panel_h) = panel_sz;
    // A server that refused our credentials or runs an incompatible version covers the draft
    // (`new-session/route.tsx:42-102`); one that's away leaves it mounted and editable.
    if let Route::Draft(id) = &*s.route
        && let Some(tab) = s.tab(id)
        && let Some(cover) = super::server_unavailable::cover(&tab.server)
    {
        return col()
            .key("draft")
            .transition(rune::Transition::none())
            .grow(1.0)
            .w_full()
            .child(super::server_unavailable::panel(p, cover, &tab.server, Some(id)));
    }
    // The wordmark's top is 25.375% down the panel (`view.tsx:105`), under the 48 pt header;
    // fall back to the already-laid-out `panel` height (minus 28 pt debug status bar when visible)
    // on Frame 1 so there is zero vertical jump.
    let fallback_h = (panel_h > 0.0).then(|| if *s.diag.debug { (panel_h - 28.0).max(0.0) } else { panel_h });
    let draft_h = rune::memo::layout_with("draft", |r| r[3]).or(fallback_h);
    let above_h = draft_h.map(|h| (0.25375 * h - 48.0).max(0.0));
    #[cfg(not(target_arch = "wasm32"))]
    let wrap = {
        let egg = s.kernel.slots.untracked(&crate::egg::EGG).live.is_some();
        let composer = crate::egg::view::composer_part(s, composer(s, p).max_w(880.0));
        let composer = if egg { composer.paint_order(1) } else { composer };
        let tray = crate::egg::view::composer_part(s, super::draft_location::location(s, p, width));
        let wrap = col()
            .key("draft-composer")
            .w_full()
            .mt(32.0)
            .gap(4.0)
            .child(composer)
            .child(tray)
            .children(crate::egg::view::front(s));
        crate::egg::view::composer_wrap(s, wrap)
    };
    #[cfg(target_arch = "wasm32")]
    let wrap = col()
        .key("draft-composer")
        .w_full()
        .mt(32.0)
        .gap(4.0)
        .child(composer(s, p).max_w(880.0))
        .child(super::draft_location::location(s, p, width));
    let after = crate::plugin_host::draft_composer_after_slots(s, p);
    let content = col()
        .key("draft-content")
        .w_full()
        .max_w(880.0)
        .child(crate::egg::view::wordmark(s, p, width, above_h.map(|a| 48.0 + a), p.dark))
        .child(wrap)
        .children((!after.is_empty()).then(|| col().key("plugin-draft-composer-after").w_full().mt(12.0).gap(8.0).children(after)));
    let above = match above_h {
        Some(h) => el().key("above").h(h).shrink(),
        None => el().key("above").grow(0.3),
    };
    let root = apply_draft_root_transition(s, col().key("draft")).grow(1.0).w_full();
    #[cfg(not(target_arch = "wasm32"))]
    let root = root.children(crate::egg::view::under(s).into_iter().flatten());
    let root = root
        .child(row().key("header").h(48.0).pl(14.0).center_y().window_drag().child(collapsed_slot(s)))
        .child(above)
        .child(col().key("draft-column").w_full().px(24.0).center().child(content))
        .child(el().key("below").grow(0.7))
        .children(super::home::tip::new_session(s, p));
    #[cfg(not(target_arch = "wasm32"))]
    let root = root.children(crate::egg::view::over(s, p));
    root
}
