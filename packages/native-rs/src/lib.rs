pub mod diff_ops;
pub mod ffi;
pub mod file_index;
pub mod scanner;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use ffi::{FfiBuf, read_str};

use scanner::{FindFilesInput, GrepInput, find_files, grep_files, skill_scan};
use file_index::FileIndex;
use scanner::{STATUS_ERROR, STATUS_OK};

static NEXT_INDEX_ID: AtomicU64 = AtomicU64::new(1);
static INDEX_TABLE: LazyLock<Mutex<HashMap<u64, Arc<FileIndex>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn get_index(id: u64) -> Option<Arc<FileIndex>> {
    INDEX_TABLE.lock().ok()?.get(&id).cloned()
}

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

// ============================================================================
// Compact Arena FileIndex (RAM-optimized Fuzzy File Search)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn opencode_index_create() -> u64 {
    let id = NEXT_INDEX_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut table) = INDEX_TABLE.lock() {
        table.insert(id, Arc::new(FileIndex::new()));
    }
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn opencode_index_destroy(id: u64) {
    if let Ok(mut table) = INDEX_TABLE.lock() {
        table.remove(&id);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_index_refresh(
    id: u64,
    json_ptr: *const u8,
    json_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let Some(index) = get_index(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid index handle".to_owned(), STATUS_ERROR) };
    };
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RefreshInput {
        cwd: String,
        #[serde(default)]
        hidden: bool,
        limit: usize,
        #[serde(default)]
        exclude: Vec<String>,
        #[serde(default = "default_sep")]
        sep: char,
    }
    fn default_sep() -> char {
        '/'
    }
    let raw = match unsafe { read_str(json_ptr, json_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let input: RefreshInput = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => return unsafe { FfiBuf::write_string(out, e.to_string(), STATUS_ERROR) },
    };
    match index.refresh(&input.cwd, input.hidden, input.limit, input.exclude, input.sep) {
        Ok(count) => unsafe { FfiBuf::write_json(out, &count, STATUS_OK) },
        Err(e) => unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_index_populate(
    id: u64,
    json_ptr: *const u8,
    json_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let Some(index) = get_index(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid index handle".to_owned(), STATUS_ERROR) };
    };
    #[derive(serde::Deserialize)]
    struct PopulateInput {
        paths: Vec<String>,
        sep: Option<char>,
    }
    let raw = match unsafe { read_str(json_ptr, json_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let input: PopulateInput = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => return unsafe { FfiBuf::write_string(out, e.to_string(), STATUS_ERROR) },
    };
    match index.populate_from_paths(&input.paths, input.sep.unwrap_or('/')) {
        Ok(count) => unsafe { FfiBuf::write_json(out, &count, STATUS_OK) },
        Err(e) => unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_index_populate_lines(
    id: u64,
    lines_ptr: *const u8,
    lines_len: usize,
    sep_code: u32,
    out: *mut FfiBuf,
) -> u32 {
    let Some(index) = get_index(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid index handle".to_owned(), STATUS_ERROR) };
    };
    let bytes = if lines_len == 0 {
        &[][..]
    } else if lines_ptr.is_null() {
        return unsafe { FfiBuf::write_string(out, "null pointer".to_owned(), STATUS_ERROR) };
    } else {
        // SAFETY: Caller passes valid UTF-8 `(lines_ptr, lines_len)` for the duration of the FFI call.
        unsafe { std::slice::from_raw_parts(lines_ptr, lines_len) }
    };
    let sep = char::from_u32(sep_code).unwrap_or('/');
    match index.populate_from_delimited_bytes(bytes, sep) {
        Ok(count) => unsafe { FfiBuf::write_json(out, &count, STATUS_OK) },
        Err(e) => unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_index_search(
    id: u64,
    query_ptr: *const u8,
    query_len: usize,
    kind: i32,
    limit: usize,
    out: *mut FfiBuf,
) -> u32 {
    let Some(index) = get_index(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid index handle".to_owned(), STATUS_ERROR) };
    };
    let query = match unsafe { read_str(query_ptr, query_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let filter = match kind {
        0 => Some(0u8),
        1 => Some(1u8),
        _ => None,
    };
    let hits = index.search(query, filter, limit);
    unsafe { FfiBuf::write_json(out, &hits, STATUS_OK) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_index_stats(id: u64, out: *mut FfiBuf) -> u32 {
    let Some(index) = get_index(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid index handle".to_owned(), STATUS_ERROR) };
    };
    let stats = index.stats();
    unsafe { FfiBuf::write_json(out, &stats, STATUS_OK) }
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
