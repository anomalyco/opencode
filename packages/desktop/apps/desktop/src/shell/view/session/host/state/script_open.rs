//! Open script-file disclosure lookup outlined from [`super`].

use std::collections::HashMap;

use opencode_kit::model::Transcript;

use crate::App;

const LINEAR_PATH_LIMIT: usize = 16;

fn script_change_in_transcript(t: &Transcript, change: &str) -> bool {
    t.messages.iter().any(|m| {
        let a: &opencode_kit::model::Assistant = match m {
            opencode_kit::model::Message::Assistant(a) => a,
            opencode_kit::model::Message::Note { step, .. } => step,
            _ => return false,
        };
        let Some(rest) = change.strip_prefix(a.id.as_str()).and_then(|r| r.strip_prefix('-')) else {
            return false;
        };
        a.parts.iter().any(|p| {
            matches!(
                p,
                opencode_kit::model::Part::Tool(tp)
                    if rest.strip_prefix(&*tp.id).is_some_and(|tail| tail.starts_with("-file-"))
            )
        })
    })
}

/// True when any currently open script file disclosure in `session` still references `key`.
pub(super) fn has_open_script_disclosure(
    app: &App,
    session: &str,
    dir: Option<&str>,
    key: &str,
) -> bool {
    let Some(t) = rune::Tracked::untracked(&app.transcripts).get(session) else {
        return false;
    };
    let expanded = rune::Tracked::untracked(&app.timeline_fx.expanded);
    if expanded.iter().any(|k| {
        let Some((change, shown)) = k.strip_prefix("tool:").and_then(|r| r.split_once("/file:")) else {
            return false;
        };
        change.contains("-file-")
            && super::script_doc_path(shown, dir).as_deref() == Some(key)
            && script_change_in_transcript(t, change)
    }) {
        return true;
    }
    if !rune::Tracked::untracked(&app.settings)
        .timeline_detail
        .expanded(session_view::detail::Category::Edit)
    {
        return false;
    }
    let mut run_discs: Vec<(&str, String, bool)> = Vec::new();
    let mut run_index: Option<HashMap<&str, usize>> = None;
    let flush = |run: &mut Vec<(&str, String, bool)>, index: &mut Option<HashMap<&str, usize>>| {
        if let Some(map) = index.as_mut() {
            map.clear();
        }
        run.drain(..).any(|(_, disc, has_lazy)| {
            has_lazy && expanded.get(&disc).is_none_or(session_view::disclosure::Disclosure::is_open)
        })
    };
    for m in &t.messages {
        let a: &opencode_kit::model::Assistant = match m {
            opencode_kit::model::Message::Assistant(a) => a,
            opencode_kit::model::Message::Note { step, .. } => step,
            _ => {
                if flush(&mut run_discs, &mut run_index) {
                    return true;
                }
                continue;
            }
        };
        for p in &a.parts {
            let opencode_kit::model::Part::Tool(tp) = p else {
                if flush(&mut run_discs, &mut run_index) {
                    return true;
                }
                continue;
            };
            let mut had_change = false;
            for (raw_index, file) in session_view::activity::rules::script_change_summaries(
                tp.name.as_str(),
                &tp.status,
                tp.payload.summary(),
            ) {
                had_change = true;
                let expandable = file.is_card()
                    || file.status != Some(opencode_kit::model::FileChangeStatus::Deleted);
                if expandable && super::script_doc_path(&file.file, dir).as_deref() == Some(key) {
                    let path: &str = &file.file;
                    let is_lazy = !file.is_card();
                    let existing = match &run_index {
                        Some(map) => map.get(path).copied(),
                        None => run_discs.iter().position(|entry| entry.0 == path),
                    };
                    match existing {
                        Some(idx) => run_discs[idx].2 |= is_lazy,
                        None => {
                            let shown = session_view::tools::relative(path, dir);
                            let disc = session_view::tools::sub_key(
                                &session_view::tools::script::change_id(&a.id, &tp.id, raw_index),
                                format!("file:{shown}"),
                            );
                            let idx = run_discs.len();
                            run_discs.push((path, disc, is_lazy));
                            if let Some(map) = run_index.as_mut() {
                                map.entry(path).or_insert(idx);
                            } else if run_discs.len() > LINEAR_PATH_LIMIT {
                                let mut map = HashMap::with_capacity(run_discs.len());
                                for (i, entry) in run_discs.iter().enumerate() {
                                    map.entry(entry.0).or_insert(i);
                                }
                                run_index = Some(map);
                            }
                        }
                    }
                }
            }
            if (!had_change || tp.payload.summary().has_clean_output())
                && flush(&mut run_discs, &mut run_index)
            {
                return true;
            }
        }
    }
    flush(&mut run_discs, &mut run_index)
}
