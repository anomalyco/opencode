//! Native headless first-screen plugin-boot gating and loaded-transcript code-block planning.
//!
//! Non-realtime headless runs drop `on_ready` (so `plugin_host::first_frame` never runs). Restrict
//! synchronous built-in startup to `first_screen::plan` only for static native captures, and also
//! include `CodeBlock` built-ins referenced by already-loaded non-cold session transcripts (such as
//! `--scene genui` and `--live --snap`, which populate `app.transcripts` rather than
//! `app.launch.cold_transcripts`).

#![forbid(unsafe_code)]

use opencode_feature_plugin_boot::host::FirstScreenPlan;
use opencode_plugin_runtime::sources::Found;
use rune::Tracked;

use crate::App;
use crate::plugin_host::runtime::{dormant, first_screen, sources};

/// Whether a non-realtime native headless launch may use `first_screen::plan` instead of booting
/// every built-in synchronously before frame 0.
///
/// Keeps writable (`--harness-writes`), profiled (`--profile-plugins`), local override
/// (`--plugin-dir`), scripted (`--script`), inspect-socket, story-stage, playback-queued, and
/// open overlay/suggestion launches eager so unrecorded built-ins (such as `browser`, or all
/// built-ins under `disk_builtins` / non-English locales) never stall mid-script input frames or
/// stay hidden on frame 0.
pub(super) fn can_plan(app: &App) -> bool {
    !(crate::harness_writes()
        || crate::flag("--profile-plugins")
        || crate::flag("--plugin-dir")
        || has_interactive_arg_or_env()
        || Tracked::untracked(&app.fixture_run.stage).is_some()
        || !Tracked::untracked(&app.fixture_run.playback).is_empty()
        || Tracked::untracked(&app.plugins).overlay.is_open()
        || app
            .kernel
            .slots
            .try_untracked(&crate::suggestions::SUGGEST)
            .is_some_and(|s| s.state.is_open()))
}

fn has_interactive_arg_or_env() -> bool {
    if std::env::var_os("RUNE_INSPECT_SOCKET").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    std::env::args_os().skip(1).any(|arg| {
        arg.to_str().is_some_and(|flag| {
            matches!(flag, "--script" | "--inspect-socket")
                || flag.starts_with("--script=")
                || flag.starts_with("--inspect-socket=")
        })
    })
}

/// Adds bundled `CodeBlock` built-ins whose languages appear in an already-loaded, non-cold active
/// session transcript so single-frame captures render plugin code blocks on frame 0 without
/// waiting for `Wait::Next`.
pub(super) fn extend_loaded_code_blocks(
    app: &App,
    builtins: &[Found],
    mut plan: FirstScreenPlan,
) -> FirstScreenPlan {
    if app.settings_open() {
        return plan;
    }
    let crate::Route::Session { id: session, .. } = Tracked::untracked(&app.route) else {
        return plan;
    };
    if Tracked::untracked(&app.launch)
        .cold_transcripts
        .contains_key(session.as_str())
    {
        return plan;
    }
    let Some(transcript) = Tracked::untracked(&app.transcripts).get(session.as_str()) else {
        return plan;
    };
    let messages = transcript.messages.as_slice();
    let plugins = Tracked::untracked(&app.plugins);
    for id in sources::builtin_ids() {
        if plan.full.contains(&id) || !sources::contributions(id).contains(&"CodeBlock") {
            continue;
        }
        let needed = match sources::code_languages(id) {
            Some(langs) => first_screen::messages_have_code_block(
                messages,
                langs,
                first_screen::CODE_BLOCK_SCAN_BUDGET_BYTES,
            ),
            None => builtins.iter().find(|f| f.manifest.id == id).is_none_or(|found| {
                sources::files_hash(id, &found.origin, found.tier)
                    .and_then(|hash| plugins.dormant.kept(id, &hash))
                    .and_then(dormant::code_block_languages)
                    .is_none_or(|langs| {
                        first_screen::messages_have_code_block(
                            messages,
                            &langs,
                            first_screen::CODE_BLOCK_SCAN_BUDGET_BYTES,
                        )
                    })
            }),
        };
        if needed {
            plan.full.push(id);
            plan.app_only.retain(|(app_id, _)| *app_id != id);
        }
    }
    plan
}
