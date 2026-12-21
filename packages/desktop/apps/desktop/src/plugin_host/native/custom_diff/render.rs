//! Renders a custom diff document inside `ui.diffView`.

use rune::{El, Tx, col};
use rune_kit::diff::DiffMode;
use rune_psychoscript::NodeArgs;

use super::super::p;
use super::super::super::cx::{self, Dep};
use super::{AppliedProps, CUSTOM_DIFFS, flush_pending_impl};
use crate::App;
use crate::code_view::{DiffViewer, ExpandMode};

pub fn view(app: &App, a: &mut NodeArgs, id: u64, plugin: Option<&str>) -> Result<El, String> {
    let Some(plugin) = plugin else {
        return Err("ui.diffView: custom diff requires an owning plugin render context".into());
    };
    cx::read(Dep::CustomDiff(id));
    let pal = p(a);
    let args = crate::files::split::CustomDiffViewArgs {
        id,
        plugin: plugin.to_owned(),
        mode: a.string("mode").map(|m| if m == "unified" { DiffMode::Unified } else { DiffMode::Split }),
        expand: a.get("expand").is_some().then(|| if a.flag("expand") { ExpandMode::Expand } else { ExpandMode::Collapse }),
        file: a.string("file").map(str::to_owned),
    };
    if crate::files::split::is_failed_custom_diff(app, plugin, id) {
        return Ok(crate::files::split::render_custom_diff_failed(&pal, id));
    }
    if let Some(m) = crate::files::split::ready_module(app) {
        return (m.custom_diff_view)(app, &pal, args);
    }
    if !crate::files::split::is_failed(app) && !crate::files::split::has_pending_custom_diff(app, plugin, id) {
        return Err("ui.diffView: custom diff handle is closed or belongs to another plugin".into());
    }
    crate::files::split::request_load_from_render(app, false);
    let key = format!("custom-diff-split-{id}");
    Ok(crate::files::split::render_lazy(app, &pal, &key, "Diff", false, |_| rune::el()))
}

pub(crate) fn render_impl(app: &App, pal: &crate::palette::Pal, args: crate::files::split::CustomDiffViewArgs) -> Result<El, String> {
    let crate::files::split::CustomDiffViewArgs { id, plugin, mode: mode_prop, expand: expand_prop, file: file_prop } = args;
    let wanted: AppliedProps = (mode_prop, expand_prop, file_prop.clone());
    let store = app.kernel.slots.get(&CUSTOM_DIFFS);
    let owned_in_entries = store.entries.get(&id).filter(|e| e.plugin == plugin);
    let in_pending = owned_in_entries.is_none() && store.pending.borrow().iter().any(|e| e.id == id && e.plugin == plugin);
    if owned_in_entries.is_none() && !in_pending {
        return Err("ui.diffView: custom diff handle is closed or belongs to another plugin".into());
    }
    let needs_sync = in_pending || owned_in_entries.is_some_and(|e| e.applied_props.as_ref() != Some(&wanted));
    if needs_sync {
        let owner = plugin.clone();
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            flush_pending_impl(s);
            let should_sync = s
                .kernel
                .slots
                .untracked(&CUSTOM_DIFFS)
                .entries
                .get(&id)
                .is_some_and(|e| e.plugin == owner && e.applied_props.as_ref() != Some(&wanted));
            if should_sync && let Some(e) = s.kernel.slots.get_mut(&CUSTOM_DIFFS).entries.get_mut(&id) {
                let mut mutated = false;
                if let Some(mode) = mode_prop && e.diffs.mode() != mode { e.diffs.set_mode(mode); mutated = true; }
                if let Some(expand) = expand_prop && e.diffs.expand_mode() != expand { e.diffs.set_expand_mode(expand); mutated = true; }
                if let Some(path) = file_prop.as_deref() && let Some(idx) = e.diffs.file_index(path) {
                    if e.diffs.only() != Some(idx) { e.diffs.show_only(Some(idx)); mutated = true; }
                    if e.active_path.as_deref() != Some(path) { e.active_path = Some(path.to_owned()); mutated = true; }
                } else if file_prop.is_none() && e.applied_props.as_ref().is_some_and(|(_, _, prev)| prev.is_some()) {
                    e.diffs.show_only(None);
                    mutated = true;
                }
                e.applied_props = Some(wanted);
                if mutated { e.stamp += 1; }
            }
        }));
    }
    let (owner_r, owner_w) = (plugin.clone(), plugin);
    let viewer = DiffViewer::new(
        format!("custom-diff-{id}"),
        move |s: &App| {
            let st = s.kernel.slots.get(&CUSTOM_DIFFS);
            st.entries.get(&id).filter(|e| e.plugin == owner_r).map_or(&st.empty, |e| &e.diffs)
        },
        move |s: &mut App| {
            let st = s.kernel.slots.get_mut(&CUSTOM_DIFFS);
            match st.entries.get_mut(&id).filter(|e| e.plugin == owner_w) {
                Some(e) => &mut e.diffs,
                None => &mut st.empty,
            }
        },
    )
    .build(app, pal);
    Ok(col().w_full().grow(1.0).min_h(0.0).child(viewer))
}