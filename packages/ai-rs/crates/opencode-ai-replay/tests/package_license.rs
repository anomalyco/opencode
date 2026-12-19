//! Ensures `packages/ai-rs/crates/opencode-ai/LICENSE` stays identical to the
//! repository root `LICENSE` file without using a symlink (which breaks on Windows).

use std::fs;
use std::path::PathBuf;

#[test]
fn crate_license_matches_repo_root() {
    let ai_rs_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("packages/ai-rs root exists");
    let repo_root = ai_rs_root
        .join("../..")
        .canonicalize()
        .expect("repository root exists");

    let root_license_path = repo_root.join("LICENSE");
    let crate_license_path = ai_rs_root.join("crates/opencode-ai/LICENSE");

    let meta = fs::symlink_metadata(&crate_license_path)
        .expect("packages/ai-rs/crates/opencode-ai/LICENSE exists");
    assert!(
        meta.file_type().is_file(),
        "packages/ai-rs/crates/opencode-ai/LICENSE must be a regular file, not a symlink"
    );

    let root_license =
        fs::read_to_string(&root_license_path).expect("repository root LICENSE exists");
    let crate_license = fs::read_to_string(&crate_license_path).expect("crate LICENSE is readable");

    assert_eq!(
        crate_license.replace("\r\n", "\n"),
        root_license.replace("\r\n", "\n"),
        "packages/ai-rs/crates/opencode-ai/LICENSE drifted from repository root LICENSE"
    );
}
