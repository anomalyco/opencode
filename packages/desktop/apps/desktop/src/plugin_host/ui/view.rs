//! Settings › Plugins: each plugin with its source, capabilities, Reload and switch,
//! inline error details (auto-collapsed past 3 lines), and the settings rows each running
//! plugin registered under its name.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::{Pal, kit, over};
use opencode_ui::style::INSTANT;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Direction, El, Span, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Badge, BadgeVariant, ButtonVariant, ControlSize, IconButton, IconButtonVariant};
use rune_theme_opencode::icons as ic;

use crate::App;
use crate::plugin_host::icons::intern;
use crate::plugin_host::{Life, Plugin, Tier, dormant, reload_plugin, toggle};

const STABLE: bool = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
    Some(channel) => matches!(channel.as_bytes(), b"stable"),
    None => false,
};

const VERSION_STYLE: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0).features("\"tnum\"");
const BODY_STYLE: TextStyle = TextStyle::new(13.0, 440.0).lh(18.0).tracking(-0.04);
const META_STYLE: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const META_PATH: TextStyle = TextStyle::new(11.5, 440.0).mono().lh(16.0);
const ERR_CODE: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(17.0);
const AUTO_OPEN_ERROR_LINES: usize = 3;
const SCROLL_ERROR_LINES: usize = 8;
const SCROLL_ERROR_BYTES: usize = 480;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorFold {
    Collapsed,
    Expanded,
}

#[derive(Clone, Copy)]
struct ErrorFoldOverride {
    error_hash: u64,
    fold: ErrorFold,
}

/// Per-window user overrides for expanded/collapsed plugin error callouts, keyed by plugin id and
/// tied to the current error text so a new error after reload returns to the default fold state.
#[derive(Default)]
pub(crate) struct ErrorFoldSlot {
    overrides: HashMap<String, ErrorFoldOverride>,
}

pub(crate) static PLUGIN_ERROR_FOLDS: opencode_kernel::Slot<ErrorFoldSlot> = opencode_kernel::Slot::new();

fn error_hash(err: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    err.hash(&mut h);
    h.finish()
}

fn default_error_fold(err: &str) -> ErrorFold {
    if err.lines().count() <= AUTO_OPEN_ERROR_LINES { ErrorFold::Expanded } else { ErrorFold::Collapsed }
}

fn error_fold(s: &App, id: &str, err: &str) -> ErrorFold {
    let hash = error_hash(err);
    if let Some(entry) = s
        .kernel
        .slots
        .try_untracked(&PLUGIN_ERROR_FOLDS)
        .and_then(|slot| slot.overrides.get(id))
        && entry.error_hash == hash
    {
        return entry.fold;
    }
    default_error_fold(err)
}

fn toggle_error_fold(s: &mut App, id: &str, err: &str, tx: &mut Tx) {
    let next = match error_fold(s, id, err) {
        ErrorFold::Collapsed => ErrorFold::Expanded,
        ErrorFold::Expanded => ErrorFold::Collapsed,
    };
    let overrides = &mut s.kernel.slots.get_mut(&PLUGIN_ERROR_FOLDS).overrides;
    if next == default_error_fold(err) {
        overrides.remove(id);
    } else {
        overrides.insert(id.to_owned(), ErrorFoldOverride { error_hash: error_hash(err), fold: next });
    }
    tx.instant();
}

fn show_dev_untracked(app: &App) -> bool {
    !STABLE || (cfg!(feature = "knobs") && rune::Tracked::untracked(&app.diag.knobs).open)
}

fn show_dev(app: &App) -> bool {
    !STABLE || (cfg!(feature = "knobs") && app.diag.knobs.open)
}

fn listed_in_settings(lp: &Plugin, dev: bool) -> bool {
    if dev || lp.tier != Tier::Bundled {
        return true;
    }
    // Keep broken built-ins visible for recovery and previously-disabled built-ins restorable.
    matches!(lp.life, Life::Errored { .. } | Life::Refused(_) | Life::Disabled)
}

/// Scoped plugin surface version for the inline Settings `rune::region_with` boundary.
/// Tracks plugin lifecycle, settings pages/rows/tooltips, server auth actions on `Page::Servers`,
/// and rounded VM memory / console counts / error-fold & copy ticks while `Page::Extensions` is open.
pub(crate) fn settings_surfaces_version(app: &App) -> u64 {
    use crate::settings::pages::Page;

    let plugins = rune::Tracked::untracked(&app.plugins);
    let pages = app.kernel.slots.untracked(&crate::settings::SETTINGS_PAGES);
    let page = &pages.page;
    let on_extensions = matches!(page, Page::Extensions);
    let on_servers = matches!(page, Page::Servers);
    let on_local_server = pages.server.key.is_sidecar();
    let on_active_server = crate::servers::runtime::same_peer_key(&pages.server.key, crate::servers::runtime::active(app));
    let dev = show_dev_untracked(app);
    let mut h = std::hash::DefaultHasher::new();
    (
        crate::plugin_host::epoch(),
        *app.appearance_state.reduced_motion,
        rune::Tracked::version(&app.plugins),
        super::tooltip::slot_version_any(app, &["page:", "page-actions:", "setting:", "server:"]),
        crate::plugin_host::server_sources::version(),
        on_extensions,
        on_local_server,
        on_active_server,
        dev,
    )
        .hash(&mut h);
    if on_extensions {
        (
            crate::plugin_host::console::version(),
            app.kernel.slots.version(&PLUGIN_ERROR_FOLDS),
            crate::copied::stamp_containing(app, "plugin-error-copy-"),
            rune::Tracked::version(&app.home),
            crate::settings::rows_wrap(),
            session_view::style::hover_none(),
            app.can_reveal_outside(),
        )
            .hash(&mut h);
    }
    for pl in &plugins.list {
        let c = pl.half.contribs.borrow();
        let has_settings = !c.settings_pages.is_empty() || !c.settings.is_empty() || !c.menu_items.is_empty();
        drop(c);
        (pl.half.id.as_ref(), pl.life.listed(), pl.running(), pl.life.label(), pl.life.why()).hash(&mut h);
        if on_extensions && dev {
            pl.memory_bytes_split().hash(&mut h);
        }
        if has_settings || on_extensions || on_servers {
            pl.half.surface_version(pl.script()).hash(&mut h);
            for (key, deps) in pl.half.reads.borrow().iter() {
                if key.starts_with("page:")
                    || key.starts_with("page-actions:")
                    || key.starts_with("setting:")
                    || key.starts_with("server:")
                {
                    key.hash(&mut h);
                    for dep in deps {
                        super::surfaces::hash_dep_scoped(app, plugins, dep, &mut h);
                        // Settings › Updates says how far a check someone waits on is.
                        if matches!(dep, crate::plugin_host::cx::Dep::Updater) {
                            crate::updater::progress_revision_untracked(app).hash(&mut h);
                        }
                    }
                }
            }
        }
    }
    if on_servers {
        for c in crate::plugin_host::contributed_servers(app) {
            (
                c.key.as_str(),
                c.rec.state.as_str(),
                crate::plugin_host::servers::authenticating(c.key.as_str()),
                crate::plugin_host::servers::can_authenticate(c.key.as_str()),
            )
                .hash(&mut h);
        }
    }
    h.finish()
}

/// Settings › Plugins (`packages/app/src/runtime/plugin/extension-plugins.tsx`): shown only when
/// Settings is viewing the own local server. On `stable` (outside developer/knobs mode), healthy
/// built-in plugins stay hidden so users cannot disable core features (`Updater`, `Terminal`,
/// `Browser`, `Review`), and raw developer telemetry (`Inspect`, VM KB memory) stays hidden.
pub fn settings_section(s: &App, p: &Pal) -> Option<El> {
    let server = &s.kernel.slots.get(&crate::settings::SETTINGS_PAGES).server.key;
    let is_own = server.is_sidecar();
    let is_active = crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s));
    if !is_own && !is_active {
        return None;
    }
    let plugins = &rune::Tracked::untracked(&s.plugins).list;
    if plugins.is_empty() {
        return None;
    }
    let own_base = crate::servers::runtime::own_server().map(|srv| srv.base.trim_end_matches('/').to_owned());
    let target = server.as_str().trim_end_matches('/');
    let belongs = |lp: &Plugin| match lp.tier {
        Tier::Package => match lp.half.server.as_deref() {
            None => is_own,
            Some(srv) if is_own => own_base.as_deref() == Some(srv.trim_end_matches('/')),
            Some(srv) => srv.trim_end_matches('/') == target,
        },
        _ => true,
    };
    let dev = show_dev(s);
    let visible: Vec<&Plugin> = plugins.iter().filter(|lp| listed_in_settings(lp, dev) && belongs(lp)).collect();
    let own: Vec<El> = (0..plugins.len()).filter(|&i| belongs(&plugins[i])).filter_map(|i| plugin_rows(s, p, i)).collect();
    if visible.is_empty() && own.is_empty() {
        return None;
    }
    let mut root = col().key("plugins-settings").w_full().gap(32.0);
    if !visible.is_empty() {
        let rows: Vec<El> = visible
            .iter()
            .map(|lp| {
                let key = format!("plugin-{}", lp.manifest.id);
                let row = plugin_row(s, p, lp, &key, dev);
                crate::settings::pages::revealed(p, crate::settings::reveal_of_app(s, &key), 20.0, row)
            })
            .collect();
        let list = crate::settings::list(p, "plugins-list", rows);
        root = root.child(crate::settings::section(p, "Plugins", list));
    }
    Some(root.children(own))
}

fn plugin_row(s: &App, p: &Pal, lp: &Plugin, key: &str, dev: bool) -> El {
    let failed = matches!(lp.life, Life::Errored { .. } | Life::Refused(_));
    let mut title_line = row()
        .gaps(7.0, 4.0)
        .center_y()
        .flex_wrap()
        .child(text(lp.manifest.name.clone()).key("title").font(opencode_ui::style::UI_MED).color(p.text))
        .child(text(lp.manifest.version.clone()).font(VERSION_STYLE).color(p.faint));
    if failed {
        let warn = el()
            .size(16.0, 16.0)
            .center()
            .help(lp.life.label().to_owned())
            .child(icon(&ic::WARNING, 15.0).color(p.danger));
        title_line = title_line.child(warn);
    }

    let ctrl = controls(p, lp, key, dev);
    let header_gap = if crate::settings::rows_wrap() { 10.0 } else { 16.0 };
    let header = row()
        .w_full()
        .gap(header_gap)
        .center_y()
        .child(title_line.grow(1.0).shrink().min_w(0.0))
        .child(ctrl);

    let desc = lp
        .manifest
        .description
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| text(d.to_owned()).key("about").font(BODY_STYLE).color(p.muted).wrap());
    let has_desc = desc.is_some();

    let mut meta = metadata_row(s, p, lp, dev);
    if !has_desc {
        meta = meta.key("about");
    }

    let err_box = lp
        .life
        .why()
        .map(|err| err.trim_matches(['\r', '\n']))
        .filter(|err| !err.trim().is_empty())
        .map(|err| error_callout(s, p, &lp.manifest.id, err));

    with_prefixed_key("setting-", key, |k| col().key(k))
        .w_full()
        .py(18.0)
        .gap(7.0)
        .hover_group()
        .child(header)
        .child(
            col()
                .w_full()
                .gap(6.0)
                .children(desc)
                .child(meta)
                .children(err_box),
        )
}

fn metadata_row(s: &App, p: &Pal, lp: &Plugin, dev: bool) -> El {
    let source = match lp.half.provenance.borrow().as_deref().filter(|s| !s.is_empty()) {
        Some(prov) => format!("{} ({prov})", lp.tier.label()),
        None => lp.tier.label().to_owned(),
    };
    let mut items: Vec<El> = vec![text(source).font(META_STYLE).color(p.faint)];
    if dev {
        items.push(rune::el::text_fmt(format_args!("JS {}", lp.manifest.contract)).font(META_STYLE).color(p.faint));
        let mem = lp.memory_bytes();
        if mem > 0 {
            items.push(text(format_memory(mem)).font(META_STYLE).color(p.faint));
        }
    }
    match lp.life {
        Life::AwaitingTrust | Life::Reloading(_) => {
            items.push(text(lp.life.label().to_owned()).font(META_STYLE).color(p.warning));
        }
        Life::Disabled | Life::Loading | Life::Discovered => {
            items.push(text(lp.life.label().to_owned()).font(META_STYLE).color(p.faint));
        }
        Life::Running(_) | Life::Dormant | Life::Errored { .. } | Life::Refused(_) => {}
    }
    if !opencode_plugin_runtime::capabilities::is_privileged_tier(lp.tier) {
        let declared = opencode_plugin_runtime::capabilities::CapabilitySet::declared(&lp.manifest);
        if !declared.is_empty() {
            let k = &kit(p);
            items.push(
                row()
                    .gaps(4.0, 4.0)
                    .center_y()
                    .flex_wrap()
                    .children(declared.iter().map(|cap| Badge::new(cap.as_str()).variant(BadgeVariant::Subtle).mono().build(k))),
            );
        }
    }
    let wrap = crate::settings::rows_wrap();
    let path = (dev || lp.tier != Tier::Bundled).then(|| origin_path(s, p, lp));
    let trailing_path = if wrap {
        path
    } else {
        items.extend(path);
        None
    };

    let mut line = row().w_full().gaps(6.0, 4.0).center_y();
    if wrap {
        line = line.flex_wrap();
    }
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            line = line.child(text("·").font(META_STYLE).color(p.faint));
        }
        line = line.child(item);
    }
    match trailing_path {
        Some(path) => col().w_full().gap(4.0).child(line).child(row().w_full().child(path)),
        None => line,
    }
}

fn origin_path(s: &App, p: &Pal, lp: &Plugin) -> El {
    let local_home = crate::dirs::home();
    let home = if local_home.is_empty() { rune::Tracked::untracked(&s.home).as_str() } else { local_home.as_str() };
    let shown = display_origin(lp, home);
    let can_reveal = cfg!(not(target_arch = "wasm32")) && (lp.tier != Tier::Package || s.can_reveal_outside());
    if let Some(dir) = lp.origin.dir()
        && can_reveal
    {
        let abs = dir.display().to_string();
        let reveal_lbl = reveal_label();
        return with_prefixed_key("plugin-path-", &lp.manifest.id, |k| row().key(k))
            .role("button")
            .label(format!("{reveal_lbl}: {shown}"))
            .help(reveal_lbl)
            .h(18.0)
            .px(4.0)
            .mx(-4.0)
            .center_y()
            .radius(4.0)
            .shrink()
            .min_w(0.0)
            .focus_default(p)
            .hover_group()
            .hover(p.hover)
            .press(p.pressed)
            .on_press(move |app: &mut App, _tx: &mut Tx| {
                crate::open_in::reveal_abs(app, abs.clone());
            })
            .child(
                text(shown)
                    .font(META_PATH)
                    .color(p.faint)
                    .group_color(p.muted)
                    .dir(Direction::Ltr)
                    .truncate_head()
                    .shrink()
                    .min_w(0.0),
            );
    }
    text(shown).font(META_PATH).color(p.faint).dir(Direction::Ltr).truncate_head().shrink().min_w(0.0)
}

fn display_origin(lp: &Plugin, home: &str) -> String {
    match lp.origin.dir() {
        Some(dir) => opencode_kit::path::tilde(&dir.display().to_string(), home),
        None => lp.origin.describe(),
    }
}

fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        opencode_i18n::t!("rune.image.revealFinder")
    } else if cfg!(windows) {
        opencode_i18n::t!("rune.image.revealExplorer")
    } else {
        opencode_i18n::t!("rune.image.revealFolder")
    }
}

fn error_callout(s: &App, p: &Pal, plugin_id: &str, err: &str) -> El {
    let err_bg = over(p.layer1, p.danger, if p.dark { 0.08 } else { 0.05 });
    let err_border = p.danger_border.alpha(if p.forced { 0.80 } else { 0.45 });
    let open = error_fold(s, plugin_id, err) == ErrorFold::Expanded;
    let copy_key = format!("plugin-error-copy-{plugin_id}");
    let is_copied = s.copied(&copy_key);

    let err_for_copy = err.to_owned();
    let copy_key_press = copy_key.clone();
    let copy_lbl = if is_copied {
        opencode_i18n::t!("ui.message.copied")
    } else {
        opencode_i18n::t!("ui.toolErrorCard.copyError")
    };
    let copy_btn = with_prefixed_key("plugin-err-copy-", plugin_id, |k| row().key(k))
        .role("button")
        .label_static(copy_lbl)
        .help(copy_lbl)
        .size(24.0, 24.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            tx.copy(err_for_copy.clone());
            app.mark_copied(copy_key_press.clone(), tx);
        })
        .child(crate::copied::glyph(s, &copy_key, 14.0, if is_copied { p.success } else { p.icon_muted }));

    let fold_lbl = if open {
        opencode_i18n::t!("rune.navigation.section.collapse")
    } else {
        opencode_i18n::t!("rune.navigation.section.expand")
    };
    let fold_icon = if open { &ic::CHEVRON_DOWN } else { &ic::CHEVRON_RIGHT };
    let id_fold = plugin_id.to_owned();
    let err_fold = err.to_owned();
    let fold_btn = with_prefixed_key("plugin-err-fold-", plugin_id, |k| row().key(k))
        .role("button")
        .label_static(fold_lbl)
        .help(fold_lbl)
        .expanded(open)
        .size(24.0, 24.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            toggle_error_fold(app, &id_fold, &err_fold, tx);
        })
        .child(icon(fold_icon, 14.0).color(p.icon_muted).mirror_in_rtl());

    if !open {
        let first_line = err.lines().find(|l| !l.trim().is_empty()).unwrap_or(err).trim();
        let spans = error_spans(p, first_line);
        let id_expand = plugin_id.to_owned();
        let err_expand = err.to_owned();
        let summary = with_prefixed_key("plugin-err-summary-", plugin_id, |k| row().key(k))
            .role("button")
            .label(first_line.to_owned())
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(24.0)
            .center_y()
            .radius(4.0)
            .focus_default(p)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                toggle_error_fold(app, &id_expand, &err_expand, tx);
            })
            .child(
                text(first_line.to_owned())
                    .font(ERR_CODE)
                    .color(p.text)
                    .spans(spans)
                    .dir(Direction::Ltr)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
        return with_prefixed_key("plugin-err-", plugin_id, |k| row().key(k))
            .w_full()
            .mt(4.0)
            .h(32.0)
            .pl(10.0)
            .pr(6.0)
            .gap(2.0)
            .center_y()
            .radius(6.0)
            .fill(err_bg)
            .box_shadow(Pal::ring_in(err_border))
            .child(summary.mr(4.0))
            .child(copy_btn)
            .child(fold_btn);
    }

    let scrollable = err.lines().count() > SCROLL_ERROR_LINES || err.len() > SCROLL_ERROR_BYTES;
    let actions_right = if scrollable { session_view::scroller::GUTTER + 2.0 } else { 6.0 };
    let spans = error_spans(p, err);
    let body = col().w_full().py(10.0).pl(12.0).pr(actions_right + 58.0).child(
        with_prefixed_key("plugin-err-text-", plugin_id, |k| text(err.to_owned()).key(k))
            .w_full()
            .font(ERR_CODE)
            .color(p.text)
            .spans(spans)
            .dir(Direction::Ltr)
            .wrap_anywhere()
            .selectable(true)
            .selection_style(p.field_selection),
    );
    let content = if scrollable {
        let scroll_key = format!("plugin-err-scroll-{plugin_id}");
        session_view::scroller::scroller(scroll_key).build::<App>(
            p,
            col().w_full().max_h(160.0).clip_rounded(6.0),
            body,
        )
    } else {
        body
    };
    let actions = row()
        .pin(None, Some(6.0), Some(actions_right), None)
        .gap(2.0)
        .center_y()
        .child(copy_btn)
        .child(fold_btn);
    with_prefixed_key("plugin-err-", plugin_id, |k| col().key(k))
        .w_full()
        .mt(4.0)
        .radius(6.0)
        .fill(err_bg)
        .box_shadow(Pal::ring_in(err_border))
        .child(content)
        .child(actions)
}

fn error_spans(p: &Pal, err: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut offset = 0usize;
    for (idx, chunk) in err.split_inclusive('\n').enumerate() {
        let line = chunk.strip_suffix('\n').unwrap_or(chunk);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if idx == 0 {
            if let Some(colon) = line.find(':') {
                let prefix = &line[..colon];
                if !prefix.is_empty()
                    && prefix.ends_with("Error")
                    && prefix.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    spans.push(Span::new(offset, offset + colon + 1).color(p.danger));
                }
            }
        } else if line.trim_start().starts_with("at ") && !line.is_empty() {
            spans.push(Span::new(offset, offset + line.len()).color(p.muted));
        }
        offset += chunk.len();
    }
    spans
}

fn format_memory(bytes: usize) -> String {
    let kb = (bytes as f64 / 1024.0).round() as u64;
    if kb >= 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", kb.max(1))
    }
}

fn controls(p: &Pal, lp: &Plugin, row_key_suffix: &str, dev: bool) -> El {
    let id = lp.manifest.id.clone();
    // On stable outside dev mode, built-ins cannot be disabled, but a previously-disabled one keeps
    // its OFF switch so the user can restore it.
    let allow_toggle = dev || lp.tier != Tier::Bundled || matches!(lp.life, Life::Disabled);
    let switchable = allow_toggle
        && matches!(lp.life, Life::Running(_) | Life::Reloading(_) | Life::Disabled | Life::Errored { .. } | Life::AwaitingTrust | Life::Dormant);
    let toggle = switchable.then(|| {
        let id = id.clone();
        // Enabled-but-failed plugins show ON so the switch disables them while Reload retries.
        let on = lp.life.listed() || matches!(lp.life, Life::Errored { .. });
        crate::settings::switch(p, &format!("plugin-switch-{id}"), on).on_press(move |app: &mut App, tx: &mut Tx| toggle(app, &id, tx))
    });
    let hover_none = session_view::style::hover_none();
    let inspect = dev.then(|| {
        let id = id.clone();
        let label = opencode_i18n::t!("rune.plugins.inspect");
        let btn = crate::widgets::button(label, ButtonVariant::GhostMuted)
            .control_size(ControlSize::Regular)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                super::inspector::open(app, id.clone(), tx);
            })
            .build(&kit(p));
        let btn = with_prefixed_key("plugin-inspect-", &lp.manifest.id, |k| btn.key(k));
        if hover_none {
            btn
        } else {
            btn.group_opacity(0.0, 1.0)
                .group_focus_within(format!("setting-{row_key_suffix}"))
                .group_motion(INSTANT, INSTANT)
        }
    });
    let reload = matches!(lp.life, Life::Running(_) | Life::Errored { .. } | Life::Dormant).then(|| {
        let label = opencode_i18n::t!("rune.plugins.reload");
        let btn = IconButton::new(&ic::OUTLINE_ROTATE_CLOCKWISE)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Regular)
            .label(label)
            .help(label)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                tx.instant();
                // A dormant one starts: what Reload gives a running one, its files' current setup.
                if app.plugins.find(&id).is_some_and(|i| matches!(app.plugins.list[i].life, Life::Dormant)) {
                    app.plugins.clear_model_badges(&id, None);
                }
                if dormant::wake(app, &id, dormant::Why::Use) {
                    return;
                }
                if let Some(i) = app.plugins.find(&id) {
                    reload_plugin(app, i);
                }
            })
            .build(&kit(p));
        with_prefixed_key("plugin-reload-", &lp.manifest.id, |k| btn.key(k))
    });
    row()
        .gap(4.0)
        .center_y()
        .children(inspect)
        .children(reload)
        .children(toggle.map(|t| t.ml(2.0)))
}

/// The settings rows plugin `i` registered, under its name.
fn plugin_rows(s: &App, p: &Pal, i: usize) -> Option<El> {
    let lp = &rune::Tracked::untracked(&s.plugins).list[i];
    if !lp.running() {
        if !lp.half.contribs.borrow().settings.is_empty() {
            dormant::want_now(s, &lp.manifest.id);
        }
        return None;
    }
    let rows = super::surfaces::setting_rows(s, p, i);
    if rows.is_empty() {
        return None;
    }
    let card = crate::settings::settings_card(p, &format!("plugin-{}-settings", lp.manifest.id), rows.iter().map(|(k, t, d, c)| (k.clone(), t.as_str(), d.clone(), c.clone())));
    Some(crate::settings::section(p, intern(&lp.manifest.name), card))
}

/// Shows a start-failure toast for plugin `i` unless suppressed on the popped-out Settings window
/// or on an unfocused window while another window is open.
pub(crate) fn notify_start_failed(app: &mut App, i: usize) -> bool {
    if app.window.is_settings() {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if crate::windows::focused_main().is_some_and(|(id, _, _)| id != app.window.id) {
        return false;
    }
    let Some(lp) = app.plugins.list.get(i) else {
        return false;
    };
    let id = lp.manifest.id.clone();
    let trimmed = lp.manifest.name.trim();
    let name = if trimmed.is_empty() { id.clone() } else { trimmed.to_owned() };
    crate::status_toast::plugin_start_failed(app, id, &name);
    true
}

/// Opens Settings › Extensions › Plugins on the server owning `plugin_id` and reveals its row.
pub(crate) fn open_plugin_settings(app: &mut App, plugin_id: &str, tx: &mut Tx) {
    use opencode_kit::servers::ServerKey;
    use crate::settings::pages::{ExtensionsTab, Page};
    use crate::settings::search;

    let own = crate::servers::runtime::own_server();
    let default_server = own
        .as_ref()
        .map_or_else(|| crate::servers::runtime::active(app).clone(), |_| ServerKey::sidecar());
    let server = app
        .plugins
        .find(plugin_id)
        .and_then(|i| {
            let lp = &app.plugins.list[i];
            if lp.tier == Tier::Package { lp.half.server.as_deref() } else { None }
        })
        .map_or(default_server, |srv| {
            let norm = srv.trim_end_matches('/');
            if own.as_ref().is_some_and(|s| s.base.trim_end_matches('/') == norm) {
                ServerKey::sidecar()
            } else {
                ServerKey::new(norm)
            }
        });
    crate::settings::reveal_setting(
        app,
        search::Entry {
            id: format!("plugin:{plugin_id}"),
            title: String::new(),
            description: String::new(),
            keywords: String::new(),
            owner: String::new(),
            where_: String::new(),
            page: Page::Extensions,
            target: Some(format!("plugin-{plugin_id}")),
            subtab: Some(ExtensionsTab::Plugins),
            top: false,
            entity: false,
            project: None,
            icon: Page::Extensions.icon(),
            server: Some(server),
        },
        tx,
    );
}
