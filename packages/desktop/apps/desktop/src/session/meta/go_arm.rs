//! Desktop Go onboarding A/B install bucketing (`packages/app/src/onboarding/arm.ts`,
//! `anomalyco/opencode#70459`, `#70468`).
//!
//! Desktop installs mint one persistent anonymous install id in `opencode.global.dat` under
//! `install.id` (`{ "id": "<uuid>" }`) once `go_onboarding` is enabled and cache it process-wide
//! so multiple windows never split one install across arms. Web (`wasm32`) is never bucketed,
//! never mints an install id, and never reports an arm.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;

use crate::App;
use crate::connect::go_onboarding::GoArm;
#[cfg(not(target_arch = "wasm32"))]
use crate::connect::go_onboarding::{GO_INSTALL_ID_KEY, go_onboarding_arm_for, go_onboarding_enabled};

#[cfg(not(target_arch = "wasm32"))]
const GLOBAL: &str = "opencode.global.dat";

/// Process-wide install id cache: one id for the app so sibling windows never mint two ids and
/// split one install across both arms (`shared` in `packages/app/src/onboarding/arm.ts`).
#[cfg(not(target_arch = "wasm32"))]
static INSTALL_ID: Mutex<Option<String>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
fn install_id(s: &App) -> String {
    let mut guard = INSTALL_ID.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(id) = guard.as_ref() {
        return id.clone();
    }
    if let Some(id) = crate::storage::json(GLOBAL, GO_INSTALL_ID_KEY)
        .and_then(|v| v["id"].as_str().map(str::to_owned))
        .filter(|id| !id.is_empty())
    {
        *guard = Some(id.clone());
        return id;
    }
    let id = opencode_kit::client::browser_rpc::uuid_v4();
    if s.persists() {
        crate::storage::set_json(GLOBAL, GO_INSTALL_ID_KEY, &serde_json::json!({ "id": id }));
    }
    *guard = Some(id.clone());
    id
}

/// This install's Go onboarding arm at `dir` (or default location when `None`), or `None` while
/// `go_onboarding` is off or on Web (`useGoOnboardingArm`, `packages/app/src/onboarding/arm.ts`).
/// Defined for both arms on Desktop so device sign-in reports control installs to Console too.
pub(crate) fn arm_for_dir(s: &App, dir: Option<&str>) -> Option<GoArm> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, dir);
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !super::flags::flag_for_dir(s, dir, "go_onboarding") {
            return None;
        }
        let id = install_id(s);
        go_onboarding_arm_for(true, true, Some(&id))
    }
}

/// Whether the new Go onboarding surfaces show at `dir`: Desktop, `go_onboarding` flag on, the
/// remote `desktop_go_onboarding_kill` switch off, and this install in the treatment arm
/// (`useGoOnboardingEnabled`, `packages/app/src/onboarding/arm.ts`, `anomalyco/opencode#70468`).
/// The remote kill switch forces the control arm's UI while `arm_for_dir` stays unchanged.
pub(crate) fn enabled_for_dir(s: &App, dir: Option<&str>) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, dir);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !super::flags::flag_for_dir(s, dir, "go_onboarding") {
            return false;
        }
        let killed = super::flags::flag_for_dir(s, dir, "desktop_go_onboarding_kill");
        let id = install_id(s);
        go_onboarding_enabled(true, true, killed, Some(&id))
    }
}

/// Seeds the install id to a deterministic value that buckets to `arm`, mirroring `seedInstallID`
/// in `packages/app/src/lab/dialog-runtime.tsx` for preview scenes.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn set_fixture_arm(arm: GoArm) {
    let id = crate::connect::go_onboarding::fixture_install_id(arm);
    crate::storage::set_json(GLOBAL, GO_INSTALL_ID_KEY, &serde_json::json!({ "id": id }));
    *INSTALL_ID.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
}
