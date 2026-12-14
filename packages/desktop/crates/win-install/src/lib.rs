//! OpenCode (Rune)'s per-user Windows install, shared by the setup (`apps/installer`) and the
//! app (`--uninstall`, `--apply-update`), layered cleanly over `rune_update::win_install`.

#![deny(unsafe_code)]

mod product;
#[cfg(feature = "resources")]
pub mod resources;
#[cfg(all(feature = "runtime", target_os = "windows"))]
mod win;

#[cfg(feature = "runtime")]
pub use product::Product;
pub use product::{
    DEV_ID, DLL, EXE, HOMEPAGE, LOCAL_ID, OPENCODE_SCHEME, PUBLISHER, STABLE_ID, default_name,
    side_by_side,
};
#[cfg(all(feature = "runtime", target_os = "windows"))]
pub use win::{
    Identity, InstallLocation, LEGACY_READY_GRACE, RECEIPT, ReadyOwner, ReadySweepContext,
    StageReceipt, bundle_version, clear_stage_receipt, close_running, default_root, documents,
    downloads, file_sha256, has_receipt, installed_by_setup, installed_root, is_superseded_version,
    local_app_data, other_installs, parse_ready_owner, process_gone, protected_folders,
    raw_command_line, read_stage_receipt, refresh, register, registered_product_for_root,
    remove_dir, repair_scheme, roaming_app_data, running_under, settle_identity,
    should_retire_legacy_staged, should_retire_ready, stage_receipt_path, strip_prefix_ci,
    unregister, write_receipt, write_stage_receipt,
};
