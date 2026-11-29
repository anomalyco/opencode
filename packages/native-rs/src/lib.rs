pub mod diff_ops;
pub mod ffi;
pub mod scanner;

use ffi::{FfiBuf, read_str};

use scanner::{FindFilesInput, GrepInput, find_files, grep_files, skill_scan};
use scanner::{STATUS_ERROR, STATUS_OK};

#[unsafe(no_mangle)]
pub extern "C" fn opencode_native_abi_version() -> u32 {
    1
}

// ============================================================================
// Codebase Scanning (Ripgrep replacement + SkillScan)
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_scan_find(
    json_ptr: *const u8,
    json_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let raw = match unsafe { read_str(json_ptr, json_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let input: FindFilesInput = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => return unsafe { FfiBuf::write_string(out, format!("invalid input: {e}"), STATUS_ERROR) },
    };
    match find_files(&input) {
        Ok(files) => unsafe { FfiBuf::write_json(out, &files, STATUS_OK) },
        Err(err) => unsafe { FfiBuf::write_string(out, err.message().to_owned(), err.code()) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_scan_grep(
    json_ptr: *const u8,
    json_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let raw = match unsafe { read_str(json_ptr, json_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let input: GrepInput = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => return unsafe { FfiBuf::write_string(out, format!("invalid input: {e}"), STATUS_ERROR) },
    };
    match grep_files(&input) {
        Ok(matches) => unsafe { FfiBuf::write_json(out, &matches, STATUS_OK) },
        Err(err) => unsafe { FfiBuf::write_string(out, err.message().to_owned(), err.code()) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_skill_scan(
    root_ptr: *const u8,
    root_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let root = match unsafe { read_str(root_ptr, root_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let files = skill_scan(root);
    unsafe { FfiBuf::write_json(out, &files, STATUS_OK) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_diff_count_patch(
    patch_ptr: *const u8,
    patch_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let patch = match unsafe { read_str(patch_ptr, patch_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let counts = diff_ops::count_patch(patch);
    unsafe { FfiBuf::write_json(out, &counts, STATUS_OK) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_diff_align_lines(
    json_ptr: *const u8,
    json_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    #[derive(serde::Deserialize)]
    struct AlignInput {
        before: Vec<String>,
        after: Vec<String>,
    }
    let raw = match unsafe { read_str(json_ptr, json_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let input: AlignInput = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => return unsafe { FfiBuf::write_string(out, e.to_string(), STATUS_ERROR) },
    };
    let aligned = diff_ops::align_lines(&input.before, &input.after);
    unsafe { FfiBuf::write_json(out, &aligned, STATUS_OK) }
}
