//! Go onboarding A/B experiment bucketing and form answer helpers
//! (`packages/app/src/onboarding/arm.ts`, `anomalyco/opencode#70459`, `#70468`).

use opencode_kit::integration::Field;
use serde_json::{Map, Value};

/// The A/B key mixed into the install id, so one install can sit in different arms in different
/// experiments.
pub const GO_ONBOARDING_EXPERIMENT: &str = "desktop-go-onboarding";

/// Where the app keeps its anonymous install id (`opencode.global.dat`). Scenes seed it to pin an
/// arm before mount.
pub const GO_INSTALL_ID_KEY: &str = "install.id";

/// The experiment's field on the OpenCode device-sign-in form. Console records it as
/// `desktop_go_arm`.
const ARM_FIELD: &str = "arm";

/// The rollout arm the app assigns on Desktop when `go_onboarding` is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoArm {
    On,
    Off,
}

impl GoArm {
    /// Wire representation sent to Console on device sign-in and checkout URLs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

/// Which arm this install is in, by a stable 50/50 split of the install id. Pure so a bucket can
/// be checked from an id alone; Desktop reads it through `session::meta::go_arm`.
pub fn go_onboarding_arm(install_id: &str) -> GoArm {
    let mut hash: u32 = 0x811c_9dc5;
    for unit in install_id
        .encode_utf16()
        .chain(":".encode_utf16())
        .chain(GO_ONBOARDING_EXPERIMENT.encode_utf16())
    {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    // An avalanche step, so the bit that picks the arm doesn't follow the low bits of the input.
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x21f0_aaad);
    hash ^= hash >> 15;

    if (hash & 1) == 0 { GoArm::On } else { GoArm::Off }
}

/// The arm for this install, or `None` while `go_onboarding` is off, the app isn't Desktop, or
/// the id hasn't loaded. The experiment covers Desktop installs only: web keeps today's UI and is
/// never bucketed or reported.
pub fn go_onboarding_arm_for(desktop: bool, flag: bool, install_id: Option<&str>) -> Option<GoArm> {
    if !desktop || !flag {
        return None;
    }
    install_id.filter(|id| !id.is_empty()).map(go_onboarding_arm)
}

/// Whether the new Go onboarding surfaces appear: Desktop, `go_onboarding` is on, the remote
/// `desktop_go_onboarding_kill` switch is off, and this install is in the treatment arm.
pub fn go_onboarding_enabled(desktop: bool, flag: bool, killed: bool, install_id: Option<&str>) -> bool {
    !killed && go_onboarding_arm_for(desktop, flag, install_id) == Some(GoArm::On)
}

/// Whether `form` declares the hidden Go onboarding experiment `arm` field.
pub fn has_arm_field(form: &[Field]) -> bool {
    form.iter().any(|field| field.key == ARM_FIELD)
}

/// The arm as a form answer for a method that declares it. A server from before the experiment
/// has no such field, so it never receives one it would reject.
pub fn go_arm_answer(arm: Option<GoArm>, form: &[Field]) -> Option<Map<String, Value>> {
    let arm = arm?;
    if !has_arm_field(form) {
        return None;
    }
    let mut map = Map::new();
    map.insert(ARM_FIELD.to_owned(), Value::String(arm.as_str().to_owned()));
    Some(map)
}

/// Deterministic synthetic install id that buckets to `arm` (mirrors `seedInstallID` in
/// `packages/app/src/lab/dialog-runtime.tsx` for preview scenes).
pub fn fixture_install_id(arm: GoArm) -> String {
    (0..1_000)
        .map(|index| format!("lab-install-{index}"))
        .find(|candidate| go_onboarding_arm(candidate) == arm)
        .unwrap_or_else(|| match arm {
            GoArm::On => "lab-install-0".to_owned(),
            GoArm::Off => "lab-install-2".to_owned(),
        })
}
