//! OpenCode (Rune)'s per-user Windows install, shared by the setup (`apps/installer`) and the
//! app, which uninstalls itself (`--uninstall`) and refreshes its uninstall entry after an
//! update (`--apply-update`).
//!
//! ```text
//! %LOCALAPPDATA%\Programs\ai.opencode.desktop\         default stable install root (the updater swaps it whole)
//!   opencode-desktop.exe                               icon, version and manifest resources inside
//!   install.json                                       the setup's receipt: the updater replaces only this install
//! Start menu\Programs\OpenCode.lnk                     AppUserModelID set, so a pin and the
//! Desktop\OpenCode.lnk (optional)                      window share one taskbar button
//! HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\<app id>    Apps & features
//! HKCU\Software\Classes\<app scheme>                   the app's links and toast clicks (`opencode` on stable)
//! HKCU\Software\Classes\AppUserModelId\<app id>       the toasts' name and icon
//! ```
//!
//! Nothing needs an administrator: every file is under the user's profile and every key under
//! `HKEY_CURRENT_USER`. The root's path never changes, so the shortcuts, the entry and the
//! schemes stay valid across updates. [`Product`] is the identity each build compiles in, so
//! the setup and the app it installs agree on every name.

mod product;
#[cfg(feature = "resources")]
pub mod resources;
#[cfg(target_os = "windows")]
mod win;

pub use product::{DEV_ID, DLL, EXE, HOMEPAGE, LOCAL_ID, OPENCODE_SCHEME, PUBLISHER, Product, STABLE_ID, default_name, side_by_side};
#[cfg(target_os = "windows")]
pub use win::{
    Identity, InstallLocation, LEGACY_READY_GRACE, RECEIPT, ReadyOwner, ReadySweepContext,
    StageReceipt, bundle_version, clear_stage_receipt, close_running, default_root, file_sha256,
    has_receipt, installed_by_setup, installed_root, is_superseded_version, other_installs,
    parse_ready_owner, process_gone, raw_command_line, read_stage_receipt, refresh, register,
    registered_product_for_root,
    remove_dir, repair_scheme, running_under, settle_identity, should_retire_legacy_staged,
    should_retire_ready, stage_receipt_path, strip_prefix_ci, unregister, write_receipt,
    write_stage_receipt,
};
#[cfg(target_os = "windows")]
pub use win::folders::{documents, downloads, local_app_data, protected_folders, roaming_app_data};
