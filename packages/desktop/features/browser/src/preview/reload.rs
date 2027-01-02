//! Reload planning for isolated `oc-preview://` tabs.

use browser_pane::PreviewSpec;
use browser_pane::policy::preview::{
    encode_rel_path, is_artifact_scheme, is_hidden_or_secret_name, is_hidden_or_secret_path,
    is_preview_scheme,
    is_workspace_scheme, local_display_url, parse_prefixed_path, preview_allowed,
    relative_to_root, root_is_windows,
};
use browser_pane::protocol::RemoteScope;
use opencode_servers::ServerKey;

use super::super::host::BrowserSurfaceHost;
use super::{PreviewTarget, resolve_preview_target_for};

/// Reload plan produced by [`plan_preview_reload`] for an isolated preview tab.
pub enum PreviewReload {
    InPlace,
    Refuse,
    Reopen { display_url: String, spec: PreviewSpec },
}

enum WorkspaceRetarget {
    SameDoc,
    SameFolder(String),
    DeeperSubpage,
    Outside,
}

/// Decides whether reloading tab `id` should run in place, refuse an agent- or plugin-driven
/// reload of a hidden-entry preview, or reopen with a fresh grant matching the current page.
pub fn plan_preview_reload(
    app: &dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: Option<&str>,
    id: u64,
    agent_driven: bool,
) -> PreviewReload {
    let Some(t) = app.browser().host.tab(id) else {
        return PreviewReload::InPlace;
    };
    let Some(stored) = t.preview_spec.as_ref() else {
        return PreviewReload::InPlace;
    };
    let effective_agent = agent_driven || t.prompts.agent_driven;
    if effective_agent && preview_spec_is_hidden_path(stored) {
        return PreviewReload::Refuse;
    }
    let stored_hidden = preview_spec_needs_entry(stored);
    let hibernated = t.residency().is_hibernated();
    let has_engine = t.has_engine_tab();
    let live_confirmed = !hibernated && has_engine && t.engine_confirmed();
    let degraded = hibernated
        || !has_engine
        || t.load_error.is_some()
        || t.refusal.as_deref() == Some("browser.preview.restricted");
    let trimmed = t.url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        // PreviewGrant::take_entry() is one-shot, so hidden entries must reopen eagerly.
        return reopen_stored_if(stored, stored_hidden || degraded);
    }
    if !matches_preview_scheme(stored, trimmed) {
        // Waking a hibernated preview always opens `stored`, so reconcile any differing-scheme URL.
        return if is_preview_scheme(trimmed) || hibernated {
            reopen_stored_if(stored, stored_hidden || degraded)
        } else {
            PreviewReload::InPlace
        };
    }
    let lookup_url = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let target = match stored {
        // Single-file outside reports stay pinned to their stored document.
        PreviewSpec::Remote { scope, .. } if *scope != RemoteScope::Workspace => None,
        _ => Some(resolve_preview_target_for(app, owner, sid, None, lookup_url, effective_agent)),
    };
    if effective_agent && (target_is_hidden(target.as_ref()) || url_is_hidden_under_spec(stored, trimmed)) {
        return PreviewReload::Refuse;
    }
    match (stored, target.as_ref()) {
        (
            PreviewSpec::Local { root, document },
            Some(PreviewTarget::Preview { spec: PreviewSpec::Local { root: r_root, document: r_doc }, .. }),
        ) if same_preview_root(root, r_root) => {
            match retarget_workspace_doc(root, document, r_doc) {
                WorkspaceRetarget::SameDoc | WorkspaceRetarget::Outside => {
                    // PreviewGrant::take_entry() is one-shot, so hidden entries must reopen eagerly.
                    reopen_stored_if(stored, stored_hidden || degraded)
                }
                WorkspaceRetarget::SameFolder(doc) if degraded => {
                    reopen_spec(PreviewSpec::Local { root: root.clone(), document: doc })
                }
                WorkspaceRetarget::SameFolder(_) => PreviewReload::InPlace,
                WorkspaceRetarget::DeeperSubpage => {
                    // PreviewSpec scopes `preview_allowed` to `dirname(document)`; reopening a deeper
                    // path would narrow that folder and break `../` relative assets.
                    reopen_stored_if(stored, !live_confirmed)
                }
            }
        }
        (
            PreviewSpec::Remote { root, session_prefix, document, scope: RemoteScope::Workspace },
            Some(PreviewTarget::Preview {
                spec: PreviewSpec::Remote { root: r_root, session_prefix: r_prefix, document: r_doc, .. },
                ..
            }),
        ) if same_preview_root(root, r_root) && r_prefix.eq_ignore_ascii_case(session_prefix) => {
            match retarget_workspace_doc(root, document, r_doc) {
                WorkspaceRetarget::SameDoc | WorkspaceRetarget::Outside => {
                    reopen_stored_if(stored, stored_hidden || degraded)
                }
                WorkspaceRetarget::SameFolder(doc) if degraded => reopen_spec(PreviewSpec::Remote {
                    root: root.clone(),
                    session_prefix: session_prefix.clone(),
                    document: doc,
                    scope: RemoteScope::Workspace,
                }),
                WorkspaceRetarget::SameFolder(_) => PreviewReload::InPlace,
                WorkspaceRetarget::DeeperSubpage => reopen_stored_if(stored, !live_confirmed),
            }
        }
        (
            PreviewSpec::Artifact { artifact_id, .. },
            Some(PreviewTarget::Preview { spec: PreviewSpec::Artifact { artifact_id: r_id, path }, .. }),
        ) if r_id == artifact_id => {
            if degraded {
                reopen_spec(PreviewSpec::Artifact { artifact_id: artifact_id.clone(), path: path.clone() })
            } else {
                PreviewReload::InPlace
            }
        }
        (_, Some(PreviewTarget::NotPreview)) if !hibernated => PreviewReload::InPlace,
        _ => reopen_stored_if(stored, stored_hidden || degraded),
    }
}

fn reopen_spec(spec: PreviewSpec) -> PreviewReload {
    PreviewReload::Reopen { display_url: preview_spec_display_url(&spec), spec }
}

fn reopen_stored_if(spec: &PreviewSpec, should_reopen: bool) -> PreviewReload {
    if should_reopen { reopen_spec(spec.clone()) } else { PreviewReload::InPlace }
}

fn preview_spec_needs_entry(spec: &PreviewSpec) -> bool {
    match spec {
        PreviewSpec::Local { document, .. } => is_hidden_or_secret_name(document, cfg!(windows)),
        PreviewSpec::Remote { root, document, .. } => is_hidden_or_secret_name(document, root_is_windows(root)),
        PreviewSpec::Artifact { .. } => false,
    }
}

fn preview_spec_is_hidden_path(spec: &PreviewSpec) -> bool {
    match spec {
        PreviewSpec::Local { document, .. } => is_hidden_or_secret_path(document, cfg!(windows)),
        PreviewSpec::Remote { root, document, .. } => is_hidden_or_secret_path(document, root_is_windows(root)),
        PreviewSpec::Artifact { .. } => false,
    }
}

pub fn preview_spec_display_url(spec: &PreviewSpec) -> String {
    match spec {
        PreviewSpec::Local { root, document } => {
            let doc = document.replace('\\', "/");
            local_display_url(root, doc.trim_start_matches('/'), "")
        }
        PreviewSpec::Remote { session_prefix, document, .. } => {
            let doc = document.replace('\\', "/");
            format!("{}{}", session_prefix.to_ascii_lowercase(), encode_rel_path(doc.trim_start_matches('/')))
        }
        PreviewSpec::Artifact { artifact_id, path } => {
            format!("artifact://{artifact_id}/{}", encode_rel_path(path.trim_start_matches('/')))
        }
    }
}

fn matches_preview_scheme(spec: &PreviewSpec, trimmed_url: &str) -> bool {
    match spec {
        PreviewSpec::Local { .. } => browser_pane::policy::is_file_scheme(trimmed_url),
        PreviewSpec::Remote { .. } => is_workspace_scheme(trimmed_url),
        PreviewSpec::Artifact { .. } => is_artifact_scheme(trimmed_url),
    }
}

fn target_is_hidden(target: Option<&PreviewTarget>) -> bool {
    matches!(target, Some(PreviewTarget::Preview { spec, .. }) if preview_spec_is_hidden_path(spec))
}

fn url_is_hidden_under_spec(spec: &PreviewSpec, trimmed_url: &str) -> bool {
    match spec {
        PreviewSpec::Local { root, .. } => browser_pane::policy::local_file_path(trimmed_url)
            .and_then(|target| relative_to_root(&target, root))
            .is_some_and(|rel| is_hidden_or_secret_path(&rel, cfg!(windows))),
        PreviewSpec::Remote { root, session_prefix, .. } => {
            let prefix = session_prefix.to_ascii_lowercase();
            let is_win = root_is_windows(root);
            parse_prefixed_path(trimmed_url, &prefix, is_win)
                .is_some_and(|rel| is_hidden_or_secret_path(&rel, is_win))
        }
        PreviewSpec::Artifact { .. } => false,
    }
}

fn retarget_workspace_doc(
    root: &str,
    stored_doc: &str,
    current_doc: &str,
) -> WorkspaceRetarget {
    let stored_norm = stored_doc.replace('\\', "/");
    let stored_rel = stored_norm.trim_start_matches('/');
    let cur_norm = current_doc.replace('\\', "/");
    let cur_rel = cur_norm.trim_start_matches('/');
    if cur_rel == stored_rel {
        return WorkspaceRetarget::SameDoc;
    }
    if !preview_allowed(root, stored_rel, cur_rel, false) {
        return WorkspaceRetarget::Outside;
    }
    if doc_parent(cur_rel) == doc_parent(stored_rel) {
        WorkspaceRetarget::SameFolder(cur_rel.to_owned())
    } else {
        WorkspaceRetarget::DeeperSubpage
    }
}

fn doc_parent(doc: &str) -> &str {
    doc.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Whether `next` can navigate in place inside an already-open preview tab anchored at `stored`
/// without widening its grant scope or consuming a hidden-entry token.
pub fn can_navigate_preview_in_place(stored: &PreviewSpec, next: &PreviewSpec) -> bool {
    match (stored, next) {
        (
            PreviewSpec::Local { root, document },
            PreviewSpec::Local { root: next_root, document: next_doc },
        ) if same_preview_root(root, next_root) => {
            let stored_norm = document.replace('\\', "/");
            let next_norm = next_doc.replace('\\', "/");
            let next_rel = next_norm.trim_start_matches('/');
            browser_pane::policy::preview::preview_path_valid(next_rel, cfg!(windows))
                && preview_allowed(root, stored_norm.trim_start_matches('/'), next_rel, false)
        }
        (
            PreviewSpec::Remote { root, session_prefix, document, scope: RemoteScope::Workspace },
            PreviewSpec::Remote { root: next_root, session_prefix: next_prefix, document: next_doc, scope: RemoteScope::Workspace },
        ) if same_preview_root(root, next_root) && session_prefix.eq_ignore_ascii_case(next_prefix) => {
            let stored_norm = document.replace('\\', "/");
            let next_norm = next_doc.replace('\\', "/");
            let next_rel = next_norm.trim_start_matches('/');
            browser_pane::policy::preview::preview_path_valid(next_rel, root_is_windows(root))
                && preview_allowed(root, stored_norm.trim_start_matches('/'), next_rel, false)
        }
        (
            PreviewSpec::Artifact { artifact_id, .. },
            PreviewSpec::Artifact { artifact_id: next_id, path },
        ) if artifact_id == next_id => {
            let clean = path.trim_start_matches('/');
            clean.is_empty() || browser_pane::policy::preview::preview_path_valid(clean, true)
        }
        _ => false,
    }
}

fn same_preview_root(a: &str, b: &str) -> bool {
    let na = a.replace('\\', "/");
    let nb = b.replace('\\', "/");
    let ta = na.trim_end_matches('/');
    let tb = nb.trim_end_matches('/');
    if root_is_windows(a) { ta.eq_ignore_ascii_case(tb) } else { ta == tb }
}
