pub mod ast;
pub mod diff_ops;
pub mod ffi;
pub mod file_index;
pub mod models_store;
pub mod scanner;
pub mod shell_scan;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use ffi::{FfiBuf, memory_trim, read_str};
use file_index::FileIndex;
use models_store::{ModelsStore, OpenError};
use scanner::{FindFilesInput, GrepInput, STATUS_ERROR, STATUS_OK, find_files, grep_files, skill_scan};
use shell_scan::Dialect;

static NEXT_INDEX_ID: AtomicU64 = AtomicU64::new(1);
static INDEX_TABLE: LazyLock<Mutex<HashMap<u64, Arc<FileIndex>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

static NEXT_MODELS_ID: AtomicU64 = AtomicU64::new(1);
static MODELS_TABLE: LazyLock<Mutex<HashMap<u64, Arc<ModelsStore>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn get_index(id: u64) -> Option<Arc<FileIndex>> {
    INDEX_TABLE.lock().ok()?.get(&id).cloned()
}

fn get_models_store(id: u64) -> Option<Arc<ModelsStore>> {
    MODELS_TABLE.lock().ok()?.get(&id).cloned()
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

// ============================================================================
// AST & Parsing (Shell AST + Tree-sitter Codebase AST + Diff/Patch)
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_shell_scan(
    input_ptr: *const u8,
    input_len: usize,
    dialect_ptr: *const u8,
    dialect_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let input = match unsafe { read_str(input_ptr, input_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let dialect_str = match unsafe { read_str(dialect_ptr, dialect_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let res = if dialect_str == "pwsh" || dialect_str == "powershell" {
        shell_scan::scan_powershell(input)
    } else {
        shell_scan::scan(input, Dialect::parse(dialect_str))
    };
    unsafe { FfiBuf::write_json(out, &res, STATUS_OK) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_ast_parse(
    lang_ptr: *const u8,
    lang_len: usize,
    src_ptr: *const u8,
    src_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let lang_str = match unsafe { read_str(lang_ptr, lang_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let src = match unsafe { read_str(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let Some(lang) = ast::AstLang::from_name(lang_str) else {
        return unsafe { FfiBuf::write_string(out, format!("unsupported language: {lang_str}"), STATUS_ERROR) };
    };
    match ast::parse_source(lang, src) {
        Ok(res) => unsafe { FfiBuf::write_json(out, &res, STATUS_OK) },
        Err(e) => unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_ast_query(
    lang_ptr: *const u8,
    lang_len: usize,
    src_ptr: *const u8,
    src_len: usize,
    query_ptr: *const u8,
    query_len: usize,
    limit: usize,
    out: *mut FfiBuf,
) -> u32 {
    let lang_str = match unsafe { read_str(lang_ptr, lang_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let src = match unsafe { read_str(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let query = match unsafe { read_str(query_ptr, query_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let Some(lang) = ast::AstLang::from_name(lang_str) else {
        return unsafe { FfiBuf::write_string(out, format!("unsupported language: {lang_str}"), STATUS_ERROR) };
    };
    match ast::query_source(lang, src, query, "", limit) {
        Ok(res) => unsafe { FfiBuf::write_json(out, &res, STATUS_OK) },
        Err(e) => unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_ast_scan_dir(
    cwd_ptr: *const u8,
    cwd_len: usize,
    max_files: usize,
    include_symbols: u8,
    out: *mut FfiBuf,
) -> u32 {
    let cwd = match unsafe { read_str(cwd_ptr, cwd_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    match ast::scan_codebase_ast(cwd, max_files, include_symbols != 0) {
        Ok(res) => unsafe { FfiBuf::write_json(out, &res, STATUS_OK) },
        Err(e) => unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    }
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

// ============================================================================
// Models.dev Compact Arena Store (RAM-optimized On-Demand Provider/Model Lookup)
// ============================================================================

#[derive(serde::Serialize)]
struct OpenedModelsStore {
    id: String,
    stats: models_store::ModelsStoreStats,
}

fn insert_models_store(store: ModelsStore) -> OpenedModelsStore {
    let stats = store.stats();
    let id = NEXT_MODELS_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut table) = MODELS_TABLE.lock() {
        table.insert(id, Arc::new(store));
    }
    OpenedModelsStore {
        id: id.to_string(),
        stats,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_models_open_file(
    path_ptr: *const u8,
    path_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let path = match unsafe { read_str(path_ptr, path_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    match ModelsStore::open_file(path) {
        Ok(store) => {
            let opened = insert_models_store(store);
            unsafe { FfiBuf::write_json(out, &opened, STATUS_OK) }
        }
        Err(OpenError::Io(e) | OpenError::Json(e)) => unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_models_open_json(
    json_ptr: *const u8,
    json_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let raw = match unsafe { read_str(json_ptr, json_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    match ModelsStore::from_bytes(raw.as_bytes()) {
        Ok(store) => {
            let opened = insert_models_store(store);
            unsafe { FfiBuf::write_json(out, &opened, STATUS_OK) }
        }
        Err(OpenError::Io(e) | OpenError::Json(e)) => unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn opencode_models_close(id: u64) {
    if let Ok(mut table) = MODELS_TABLE.lock() {
        table.remove(&id);
    }
    memory_trim();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_models_list_providers(id: u64, out: *mut FfiBuf) -> u32 {
    let Some(store) = get_models_store(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid models store handle".to_owned(), STATUS_ERROR) };
    };
    let providers = store.list_providers();
    unsafe { FfiBuf::write_json(out, &providers, STATUS_OK) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_models_get_model(
    id: u64,
    provider_ptr: *const u8,
    provider_len: usize,
    model_ptr: *const u8,
    model_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let Some(store) = get_models_store(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid models store handle".to_owned(), STATUS_ERROR) };
    };
    let provider_id = match unsafe { read_str(provider_ptr, provider_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    let model_id = match unsafe { read_str(model_ptr, model_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    match store.get_model_json(provider_id, model_id) {
        Some(bytes) => unsafe { FfiBuf::write_vec(out, bytes, STATUS_OK) },
        None => unsafe { FfiBuf::write_vec(out, b"null".to_vec(), STATUS_OK) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_models_get_provider(
    id: u64,
    provider_ptr: *const u8,
    provider_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let Some(store) = get_models_store(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid models store handle".to_owned(), STATUS_ERROR) };
    };
    let provider_id = match unsafe { read_str(provider_ptr, provider_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    match store.get_provider_json(provider_id) {
        Some(bytes) => unsafe { FfiBuf::write_vec(out, bytes, STATUS_OK) },
        None => unsafe { FfiBuf::write_vec(out, b"null".to_vec(), STATUS_OK) },
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_models_get_provider_routes(
    id: u64,
    provider_ptr: *const u8,
    provider_len: usize,
    out: *mut FfiBuf,
) -> u32 {
    let Some(store) = get_models_store(id) else {
        return unsafe { FfiBuf::write_string(out, "invalid models store handle".to_owned(), STATUS_ERROR) };
    };
    let provider_id = match unsafe { read_str(provider_ptr, provider_len) } {
        Ok(s) => s,
        Err(e) => return unsafe { FfiBuf::write_string(out, e, STATUS_ERROR) },
    };
    match store.get_provider_routes_json(provider_id) {
        Some(bytes) => unsafe { FfiBuf::write_vec(out, bytes, STATUS_OK) },
        None => unsafe { FfiBuf::write_vec(out, b"null".to_vec(), STATUS_OK) },
    }
}
