//! `ui.diffView`: the preview of one file, or the narrow Changes list.

use std::rc::Rc;

use opencode_plugin_runtime::js::Data;
use rune::{El, Tx, col};
use rune_kit::diff::DiffMode;
use rune_psychoscript::NodeArgs;

use super::super::{handle_field, p};
use super::state::{ServerOrigin, live_review_base_of, session_review};
use super::with_review_mut;
use crate::App;
use crate::code_view::find_bar::{FindBar, find_bar, over};
use crate::code_view::{DiffViewer, ExpandMode};
use crate::plugin_host::cx::{self, Dep};

/// `ui.diffView`: the preview of `file`, else every file one under another; with `list`, the
/// narrow Changes view, its children at its header's start.
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        if let Some(diff_val) = a.data("diff") {
            let cid = diff_val.get("customDiffId");
            if cid != &Data::Nil {
                let id = cid
                    .as_i64()
                    .or_else(|| cid.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0).map(|f| f as i64))
                    .and_then(|n| (n >= 1).then_some(n as u64))
                    .ok_or_else(|| "ui.diffView: invalid custom diff handle".to_owned())?;
                let owner = cx::rendering();
                return super::super::custom_diff::view(app, a, id, owner.as_deref());
            }
        }
        let pal = p(a);
        let sid = handle_field(a, "diff", "sessionId").ok_or("ui.diffView needs a diff from Diff:Open")?;
        let mode = if a.string("mode") == Some("unified") { DiffMode::Unified } else { DiffMode::Split };
        let expand = if a.flag("expand") { ExpandMode::Expand } else { ExpandMode::Collapse };
        let file = a.string("file").map(str::to_owned);
        let list = a.flag("list");
        let title = if list { std::mem::take(&mut a.children).into_iter().next().unwrap_or_else(rune::el) } else { rune::el() };
        if list { cx::read(Dep::NarrowReview(sid.clone())); } else { cx::read(Dep::DiffView(sid.clone())); }
        let is_bundled_review = cx::rendering().as_deref() == Some("review");
        let key = if list { format!("review-narrow-split-{sid}") } else { format!("review-diff-pane-{sid}") };
        let args = crate::files::split::DiffViewArgs { sid, mode, expand, file, list, title, is_bundled_review };
        crate::files::split::request_review_load_from_render(app, false);
        Ok(crate::files::split::render_lazy_review(app, &pal, &key, "Review", false, |m| (m.diff_view)(app, &pal, args)))
    })
    .ok_or_else(|| "ui.diffView draws only in a render".to_owned())?
}

pub(crate) fn view_impl(app: &App, pal: &crate::palette::Pal, args: crate::files::split::DiffViewArgs) -> El {
    let crate::files::split::DiffViewArgs { sid, mode, expand, file, list, title, is_bundled_review } = args;
    let pal = *pal;
    if list {
        let server = app.comment_server_for_session(&sid);
        let notes = crate::line_comments::host::Notes::new(server, &sid, crate::line_comments::Surface::Narrow)
            as Rc<dyn crate::code_view::notes::LineNotes<App>>;
        return crate::review::mobile::view(app, &pal, &sid, title, Some(notes));
    }
        let review = app.kernel.slots.get(&crate::review::REVIEW);
        let sr = review.session_for(&sid, live_review_base_of(&app.source));
        let stale_file = file.as_deref().is_some_and(|path| {
            sr.is_some_and(|sr| sr.diffs.file_index(path).is_some_and(|idx| sr.diffs.only() != Some(idx)))
        });
        if is_bundled_review {
            let sr_stale_mode = sr.is_some_and(|sr| sr.diffs.mode() != sr.effective_diff_mode(mode));
            let sr_stale_expand = sr.is_some_and(|sr| sr.diffs.expand_mode() != expand);
            if mode != review.diff_mode || expand != review.expand_mode || sr_stale_mode || sr_stale_expand || stale_file {
                let id = sid.clone();
                let origin = ServerOrigin::capture(app);
                let known_w = (!app.review_width_flight_active())
                    .then(|| {
                        let panel_w = crate::plugin_host::native::sidebar::current_panel_width(app);
                        crate::plugin_host::native::sidebar::review_diff_pane_width(app, panel_w)
                    })
                    .filter(|&w| w > 0.0);
                app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                    if !origin.matches(s) {
                        return;
                    }
                    tx.instant();
                    if let Some(w) = known_w {
                        let _ = s.seed_review_pane_width(&id, w);
                    }
                    s.set_review_diff_mode(mode);
                    s.set_review_expand_mode(expand);
                    sync_session_diff(s, &id, mode, expand, file.as_deref(), false);
                }));
            }
        } else if !builtin_review_shown(app, &sid)
            && let Some(sr) = sr
        {
            let stale_mode = sr.diffs.mode() != sr.effective_diff_mode(mode);
            let stale_expand = sr.diffs.expand_mode() != expand;
            let clear_only = file.is_none() && sr.diffs.only().is_some();
            if stale_mode || stale_expand || stale_file || clear_only {
                let id = sid.clone();
                let origin = ServerOrigin::capture(app);
                app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                    if !origin.matches(s) || builtin_review_shown(s, &id) {
                        return;
                    }
                    if sync_session_diff(s, &id, mode, expand, file.as_deref(), true) {
                        tx.instant();
                    }
                }));
            }
        }
        let (get, get_mut, counts_sid) = (sid.clone(), sid.clone(), sid.clone());
        let viewer = DiffViewer::new(
            format!("review-diff-{sid}"),
            move |s: &App| {
                let review = s.kernel.slots.get(&crate::review::REVIEW);
                review.session_for(&get, live_review_base_of(&s.source)).map_or(&review.empty_diffs, |r| &r.diffs)
            },
            move |s: &mut App| {
                let live_base = live_review_base_of(&s.source);
                s.kernel.slots.get_mut(&crate::review::REVIEW).diffs_for_mut(&get_mut, live_base)
            },
        )
        .file_counts(move |s: &App, _, file| {
            session_review(s, &counts_sid)
                .and_then(|sr| sr.tree.get(file.path()))
                .and_then(|n| n.data.as_ref())
                .map_or_else(
                    || (file.additions(), file.deletions()),
                    |m| (m.additions as usize, m.deletions as usize),
                )
        })
        .overview(true)
        .on_fetch_text(|s: &mut App, f: usize| s.request_review_file_text(f))
        .notes(crate::line_comments::host::Notes::new(app.comment_server_for_session(&sid), &sid, crate::line_comments::Surface::Review))
        .build(app, &pal);
        let bar = sr.filter(|sr| sr.diffs.find_open()).map(|sr| {
            let d = &sr.diffs;
            let bar = FindBar {
                key: "review-find-bar",
                // Under the sticky file header (--session-title-height), 4 up.
                top: crate::code_view::HEADER_H - 4.0,
                edit: diff_find_input,
                changed: |s, sid, tx| {
                    tx.instant();
                    with_review_mut(s, sid, |sr| { sr.diffs.sync_find_query(); });
                },
                step: |s, sid, forward, tx| {
                    with_review_mut(s, sid, |sr| {
                        sr.diffs.sync_find_query();
                        sr.diffs.step_find(forward, tx);
                    });
                },
                close: |s, sid, tx| {
                    tx.instant();
                    with_review_mut(s, sid, |sr| sr.diffs.set_find_open(false));
                },
                target: sid.clone(),
            };
            find_bar(&pal, &d.find.input, d.find_count(), d.find_index(), app.settings.spellcheck, bar)
        });
        let mut pane = col()
            .key(format!("review-diff-pane-{sid}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(over(viewer, bar));
        if is_bundled_review {
            pane = pane.on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| {
                if s.set_review_pane_width(&sid, r[2]) {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            });
        }
    pane
}

fn builtin_review_shown(app: &App, sid: &str) -> bool {
    !app.narrow() && app.side_tab_visible(crate::review::REVIEW_KEY) && app.active_session_id() == Some(sid)
}

fn sync_session_diff(
    s: &mut App,
    id: &str,
    mode: DiffMode,
    expand: ExpandMode,
    file: Option<&str>,
    clear_when_none: bool,
) -> bool {
    let live_base = live_review_base_of(rune::Tracked::untracked(&s.source));
    let needs = s.kernel.slots.untracked(&crate::review::REVIEW).session_for(id, live_base).is_some_and(|sr| {
        sr.diffs.mode() != sr.effective_diff_mode(mode)
            || sr.diffs.expand_mode() != expand
            || match file {
                Some(path) => sr.diffs.file_index(path).is_some_and(|idx| sr.diffs.only() != Some(idx)),
                None => clear_when_none && sr.diffs.only().is_some(),
            }
    });
    if !needs {
        return false;
    }
    let mut fetch_texts = false;
    with_review_mut(s, id, |sr| {
        let mut bump = false;
        let effective = sr.effective_diff_mode(mode);
        if sr.diffs.mode() != effective {
            sr.diffs.set_mode(effective);
            bump = true;
        }
        if sr.diffs.expand_mode() != expand {
            sr.diffs.set_expand_mode(expand);
            bump = true;
            fetch_texts |= expand == ExpandMode::Expand;
        }
        match file {
            Some(path) if sr.diffs.file_index(path).is_some_and(|idx| sr.diffs.only() != Some(idx)) => {
                sr.show(path);
                fetch_texts = true;
            }
            None if clear_when_none && sr.diffs.only().is_some() => {
                sr.show_all();
                bump = true;
                fetch_texts |= expand == ExpandMode::Expand;
            }
            _ => {}
        }
        if bump {
            sr.stamp += 1;
        }
    });
    if fetch_texts {
        crate::review::request_missing_file_texts(s, id);
    }
    true
}

/// Session `sid`'s diff find field.
fn diff_find_input<'a>(s: &'a mut App, sid: &str) -> &'a mut rune::TextEdit {
    let live_base = live_review_base_of(&s.source);
    &mut s.kernel.slots.get_mut(&crate::review::REVIEW).diffs_for_mut(sid, live_base).find.input
}
