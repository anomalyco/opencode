use super::*;

// ---------------------------------------------------------------------------------------------
// Home's session search (`HomeSessionSearch` in `home/sessions/view.tsx`): the field, and while
// it has focus and text, its results in a floating panel that holds the field 6 in from its top.

/// `h-9 rounded-[6px] py-1 ps-3 pe-2 gap-2`, `bg-layer-02/60`, `bg-layer-02` hovered or focused.
pub(super) fn field(s: &App, p: &Pal, selected: Option<&model::Project>, width: f32, window_h: f32, narrow: bool, scoped: bool) -> El {
    let open = s.home_search_open();
    let open_search = open.then(|| {
        let results = s.home_search_results(selected);
        let ids: Vec<String> = results.iter().map(|r| r.id.to_string()).collect();
        let active = s.home_search_active(&ids);
        (results, active)
    });
    let active_key = open_search.as_ref().and_then(|(_, active)| active.as_deref()).map(|id| format!("sr-{id}"));
    let placeholder = placeholder(s, selected);
    let input = session_view::style::field(&s.search, HOME)
        .key("search-input")
        // Named by its placeholder, which goes once a letter is typed.
        .label(placeholder.to_owned());
    let input = match active_key {
        Some(key) => input.active_descendant(key),
        None => input,
    };
    // Not `search`: that key is the titlebar's and the sidebar's Search sessions button.
    let mut field = row()
        .key("home-search")
        .w_full()
        .h(36.0)
        .pl(12.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(if s.search.focused { p.layer2 } else { p.search_bg })
        .hover(p.layer2)
        .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
        .child(
            // The input's 24 line (13/24, `home-sessions`, no negative tracking), which its selection fills.
            input
                .spellcheck(s.settings.spellcheck)
                .single_line()
                .grow(1.0)
                .shrink()
                .h(24.0)
                .color(p.text)
                .placeholder(placeholder, p.faint)
                .caret(p.text, p.selection).selection_style(p.field_selection)
                .on_edit(|s: &mut App| &mut s.search)
                .on_input_change(|s: &mut App, _: &mut Tx| {
                    super::list::clear_home_search_pending(s);
                    s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).query_changed();
                })
                // The window's command keys first, as from the composer: Alt+Home back to the tab.
                .on_input_key(|s: &mut App, ev, tx| {
                    crate::tab_hints::key_down(s, ev, tx);
                    if crate::keys::global(s, ev, tx) || crate::knobs::open_key(s, ev, tx) {
                        return true;
                    }
                    let handled = s.home_search_key(ev, tx);
                    if handled {
                        super::list::clear_home_search_pending(s);
                    }
                    handled
                }),
        );
    if !s.search.text.is_empty() {
        let (size, glyph) = if s.settings.home_search() { (24.0, 16.0) } else { (20.0, 20.0) };
        field = field.child(
            row()
                .key("search-clear")
                .role("button")
                .label_static(opencode_i18n::t!("common.clear"))
                .size(size, size)
                .center()
                .radius(4.0)
                .focus_inset(p)
                .hover(p.hover)
                .press(p.pressed)
                .hover_motion(INSTANT, INSTANT)
                .on_press(|s: &mut App, tx: &mut Tx| s.clear_home_search(true, tx))
                .child(icon(&ic::CLOSE, glyph).color(p.icon_muted)),
        );
    }
    // searchScope: the project picker in the field (oute.tsx scoped).
    if scoped {
        if !s.search.text.is_empty() {
            field = field.child(el().key("scope-divider").mx(2.0).w(1.0).h(16.0).fill(p.border_muted).a11y_hidden());
        }
        field = field.child(super::projects::scope_trigger(s, p, selected));
    }
    let root = col().key("home-search-root").w_full();
    let Some((results, active)) = open_search else {
        return root.child(field);
    };
    root.child(panel(s, p, selected, &results, active.as_deref(), width, window_h, narrow)).child(field)
}

/// `search.ts:101-113`: "Search sessions in <project>" for a selected project; with several
/// servers, "Search sessions in <server>"; else "Search sessions".
fn placeholder(s: &App, selected: Option<&model::Project>) -> String {
    if let Some(proj) = selected {
        return opencode_i18n::t!("home.sessions.search.placeholder.scoped", scope = proj.name);
    }
    let key = crate::projects::home::server(s);
    let servers = &s.kernel.slots.get(&crate::projects::HOME_STATE).servers;
    match servers.iter().find(|v| v.key == key).filter(|_| servers.len() > 1) {
        Some(v) => opencode_i18n::t!("home.sessions.search.placeholder.scoped", scope = v.label),
        None => opencode_i18n::t!("home.sessions.search.placeholder").into(),
    }
}

/// The results panel: `rounded-[12px] bg-base`, the floating elevation, 6 out from the field on
/// every side but the bottom; `pt-9` keeps the field's room, then `pt-4` before the results.
#[allow(clippy::too_many_arguments)]
fn panel(s: &App, p: &Pal, selected: Option<&model::Project>, results: &[&SessionInfo], active: Option<&str>, width: f32, window_h: f32, narrow: bool) -> El {
    let show_project = selected.is_none();
    // A result: `pl-[18px] pr-6`, the avatar and `gap-1.5`, inside the panel 12 wider than the field.
    let labels_w = (width + 12.0 - 18.0 - 24.0 - 16.0 - if cfg!(target_arch = "wasm32") { 8.0 } else { 6.0 }).max(0.0);
    let partial = s.indexing_history(crate::fulltext::Surface::Home);
    let body = if partial && results.is_empty() {
        el()
    } else if s.home_search_loading() && results.is_empty() {
        // `px-4 py-3`, a 16 pt Loader.
        row().key("home-search-loading").w_full().px(16.0).py(12.0).center().child(rune_kit::Loader::new().size(16.0).build(&crate::palette::kit(p)))
    } else if results.is_empty() {
        // `my-1.5 px-4 pb-2`, 13/16 muted.
        row()
            .key("home-search-empty")
            .w_full()
            .px(16.0)
            .pb(8.0)
            .my(6.0)
            .child(text(opencode_i18n::t!("home.sessions.search.noResults", query = s.search.text.trim())).font(UI).color(p.muted).truncate())
    } else {
        let q = s.search.text.trim();
        let fold = opencode_search::SearchFold::for_query(q);
        let snap = super::list::HomeStatusSnap::of(s);
        let rows = col()
            .key("home-search-rows")
            .w_full()
            .gap(1.0)
            .pb(8.0)
            .children(results.iter().map(|ses| {
                // A session only its messages matched shows the line of context under its row.
                let found = s.fulltext_row(crate::fulltext::Surface::Home, &ses.id).filter(|_| !fold.fold(&title_of(ses)).contains(&fold.fold(q)));
                let hit = found.as_ref().map(|(rows, at)| &rows[*at]);
                // A reader hears what matched with the row; the line itself is a picture of it.
                let desc = hit.map(|h| h.snippet.text.as_str());
                let r = result_row(s, p, ses, &snap, active == Some(ses.id.as_str()), show_project, labels_w, narrow, desc);
                let Some(hit) = hit else { return r };
                let id = ses.id.clone();
                let line = row()
                    .key("srf-line")
                    .w_full()
                    .pl(18.0 + 22.0)
                    .pr(24.0)
                    .pb(6.0)
                    .a11y_hidden()
                    .on_press(move |s: &mut App, tx: &mut Tx| s.open_home_result(&id, tx))
                    .child(crate::switcher::snippet_line_parts(p, hit.kind, &hit.snippet, hit.more));
                opencode_ui::virtual_key::with_prefixed_key("srf-", ses.id.as_str(), |k| {
                    col().key(k)
                })
                .w_full()
                .child(r)
                .child(line)
            }));
        col()
            .key("home-search-results")
            .w_full()
            // `my-1.5 pl-[18px] pr-6`.
            .child(row().key("home-search-label").w_full().pl(18.0).pr(24.0).my(6.0).a11y_hidden().child(text(opencode_i18n::t!("home.sessions.search.sessions")).font(UI).color(p.muted)))
            // `max-h-[min(20rem,40dvh)]`.
            // `MenuScroll` (`home/sessions/view.tsx:459`): its thumb shows while the list scrolls.
            .child(
                session_view::scroller::scroller("home-search-list").bar(session_view::scroller::Bar::MenuScroll).build::<App>(
                    p,
                    col()
                        .w_full()
                        .max_h(320.0f32.min(window_h * 0.4))
                        .clip_soft(0.0)
                        .on_wheel(|s: &mut App, _, tx: &mut Tx| {
                            super::list::on_home_wheel(s, tx);
                            false
                        })
                        .on_scroll_offset(super::list::watch_home_scroll(s, super::list::ScrollTarget::Search)),
                    rows,
                ),
            )
    };
    col()
        .key("home-search-panel")
        .role("listbox")
        .label_static(opencode_i18n::t!("home.sessions.search.sessions"))
        .pin(Some(-6.0), Some(-6.0), Some(-6.0), None)
        .pt(36.0 + 16.0)
        .radius(12.0)
        .fill(p.bg_base)
        .elevate(p.floating)
        .transition(rune::Transition::none())
        .motion(rune::Spring::NONE)
        // Presses in the panel keep the field focused, so it stays open until a result opens.
        .keeps_text_selection()
        .child(body)
        .children(partial.then(|| row().key("home-search-indexing").role("status").px(18.0).pb(8.0)
            .child(text(opencode_i18n::t!("rune.search.partial")).font(session_view::style::UI_SMALL).color(p.muted))))
}

/// `HomeSessionSearchResultRow`: 40 tall, `pl-[18px] pr-6`, the overlay when hovered or
/// highlighted; the pointer highlights it.
#[allow(clippy::too_many_arguments)]
fn result_row(
    s: &App,
    p: &Pal,
    ses: &SessionInfo,
    snap: &super::list::HomeStatusSnap<'_>,
    selected: bool,
    show_project: bool,
    labels_w: f32,
    stacked: bool,
    description: Option<&str>,
) -> El {
    let meta = super::row::RowMeta::of(s, ses, snap, stacked && show_project);
    let mut key_buf = [0u8; 96];
    let row_key_cow = super::row::stack_prefixed_key(b"sr-", &ses.id, &mut key_buf);
    let row_key: &str = &row_key_cow;
    let row_ver = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        meta.hash_into(p, ses, show_project, labels_w, stacked, 6.0, &mut h);
        (selected, description).hash(&mut h);
        h.finish()
    };
    rune::memo(row_key, row_ver, || {
        let parts = super::row::Parts::of_meta(s, p, ses, &meta, labels_w, show_project, stacked, 6.0);
        let (id, hover_id) = (ses.id.clone(), ses.id.clone());
        let mut r = row()
            .key(row_key)
            .role("option")
            .label(title_of(ses))
            .focus_selected(selected)
            .w_full()
            .h(if stacked && show_project { 48.0 } else { 40.0 })
            .pl(18.0)
            .pr(24.0)
            .gap(if cfg!(target_arch = "wasm32") { 8.0 } else { 6.0 })
            .center_y()
            .hover_group()
            .hover(if selected { rune::Color::TRANSPARENT } else { p.hover })
            .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                if super::list::on_home_row_hover(s, &hover_id, inside, true, tx) {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            })
            .pointer_buttons([rune::PointerButton::Middle])
            .on_press(move |s: &mut App, tx: &mut Tx| {
                if s.session(&id).is_none()
                    && let Some(ses) = {
                        let hs = s.kernel.slots.get(&crate::home_search::HOME_SEARCH);
                        hs.search.exact().filter(|x| x.id == id).or_else(|| hs.remote_search.session(&id)).cloned()
                    }
                {
                    s.sessions.push(ses);
                }
                // In the background the search stays open (`search.ts` `select`).
                if super::opens_in_background(tx) {
                    return s.open_in_background(&id);
                }
                s.open_home_result(&id, tx);
            })
            .child(parts.avatar)
            .child(parts.labels)
            .children(parts.ring);
        if selected {
            r = r.fill(p.hover);
        }
        if let Some(desc) = description {
            r = r.description(desc.to_owned());
        }
        r
    })
}
