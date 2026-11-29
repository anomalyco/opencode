pub mod diff_ops;
pub mod ffi;

use ffi::{FfiBuf, read_str};

const STATUS_OK: u32 = 0;
const STATUS_ERROR: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn opencode_native_abi_version() -> u32 {
    1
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
