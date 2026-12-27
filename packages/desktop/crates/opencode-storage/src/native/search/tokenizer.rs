//! The FTS5 tokenizer is connection-local. Register it before touching the index,
//! not in SQLite initialization (which also runs on the first-frame path).
#![allow(unsafe_code)]

use std::ffi::{c_char, c_int, c_void};
use std::ops::ControlFlow;
use std::ptr;

use opencode_search::tokenizer::{Mode, try_tokenize_borrowed};
use rusqlite::{Connection, ffi, types::ToSqlOutput};

pub(super) fn register(c: &Connection) -> rusqlite::Result<()> {
    let mut api: *mut ffi::fts5_api = ptr::null_mut();
    let ptr = ToSqlOutput::Pointer(((&raw mut api).cast(), c"fts5_api_ptr", None));
    c.query_row("SELECT fts5(?1)", [ptr], |_| Ok(()))?;
    // SAFETY: SQLite's pointer-passing interface filled `api` during the statement;
    // it lives as long as this connection. xCreateTokenizer copies the methods.
    let api = unsafe { api.as_mut() }.ok_or(rusqlite::Error::InvalidQuery)?;
    let register = api.xCreateTokenizer.ok_or(rusqlite::Error::InvalidQuery)?;
    let mut methods = ffi::fts5_tokenizer { xCreate: Some(create), xDelete: Some(delete), xTokenize: Some(tokens) };
    // SAFETY: `api` and `register` came from SQLite's FTS5 API on this live connection, the name is a static NUL-terminated C string, and `xCreateTokenizer` copies `methods` before returning.
    let rc = unsafe { register(api, c"opencode_tok".as_ptr(), ptr::null_mut(), &raw mut methods, None) };
    if rc == ffi::SQLITE_OK { Ok(()) } else { Err(rusqlite::Error::SqliteFailure(ffi::Error::new(rc), None)) }
}

unsafe extern "C" fn create(_: *mut c_void, _: *mut *const c_char, argc: c_int, out: *mut *mut ffi::Fts5Tokenizer) -> c_int {
    if argc != 0 || out.is_null() { return ffi::SQLITE_ERROR; }
    // SAFETY: SQLite's FTS5 passes a valid writable `out` pointer (checked non-null above); the opaque non-null handle carries no state and is never dereferenced by `tokens` or `delete`.
    unsafe { out.write(ptr::NonNull::<u8>::dangling().as_ptr().cast()) };
    ffi::SQLITE_OK
}

unsafe extern "C" fn delete(_: *mut ffi::Fts5Tokenizer) {}

type Emit = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, c_int, c_int) -> c_int;

unsafe extern "C" fn tokens(_: *mut ffi::Fts5Tokenizer, ctx: *mut c_void, flags: c_int, text: *const c_char, n: c_int, emit: Option<Emit>) -> c_int {
    if n == 0 { return ffi::SQLITE_OK; }
    let Some(emit) = emit else { return ffi::SQLITE_ERROR };
    if text.is_null() || n < 0 { return ffi::SQLITE_ERROR; }
    // SAFETY: FTS lends `n` input bytes and `ctx` for this synchronous call. The callback
    // consumes (doesn't own) each token, including its original UTF-8 byte offsets.
    let bytes = unsafe { std::slice::from_raw_parts(text.cast(), n as usize) };
    let Ok(text) = std::str::from_utf8(bytes) else { return ffi::SQLITE_ERROR };
    std::panic::catch_unwind(|| {
        let mode = if flags & ffi::FTS5_TOKENIZE_DOCUMENT != 0 { Mode::Document } else { Mode::Query };
        let mut rc = ffi::SQLITE_OK;
        if try_tokenize_borrowed(text, mode, |token, range, colocated| {
            let Ok(len) = c_int::try_from(token.len()) else {
                rc = ffi::SQLITE_TOOBIG;
                return ControlFlow::Break(());
            };
            let colocated = if colocated { ffi::FTS5_TOKEN_COLOCATED } else { 0 };
            // SAFETY: `emit` and `ctx` are FTS5's valid synchronous callback and context; `token` holds `len` valid UTF-8 bytes for this synchronous call and `range` are valid byte offsets within the `n`-byte input.
            rc = unsafe { emit(ctx, colocated, token.as_ptr().cast(), len, range.start as c_int, range.end as c_int) };
            if rc == ffi::SQLITE_OK { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
        })
        .is_break()
        {
            debug_assert_ne!(rc, ffi::SQLITE_OK);
        }
        rc
    }).unwrap_or(ffi::SQLITE_ERROR)
}
