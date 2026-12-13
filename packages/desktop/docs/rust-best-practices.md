# Systems-Rust best practices

Systems-Rust engineering reference companion to [`AGENTS.md`](../AGENTS.md) (`## Rust best practices`). Apply these rules across native desktop (`apps/desktop`), browser WebGPU (`apps/web`, `wasm32-unknown-unknown`), shared crates (`crates/*`), features (`features/*`), and out-of-process sidecars (`apps/browser-engine`, `apps/office-engine`). For per-subsystem memory budgets, `size_of` lock locations, and plugin VM dormancy contracts, see [`docs/memory-and-performance.md`](memory-and-performance.md).

## 1. Compile speed, codegen & binary size

- **De-monomorphize generic entrypoints (`momo` inner-function split):** Generic functions serialize MIR into `.rmeta` and re-monomorphize inside every downstream crate and codegen unit (with `2^k` duplication on multi-`impl Into<...>` builders). Keep `pub fn` generic conversions (`impl Into<String>`, `AsRef<Path>`, `Into<Box<str>>`) to a 1–3 line `#[inline]` shell that converts arguments immediately and calls a private non-generic function whenever the body is `>= 15` lines (see [`docs/fast-builds.md`](fast-builds.md)). Conversely, mark tiny non-generic cross-crate leaf getters (`Deref`, `RowIx::index`) `#[inline]` so non-LTO `dev-fast` builds inline them.
- **Erase chunked I/O sinks and tree visitors (`&mut dyn Write` / `&mut dyn Read` / `&mut dyn FnMut`):** Delegate generic `<R: io::Read, W: io::Write>` wire framers, archive extractors, and non-SIMD tree walkers (`F: FnMut`) immediately to `&mut dyn io::Read`, `&mut dyn io::Write`, or `&mut dyn FnMut(...)`. Dynamic dispatch over chunk-buffered I/O (`BufReader`, `BufWriter`, `>= 64 B` frames) adds zero measurable latency while collapsing `R × W × T` `.text`, `.wasm`, and un-stripped DWARF bloat. Never read 1 byte at a time through an unbuffered `&mut dyn Read`, and keep per-pixel or per-glyph SIMD inner closures monomorphic.
- **Outline slow paths (`#[cold] #[inline(never)]`) and restrain `#[inline(always)]`:** Inlining rare branches (cache misses, table growth, diagnostics, error formatting) forces LLVM to push callee-saved registers and reserve stack-spill slots in the caller's prologue on 100% of fast-path hits. Move rare branches into `#[cold] #[inline(never)]` helpers, and reserve `#[inline(always)]` strictly for measured tiny leaf primitives (`<= 10` lines, zero allocations or formatting).
- **Keep `async fn` `Future` frames compact (`Box::pin` cold sub-futures):** Every local variable live across `.await` and every awaited child `Future` embeds inline inside the outer `Future` state machine. Scope temporary `[u8; N]` stack buffers inside synchronous `{ ... }` blocks before `.await`, and wrap large cold sub-futures (`> 512 B`, such as OAuth or TLS handshakes) in `Box::pin(fut)` so hot outer futures stay `<= 128 B`. In crates compiled for `opencode-web` (`wasm32`, where browser futures are `!Send`), prefer concrete `Box::pin(fut)` over `Pin<Box<dyn Future + Send>>`.
- **Propagate panic blame with `#[track_caller]`:** Annotate custom `ops::Index` / `IndexMut` impls (`StateSlots`, typed arenas) and invariant unwrap helpers with `#[track_caller]` so precondition panics report the offending caller's `file:line` at zero happy-path cost.

```rust
// Thin inline conversion + erased `&mut dyn Write` + outlined cold error path:
#[inline]
pub fn send_named<W: io::Write>(w: &mut W, name: impl Into<String>, body: &[u8]) -> io::Result<()> {
    send_named_inner(w, name.into(), body)
}

fn send_named_inner(w: &mut dyn io::Write, name: String, body: &[u8]) -> io::Result<()> {
    if body.len() > MAX_FRAME {
        return Err(oversized_frame_cold(&name, body.len()));
    }
    w.write_all(&(body.len() as u32).to_le_bytes())?;
    w.write_all(body)
}

#[cold]
#[inline(never)]
fn oversized_frame_cold(name: &str, len: usize) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("oversized {name}: {len}"))
}

// Caller-blaming slot indexer (propagate `#[track_caller]` through panicking `get` helpers too):
impl<T: 'static> std::ops::Index<&'static Slot<T>> for StateSlots {
    type Output = T;
    #[inline]
    #[track_caller]
    fn index(&self, slot: &'static Slot<T>) -> &T {
        self.get(slot)
    }
}

pub async fn run_turn(cx: &mut TurnCx) -> Result<(), TurnError> {
    if cx.needs_token_refresh() {
        Box::pin(cx.refresh_oauth_cold()).await?; // 8 B thin pointer on 64-bit (vs 16 B for Pin<Box<dyn Future>>)
    }
    cx.stream_tokens().await
}
```

## 2. Memory layout, ownership & allocations

- **Box cold `*Error` payloads (`Result <= 16 B`) and skewed `enum` tails (`<= 128 B`):** A single unboxed `String` or `PathBuf` error variant inflates every `Result<T, E>` up the call tree, forcing happy-path returns off CPU registers onto caller stack `sret` memory; moves of types `> 128 B` lower to `memcpy` calls. Wrap multi-field errors in `struct RpcError(Box<RpcErrorInner>)` (`8 B`, keeping `Result<u64, RpcError> == 16 B`) and box rare heavy variants on hot enums (`Part::Tool(Box<ToolPart>)`). Gate all `size_of` locks with `#[cfg(target_pointer_width = "64")]` so 32-bit `wasm32` (`usize == 4`) builds pass `pwsh scripts/web.ps1 -Check`.
- **Freeze immutable tails into single-allocation DSTs (`Box<str>`, `Box<[T]>`, `Arc<str>`, `Arc<[T]>`):** Post-construction `String` and `Vec<T>` fields carry dead `cap` words (`24 B` vs `16 B`) plus 25–50% unused doubling slack, while `Arc<String>`, `Arc<Vec<T>>`, `Rc<String>`, `Box<String>`, and `Box<Vec<T>>` pay two heap allocations and two pointer hops. Freeze owned immutable fields to `Box<str>` / `Box<[T]>` and shared buffers to `Arc<str>` / `Arc<[T]>` / `Rc<str>` (checking `8 B` thin vs `16 B` fat pointer impact on `size_of` locks and raw `Arc::into_raw` sites). Never construct multi-KB structs on the stack inside `Box::new(...)`, and update `retained_bytes()` plus `apps/desktop/src/shell/perf/breakdown/` whenever heap layout changes (see [`docs/memory-and-performance.md`](memory-and-performance.md)).
- **Reuse workhorse buffers (`clone_from` / `clone_into`) with `shrink_to` hysteresis:** `self.buf = next.clone();` allocates a fresh buffer and drops pre-warmed capacity on every tick. Use `self.buf.clone_from(&next)` (for owned `String` / `Vec<T>` / `PathBuf`) or `next_str.clone_into(&mut self.buf)` (for `&str` / `&[T]`), paired with `shrink_to` hysteresis during active and rest sweeps so multi-MB spike buffers release cleanly.
- **Steal ownership (`std::mem::take`) and split disjoint borrows:** Drain state-machine fields in `O(1)` with `std::mem::take(&mut self.pending)` (or `std::mem::swap(&mut self.pending, &mut scratch)` to keep hot-loop capacity) instead of `.clone()` + `.clear()`. When iterating `self.items` while mutating `self.out`, factor disjoint sub-structs or pass explicit field projections (`Self::emit(&self.theme, &mut self.out, item)`) instead of cloning `self.items.clone()` to appease `&mut self`.
- **Pack optional indices (`Option<NonZero*>`) and use iterative `Drop` on linked trees:** On 64-bit targets, `Option<usize>` occupies `16 B` (`7 B` padding). Wrap bounded arena or row indices in `NonZeroU32` (`raw_idx + 1` via checked `u32::try_from`) so `Option<RowIx>` packs into `4 B` (`4×` smaller). Keep default `repr(Rust)` field reordering unless crossing FFI (sort internal `#[repr(C)]` fields by descending alignment without altering external C headers), and implement an iterative `while let Some(mut n) = cur { cur = n.next.take(); }` `Drop` on deep pointer-linked trees to prevent stack overflow.
- **Pre-size collections, compact in place (`Vec::retain`), and copy slices in bulk:** Pre-allocate known lengths with `Vec::with_capacity`, compact `&mut Vec<T>` buffers directly in place via `Vec::retain` instead of `mem::take` + `.into_iter().filter().collect()` (or allocating `.iter().filter().cloned().collect()`), use `VecDeque` for FIFO queues (`Vec::remove(0)` shifts `O(N)`), use `Vec::swap_remove` strictly when element order is unobservable, stream into `.extend(...)` / `.extend_from_slice(...)` / `.copy_from_slice(...)` instead of scalar push loops, and avoid `SmallVec` when inline storage pushes structs past `64 B`.
- **Defer fallbacks with `_else` thunks:** Rust evaluates arguments eagerly; replace `.unwrap_or(...)`, `.ok_or(...)`, `.map_or(...)`, and `.or(...)` with `_else` closures whenever the fallback allocates, formats, or scans (`.find(...)`, `.to_owned()`, `format!`).

```rust
pub struct FetchError(Box<FetchErrorInner>);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Result<u64, FetchError>>() == 16);

#[derive(Copy, Clone, Eq, PartialEq, Hash)]
#[repr(transparent)]
pub struct RowIx(std::num::NonZeroU32); // Option<RowIx> == 4 B (vs 16 B for Option<usize>)

pub struct FrozenDoc {
    pub title: Box<str>,    // 16 B, 0 capacity slack
    pub bytes: Arc<[u8]>,   // 16 B, 1 contiguous allocation (vs 2 allocs for Arc<Vec<u8>>)
}

pub fn drain_and_sync(
    saved: &mut String,
    incoming: Option<&str>,
    pending: &mut Vec<Entry>,
    now: u64,
) -> Result<Vec<Entry>, FetchError> {
    let text = incoming.ok_or_else(FetchError::missing_query_cold)?; // Lazy: 0 allocs on Some
    text.clone_into(saved); // Reuses existing heap allocation when saved.capacity() >= text.len()
    if saved.capacity() > 64 * 1024 && saved.len() < 8 * 1024 {
        saved.shrink_to(16 * 1024);
    }
    pending.retain(|e| !e.is_expired(now)); // In-place O(N) compaction, 0 reallocations
    Ok(std::mem::take(pending)) // O(1) move-steal instead of .clone() + .clear()
}
```

## 3. Strings, UTF-8, formatting & Serde

- **Bypass `format!` on lookup keys and hot builders; expose `Display` adapters:** `format!` unconditionally heap-allocates a `String` and dispatches dynamically through `core::fmt::write`. Key maps by borrowed or owned tuples `(server_id, session_id)` instead of `format!("{server_id}:{session_id}")`, append directly into pre-reserved `String`s (`push_str` + stack `itoa::Buffer` instead of `out.push_str(&format!(...))`), and replace `.map(...).collect::<Vec<_>>().join(sep)` or `split_whitespace().collect::<Vec<_>>().join(" ")` with thin `Copy` `fmt::Display` adapter structs (`#[inline] fn fmt`) or single-pass `String::with_capacity(s.len())` loops.
- **Use ASCII byte fast paths (`is_ascii` / `eq_ignore_ascii_case`) while preserving Unicode parity:** UTF-8 is self-synchronizing (ASCII bytes `0x00..=0x7F` never appear inside multi-byte codepoints), so match ASCII schemes, MIME suffixes, and delimiters directly on `s.as_bytes()` with `eq_ignore_ascii_case` (`0` allocations) instead of `.to_ascii_lowercase()`. Replace `.to_lowercase()` unconditionally only on ASCII protocol tokens; for human-facing text, branch `if s.is_ascii() { ascii_fast_path } else { unicode_fallback }` so Turkish (`İ`/`ı`), German (`ß`), Greek (`ς`/`σ`), and accented labels preserve exact Unicode case folding.
- **Collapse multi-pass `.replace().replace()` into single-scan `Cow<'_, str>` and avoid `.split().collect()`:** Pre-scan pass-through strings (`\r\n` normalization, slash cleanup, token stripping) for target bytes first and return `Cow::Borrowed(s)` (`0` allocations on the 99% clean path), collapsing chained `.replace(a, b).replace(c, d)` into one single-pass bulk-slice loop (`<= 1` allocation). Replace `.split(d).collect::<Vec<_>>()` and `O(N)` `.chars().nth(i)` / `.chars().collect::<Vec<char>>()` with `split_once`, `strip_prefix`, and validated UTF-8 byte offsets.
- **Stream `serde_json::to_writer` and eliminate `serde_json::Value` DOM clones:** Write IPC, JSONL, and disk payloads directly into `BufWriter` (calling `.flush()?` explicitly) or a cleared reusable `Vec<u8>` (with `shrink_to` hysteresis) via `serde_json::to_writer` instead of per-message `to_string` / `to_vec`. Deserialize wire payloads into minimal typed projection structs or `&'de RawValue` / `Box<RawValue>` instead of intermediate `serde_json::Value` trees; when an `&serde_json::Value` already exists, call `T::deserialize(&val)` directly instead of `serde_json::from_value(val.clone())`; and annotate transient zero-copy `Cow<'de, str>` fields with `#[serde(borrow)]` (never borrowing into long-lived structs that would pin multi-MB response buffers).

```rust
pub struct QuotedCsv<'a, S>(pub &'a [S]);

impl<S: AsRef<str>> std::fmt::Display for QuotedCsv<'_, S> {
    #[inline]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, item) in self.0.iter().enumerate() {
            if i > 0 { f.write_str(",")?; }
            f.write_str("\"")?;
            f.write_str(item.as_ref())?;
            f.write_str("\"")?;
        }
        Ok(())
    }
}

#[inline]
pub fn has_ascii_prefix_icase(s: &str, ascii_prefix: &[u8]) -> bool {
    s.as_bytes().get(..ascii_prefix.len()).is_some_and(|h| h.eq_ignore_ascii_case(ascii_prefix))
}

pub fn normalize_lf(s: &str) -> std::borrow::Cow<'_, str> {
    let Some(first) = s.as_bytes().iter().position(|&b| b == b'\r') else {
        return std::borrow::Cow::Borrowed(s); // 0 allocations on clean LF input
    };
    let (bytes, mut out, mut i) = (s.as_bytes(), String::with_capacity(s.len()), first);
    out.push_str(&s[..first]);
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push('\n');
            i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\r' { i += 1; }
            out.push_str(&s[start..i]);
        }
    }
    std::borrow::Cow::Owned(out)
}

#[derive(serde::Deserialize)]
struct WireFrame<'a> {
    #[serde(borrow)]
    kind: std::borrow::Cow<'a, str>, // Borrows unescaped JSON slices with 0 allocations
    payload: &'a serde_json::value::RawValue,
}

// Reuse `frame_buf: Vec<u8>` with `serde_json::to_writer(&mut frame_buf, &msg)?;`
// and project existing `&serde_json::Value` trees via `Target::deserialize(&cached_val)?`.
```

## 4. Algorithms, bounds checks & micro-optimization

- **Eliminate inner bounds checks with dominating slices and `chunks_exact`:** Indexing `vec[i]` inside `0..n` loops retains per-iteration `panic_bounds_check` exits that bloat `wasm32` binaries and block LLVM AVX2/NEON vectorization. Rebind `let bytes = &mut buf[..pixels * 4];` once before the loop and iterate via `chunks_exact_mut(4)` or zipped slices (handling `.remainder()` explicitly) for zero-check codegen with zero `unsafe`. Prefer zero-initialized small stack arrays (`[0u8; 64]`, erased by LLVM dead-store elimination) over `MaybeUninit`.
- **Drain channels in bounded batches (`.try_recv()`) and push `if`s up:** Popping one SSE, PTY, or IPC event per frame (`if let Ok(ev) = rx.try_recv()`) triggers `N` layout and dirty-stamp passes under bursts, while uncapped drains can starve the `180 Hz` presenter. Drain up to `MAX_BATCH_PER_TICK` into a reusable `Vec`, coalesce adjacent text deltas and superseded states, and commit at most one `Tracked<T>` mutation per tick (never debouncing `0 ms` visible tab switches). Hoist loop-invariant mode `if` / `match` branches above hot `for` loops.
- **Use `FxHashMap` / `FxHashSet` for internal keys, single-probe `Entry`, and 1-slot front-caches:** Use `rustc_hash::{FxHashMap, FxHashSet}` (or dense `Vec` indexed by typed `u32` handles) for trusted or bounded internal IDs, symbols, and node maps; keep `std::collections::HashMap` (`SipHash 1-3`) on untrusted external network, HTTP header, and arbitrary JSON keys to prevent HashDoS. Replace `contains_key` + `insert` double-lookups with `.entry(k).or_insert_with(...)` (or `get_mut(str_key)` before `to_owned()` insert on hit-heavy string maps), and place a 1-slot `last: Option<(K, V)>` front-cache ahead of consecutive tree or span lookups.
- **Use `sort_unstable*` and `O(N)` `select_nth_unstable*` strictly on deterministic total orders:** Stable `slice::sort*` allocates an `O(N)` merge scratch buffer, and `.sort_by(...); .truncate(k);` wastes `O(N log N)` work for top-`K` queries. Partition top-`K` hits in `O(N)` with `select_nth_unstable_by(k - 1, &mut cmp)` (guarding `k > 0 && items.len() > k`) before `.truncate(k)` and `sort_unstable_by`, avoid per-compare heap allocations inside `sort_by_key` (compare bytes directly or use `sort_by_cached_key`), order floats with `f32::total_cmp`, and switch `sort*` to `sort_unstable*` **only** when keys are unique or carry a deterministic tie-breaker (`.then_with(|| a.id.cmp(&b.id))`).
- **Prefer `x * x` over `powi(2)` / `powf(2.0)` and `[u8; 256]` LUTs over byte `matches!` ladders:** While LLVM folds `powi(2)` and `powf(2.0)` at `-O1+`, binding `let t = expr; t * t` is clearer and avoids `libm` / `@llvm.powi` calls in unoptimized debug builds. Gate `f32::mul_add` on hardware FMA (`aarch64` or `target_feature = "fma"`), ensure `lo <= hi` before `.clamp(lo, hi)`, compile multi-arm ASCII byte predicates into `.rodata` `const [bool; 256]` / `[u8; 256]` tables (`LUT[b as usize]` has zero bounds checks), and use `u64` SWAR word scans across both native 64-bit and `wasm32` (native `i64` VM ops).
- **Hoist static tables to `.rodata` and launch flags to `OnceLock` / `LazyLock`:** Replace per-call `HashSet::from([...])` builds with `.rodata` `const` `match` or sorted `binary_search` arrays, and cache immutable process-launch `std::env::var_os("OPENCODE_*")` probes in `OnceLock<bool>` / `LazyLock` (`< 1 ns` `Acquire` load vs ~300 ns OS env lock). In crates compiled by `opencode-web` (`wasm32`), always use `rune::time::Instant` — never `std::time::Instant` or `SystemTime::now` (enforced by `scripts/web-clock.ts`).

```rust
const TOKEN_BYTE: [bool; 256] = {
    let (mut lut, mut i) = ([false; 256], 0);
    while i < 256 {
        let b = i as u8;
        lut[i] = b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/');
        i += 1;
    }
    lut
};

pub fn bgra_to_rgba(buf: &mut [u8], pixels: usize) {
    for px in buf[..pixels * 4].chunks_exact_mut(4) {
        px.swap(0, 2); // 1 dominating slice check before loop; 0 inner bounds checks -> SIMD swizzle
    }
}

pub fn keep_top_k_scored(hits: &mut Vec<(u32, u64)>, k: usize) {
    let cmp = |a: &(u32, u64), b: &(u32, u64)| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1));
    if k == 0 {
        hits.clear();
        return;
    }
    if hits.len() > k {
        hits.select_nth_unstable_by(k - 1, cmp);
        hits.truncate(k);
    }
    hits.sort_unstable_by(cmp);
}

#[inline]
pub fn trace_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("OPENCODE_TRACE").is_some_and(|v| !v.is_empty() && v != "0"))
}
```

## 5. Concurrency, lock scope & filesystem I/O

- **Lift `.lock()` / `.read()` / `.write()` out of `if let`, `while let`, and `match` headers:** Even in Rust 2024 (`edition = "2024"`), unnamed temporary guards stay locked across `match` arms, `if let` `then`-blocks, and `while let` loop bodies (Rust 2024 only drops `if let` scrutinee temporaries before `else`), deadlocking if any callback or helper re-locks the mutex (`await_holding_lock = "deny"` guards `.await`). Always extract the copied or taken value in a standalone `let item = lock.lock()...;` statement so the guard drops at `;` before any branch body runs.
- **Defer heavy `Drop`s and I/O outside locks; avoid `RwLock` ping-pong and bare `Condvar::wait`:** Never perform disk or network I/O, channel callbacks, or large collection deallocations inside a lock. Swap retired data out via `let old = std::mem::replace(&mut *guard, next); drop(guard); drop(old);` (or `opencode_ui::drop_off_ui`). Prefer `AtomicBool` / `AtomicU64` / `AtomicPtr` (or single-thread `Cell` / `RefCell`) over `RwLock` on 1-word states to avoid reader-count cache-line ping-pong, and always guard `Condvar::wait` with `while !ready(&guard)` / `wait_while`.
- **Use OS mutexes over spinlocks, RAII unwind guards, and Reserve-First:** Never spin unboundedly in userspace with `spin_loop()` waiting on another thread (OS scheduler preemption triggers priority-inversion livelocks; use `std::sync::Mutex`, or strictly bound TTAS spins before parking). Reset thread-local reentrancy flags, in-flight cache states, and C global hooks via RAII `Drop` guards on unwind. Separate multi-structure updates into fallible reservations first and infallible commits second (Reserve-First), set `Vec::set_len` to the valid prefix *before* moving elements out, and omit value-like `#[derive(Clone)]` on stateful `Arc<Mutex<...>>` cursors.
- **Keep filesystem I/O single-syscall, scratch-reused, and symlink-safe:**
  - Open or read atomically (`fs::read`, `OpenOptions::create_new(true)`) instead of TOCTOU `path.exists()` pre-checks; wrap multi-write `File`s in `BufWriter` with an explicit checked `writer.flush()?` (never silencing `#[must_use]` `Result`s via `let _ = ...` under `unused_must_use = "deny"` and `let_underscore_must_use = "warn"`); use `write_vectored` (`IoSlice`) for framed headers; reuse one `String` with `BufRead::read_line` (trimming `['\r', '\n']`) instead of allocating `.lines()`; pass caller `&mut [u8]` (or `<= 8 KiB` stack `[0u8; 8192]`) instead of per-call `vec![0u8; 64 * 1024]` + `BufReader` double-buffering; use `FileExt::read_at` (Unix) / `FileExt::seek_read` (Windows, never mixed with cursor `Read::read` on the same `HANDLE`) for lock-free concurrent offset reads; and set `Stdio::null()` on unread child streams so children cannot block on full OS pipe buffers.
  - Use `DirEntry::file_type()` inside `fs::read_dir` (`0` extra `stat` syscalls, `0` `PathBuf` allocs), handling `ft.is_symlink()` explicitly only where symlink traversal is intended. On untrusted preview, archive, extension, updater, and local-FS boundaries, keep `O_NOFOLLOW | O_NONBLOCK` (Unix) and `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT` + post-open `FILE_ATTRIBUTE_REPARSE_POINT` checks (Windows) so final-component symlinks, junctions, and blocking FIFOs or device nodes are rejected — **noting both flags guard only the final path component** (ancestor-directory symlinks require component-wise `openat(..., O_NOFOLLOW)` or Linux `openat2(RESOLVE_NO_SYMLINKS)`, and component-wise reparse walks on Windows; also note rejecting all `FILE_ATTRIBUTE_REPARSE_POINT` tags rejects cloud-placeholder and deduplicated files outside strict local-root policies).
  - Respect sidecar input hashes (`ENGINE_REVISION` in `crates/browser-pane/src/installer.rs` via `scripts/guardrails/engine-revision.mjs`, and `OFFICE_ENGINE_REVISION` in `features/office/src/engine/installer.rs` covering `apps/office-engine`, `crates/office-preview`, and `crates/office-protocol` via `scripts/guardrails/office-engine-revision.mjs`): avoid incidental edits to sidecar-tracked files unless bumping the revision and refreshing its input manifest (`scripts/guardrails/engine-inputs.txt` or `scripts/guardrails/office-engine-inputs.txt`) (see [`docs/releasing.md`](releasing.md)).

```rust
// 1. Standalone `let` drops `MutexGuard` at `;` before invoking callbacks or freeing retired maps:
let cb = self.on_done.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
if let Some(cb) = cb {
    cb(outcome);
}
let retired = {
    let mut guard = self.index.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::replace(&mut *guard, fresh_index)
};
drop(retired);

// 2. Zero-stat `DirEntry::file_type()` scan (rejecting symlinks on untrusted trees):
for entry in std::fs::read_dir(root)?.flatten() {
    let Ok(ft) = entry.file_type() else { continue };
    if ft.is_file() {
        hash_regular_file(&entry.path(), &mut caller_scratch)?; // Reuses caller `&mut [u8]`
    }
}
```

## 6. Unsafe & strict provenance

- **Keep `unsafe` confined, minimal, and documented:** Core crates (`opencode-kernel`, `opencode-platform`, `opencode-plugin-spec`, `opencode-runtime`, `opencode-search`, `opencode-ui`) and `features/*` enforce `#![forbid(unsafe_code)]` (`scripts/arch-check.sh`; the `egg`, `office`, `open-in`, and `updater` features are the OS-integration allowlist). Where platform or FFI `unsafe` is permitted (`unsafe_op_in_unsafe_fn = "deny"`, `undocumented_unsafe_blocks = "warn"`), attach a `// SAFETY:` invariant proof to every inner `unsafe` block.
- **Preserve strict pointer provenance:** Never round-trip pointers through `as usize` and `as *const T` / `as *mut T`. Use `.addr()` to inspect an address without exposing provenance, `.with_addr()` / `.map_addr()` / `.wrapping_byte_add()` to derive pointers while keeping parent provenance (`.add()` requires both start and end to be `inbounds`), `ptr::without_provenance` / `ptr::without_provenance_mut` for non-dereferenced OS integer handles or offsets, `ptr::with_exposed_provenance` / `ptr::with_exposed_provenance_mut` strictly at unavoidable C integer-callback boundaries, and `ptr::from_ref` / `ptr::from_mut` instead of `as` casts.
- **Project raw places (`&raw const` / `&raw mut`) and read unaligned wire data safely:** Never create intermediate `&(*ptr).field` or `&mut (*ptr).field` references to `MaybeUninit`, packed or unaligned headers, or aliased FFI structs — merely forming an unaligned, uninitialized, or aliased reference is instant UB even if never read. Project fields directly with `&raw const (*ptr).field` / `&raw mut (*ptr).field` and read packed wire, PE, or OS records via `ptr::read_unaligned`.
- **Pass full-slice FFI pointers and `u8` FFI booleans:** Derive C buffer pointers from the entire slice (`slice.as_ptr()`, `slice.as_mut_ptr()`, or `buf.spare_capacity_mut().as_mut_ptr()`) rather than `&mut slice[0] as *mut T` (which restricts Tree/Stacked Borrows provenance to element `0`). Never pass `*mut bool` into C out-parameters (any byte outside `0..=1` written by C is instant Rust validity UB); pass `*mut u8` (`let mut flag = 0u8; &raw mut flag`) and convert with `flag != 0`.
- **Wrap OS descriptors and Win32 handles in RAII immediately:** Wrap raw file descriptors (`SCM_RIGHTS`, `openat`, DMA-BUF fds) in `OwnedFd` on the stack and Win32 `HANDLE`s (`CreateJobObjectW`, `CreateFileW`) in RAII `Drop` newtypes **before** any fallible allocation (`Vec::push`, `?`) or panicking call can execute. Bind raw-pointer helper lifetimes explicitly to an owner reference (`&'a Owner`), audit manual `Send` / `Sync` impls, and guard generic pointer arithmetic against zero-sized types (`size_of::<T>() == 0`).

```rust
use std::os::fd::{FromRawFd, OwnedFd};

let page_ptr = image_base.wrapping_byte_add(page_idx * page_size); // Preserves allocation provenance
assert!(header_bytes.len() >= std::mem::size_of::<u32>());
// SAFETY: `assert!` above guarantees `header_bytes` has at least 4 initialized bytes, every 4-byte
// bit pattern is a valid `u32`, and `read_unaligned` permits arbitrary byte alignment.
let wire_magic = unsafe { std::ptr::read_unaligned(header_bytes.as_ptr().cast::<u32>()) };

let mut raw_hdr = std::mem::MaybeUninit::<FfiHeader>::uninit();
let mut is_dirty: u8 = 0; // Never pass `*mut bool` to C out-parameters
let spare = buf.spare_capacity_mut();
// SAFETY:
// - `raw_hdr.as_mut_ptr()` points to a live, properly aligned `FfiHeader` stack slot; `&raw mut`
//   projects `version` without creating a `&mut` reference to uninitialized fields, and `.write(1)`
//   initializes `version` before C reads it and writes the remaining `FfiHeader` out-fields.
// - `spare.as_mut_ptr().cast::<u8>()` derives writable provenance from the full `spare` slice for
//   `spare.len()` bytes, and `&raw mut is_dirty` points to a writable `u8` slot valid for any byte.
let raw_fd = unsafe {
    (&raw mut (*raw_hdr.as_mut_ptr()).version).write(1);
    c_read_snapshot(raw_hdr.as_mut_ptr(), spare.as_mut_ptr().cast::<u8>(), spare.len(), &raw mut is_dirty)
};
// Wrap descriptor in RAII `OwnedFd` BEFORE any fallible reservation or `?` early return:
let fd = (raw_fd >= 0).then(|| {
    // SAFETY: `c_read_snapshot` returns `>= 0` only for a newly opened, unowned file descriptor
    // whose ownership transfers exclusively to the caller.
    unsafe { OwnedFd::from_raw_fd(raw_fd) }
});
let dirty = is_dirty != 0;
```
