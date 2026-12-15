//! Compact string wrappers for hot model structs (`SessionInfo`, `ProjectIcon`, `ToolPart`):
//! - [`SharedStr`] (`32 B`): inline SSO for `<= 30 B` (zero heap allocation, zero atomic refcount
//!   traffic on `Clone`) with `Arc<str>` spill above `30 B` and ergonomic `&str`/`String` equality.
//! - [`OptSharedStr`] (`16 B`): `Option<Arc<str>>` storing `""` as `None` (zero heap) so
//!   `ProjectIcon` data URLs share in O(1) on clone and compare via `Arc::ptr_eq`.
//! - [`OptInternedStr`] (`8 B`): `Option<InternedStr>` storing `""` as `None` (zero heap).
//! - [`OptParentId`] (`8 B`): `Option<InternedStr>` backed by `PARENT_INTERNER`, deduplicating
//!   parent session IDs across subagent children with O(1) clones and `Arc::ptr_eq` equality.
//! - [`InternedDir`] (`8 B`): [`OptInternedStr`] (`Option<Arc<Box<str>>>`) storing `""` as
//!   `None` (zero heap) and dereferencing to `&str`, with an inherent `.clone() -> String` helper
//!   for read-only callers and [`InternedDir::share`] (used by `SessionInfo::clone`) for O(1)
//!   `Arc` refcount sharing.
//! - [`InternedToolName`] (`8 B`): `OptInternedStr` backed by `TOOL_NAME_INTERNER`.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

use super::{InternedStr, intern_directory, intern_parent, intern_parent_opt, intern_tool_name};

macro_rules! impl_str_traits {
    ($T:ty) => {
        impl AsRef<str> for $T {
            #[inline] fn as_ref(&self) -> &str { self.as_str() }
        }
        impl Borrow<str> for $T {
            #[inline] fn borrow(&self) -> &str { self.as_str() }
        }
        impl fmt::Display for $T {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
        }
        impl PartialEq<str> for $T {
            #[inline] fn eq(&self, other: &str) -> bool { self.as_str() == other }
        }
        impl PartialEq<&str> for $T {
            #[inline] fn eq(&self, other: &&str) -> bool { self.as_str() == *other }
        }
        impl PartialEq<String> for $T {
            #[inline] fn eq(&self, other: &String) -> bool { self.as_str() == other.as_str() }
        }
        impl PartialEq<&String> for $T {
            #[inline] fn eq(&self, other: &&String) -> bool { self.as_str() == other.as_str() }
        }
        impl PartialEq<$T> for str {
            #[inline] fn eq(&self, other: &$T) -> bool { self == other.as_str() }
        }
        impl PartialEq<$T> for &str {
            #[inline] fn eq(&self, other: &$T) -> bool { *self == other.as_str() }
        }
        impl PartialEq<$T> for String {
            #[inline] fn eq(&self, other: &$T) -> bool { self.as_str() == other.as_str() }
        }
        impl PartialEq<$T> for &String {
            #[inline] fn eq(&self, other: &$T) -> bool { self.as_str() == other.as_str() }
        }
        impl serde::Serialize for $T {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }
    };
}

macro_rules! impl_str_deref {
    ($T:ty) => {
        impl Deref for $T {
            type Target = str;
            #[inline] fn deref(&self) -> &str { self.as_str() }
        }
    };
}

macro_rules! impl_str_ord_hash {
    ($T:ty) => {
        impl PartialOrd for $T {
            #[inline] fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
        }
        impl Ord for $T {
            #[inline] fn cmp(&self, other: &Self) -> Ordering { self.as_str().cmp(other.as_str()) }
        }
        impl Hash for $T {
            #[inline] fn hash<H: Hasher>(&self, state: &mut H) { self.as_str().hash(state); }
        }
    };
}

/// Maximum UTF-8 byte length stored inline in [`SharedStr`] (`ses_<26>` and `msg_<26>` are 30 B).
const SHARED_INLINE_CAP: usize = 30;

/// Heap allocation header size (`strong: AtomicUsize` + `weak: AtomicUsize`) of `Arc<str>` /
/// `Arc<Box<str>>`.
pub(super) const ARC_INNER_HEADER_BYTES: usize = 2 * size_of::<usize>();

#[derive(Clone)]
enum SharedStrInner {
    Inline { len: u8, buf: [u8; SHARED_INLINE_CAP] },
    Heap(Arc<str>),
}

/// Shared immutable UTF-8 string (`32 B` inline SSO for `<= 30 B`, `Arc<str>` spill above `30 B`)
/// with full `&str`/`String` comparison impls.
///
/// Every 30-byte `ses_<26>` session ID and `msg_<26>` message ID fits inline with zero heap
/// allocations and zero atomic refcount traffic on `Clone`.
#[derive(Clone)]
#[repr(transparent)]
pub struct SharedStr(SharedStrInner);

impl SharedStr {
    pub const EMPTY: Self = Self(SharedStrInner::Inline {
        len: 0,
        buf: [0; SHARED_INLINE_CAP],
    });

    #[inline]
    pub fn new(s: &str) -> Self {
        let bytes = s.as_bytes();
        if bytes.len() <= SHARED_INLINE_CAP {
            let mut buf = [0u8; SHARED_INLINE_CAP];
            buf[..bytes.len()].copy_from_slice(bytes);
            Self(SharedStrInner::Inline {
                len: bytes.len() as u8,
                buf,
            })
        } else {
            Self(SharedStrInner::Heap(Arc::from(s)))
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            SharedStrInner::Inline { len, buf } => {
                let n = usize::from(*len).min(SHARED_INLINE_CAP);
                std::str::from_utf8(&buf[..n]).unwrap_or("")
            }
            SharedStrInner::Heap(arc) => arc,
        }
    }

    #[inline]
    pub fn clone_arc(&self) -> Arc<str> {
        match &self.0 {
            SharedStrInner::Heap(arc) => Arc::clone(arc),
            SharedStrInner::Inline { .. } => Arc::from(self.as_str()),
        }
    }

    /// Heap bytes owned by this shared string, counted once per unique `Arc` address in `seen`.
    /// Inline strings (`<= 30 B`) occupy zero heap bytes.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        match &self.0 {
            SharedStrInner::Inline { .. } => 0,
            SharedStrInner::Heap(arc) => {
                if seen.insert(Arc::as_ptr(arc).cast::<()>().addr()) {
                    ARC_INNER_HEADER_BYTES.saturating_add(arc.len())
                } else {
                    0
                }
            }
        }
    }
}

impl Default for SharedStr {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl fmt::Debug for SharedStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SharedStr").field(&self.as_str()).finish()
    }
}

impl PartialEq for SharedStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (
                SharedStrInner::Inline { len: a_len, buf: a_buf },
                SharedStrInner::Inline { len: b_len, buf: b_buf },
            ) => {
                let a = usize::from(*a_len).min(SHARED_INLINE_CAP);
                let b = usize::from(*b_len).min(SHARED_INLINE_CAP);
                a_buf[..a] == b_buf[..b]
            }
            (SharedStrInner::Heap(a), SharedStrInner::Heap(b)) => Arc::ptr_eq(a, b) || *a == *b,
            _ => self.as_str() == other.as_str(),
        }
    }
}
impl Eq for SharedStr {}

impl_str_traits!(SharedStr);
impl_str_deref!(SharedStr);
impl_str_ord_hash!(SharedStr);

impl<'de> serde::Deserialize<'de> for SharedStr {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SharedStrVisitor;
        impl serde::de::Visitor<'_> for SharedStrVisitor {
            type Value = SharedStr;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(SharedStr::new(v))
            }

            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(SharedStr::from(v))
            }
        }
        deserializer.deserialize_str(SharedStrVisitor)
    }
}

impl PartialEq<Arc<str>> for SharedStr {
    #[inline]
    fn eq(&self, other: &Arc<str>) -> bool {
        match &self.0 {
            SharedStrInner::Heap(arc) => Arc::ptr_eq(arc, other) || *arc == *other,
            SharedStrInner::Inline { .. } => self.as_str() == other.deref(),
        }
    }
}
impl PartialEq<SharedStr> for Arc<str> {
    #[inline]
    fn eq(&self, other: &SharedStr) -> bool {
        other == self
    }
}

impl From<&str> for SharedStr {
    #[inline]
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}
impl From<String> for SharedStr {
    #[inline]
    fn from(s: String) -> Self {
        if s.len() <= SHARED_INLINE_CAP {
            Self::new(&s)
        } else {
            Self(SharedStrInner::Heap(Arc::from(s)))
        }
    }
}
impl From<&String> for SharedStr {
    #[inline]
    fn from(s: &String) -> Self {
        Self::new(s.as_str())
    }
}
impl From<Box<str>> for SharedStr {
    #[inline]
    fn from(s: Box<str>) -> Self {
        if s.len() <= SHARED_INLINE_CAP {
            Self::new(&s)
        } else {
            Self(SharedStrInner::Heap(Arc::from(s)))
        }
    }
}
impl From<Arc<str>> for SharedStr {
    #[inline]
    fn from(s: Arc<str>) -> Self {
        if s.len() <= SHARED_INLINE_CAP {
            Self::new(&s)
        } else {
            Self(SharedStrInner::Heap(s))
        }
    }
}
impl From<SharedStr> for Arc<str> {
    #[inline]
    fn from(s: SharedStr) -> Self {
        match s.0 {
            SharedStrInner::Heap(arc) => arc,
            SharedStrInner::Inline { len, buf } => {
                let n = usize::from(len).min(SHARED_INLINE_CAP);
                Arc::from(std::str::from_utf8(&buf[..n]).unwrap_or(""))
            }
        }
    }
}
impl From<&SharedStr> for Arc<str> {
    #[inline]
    fn from(s: &SharedStr) -> Self {
        s.clone_arc()
    }
}
impl From<SharedStr> for String {
    #[inline]
    fn from(s: SharedStr) -> Self {
        s.as_str().to_owned()
    }
}

/// Optional shared immutable UTF-8 string (`16 B` `Option<Arc<str>>`, zero heap allocation when empty).
///
/// Cloning shares the underlying `Arc<str>` in O(1) without copying multi-KiB `data:image/...` URLs,
/// and equality fast-paths identical pointers via `Arc::ptr_eq`.
#[derive(Clone, Debug, Default, Eq)]
#[repr(transparent)]
pub struct OptSharedStr(Option<Arc<str>>);

impl OptSharedStr {
    pub const EMPTY: Self = Self(None);

    #[inline]
    pub fn new(s: &str) -> Self {
        if s.is_empty() { Self(None) } else { Self(Some(Arc::from(s))) }
    }

    #[inline] pub fn as_str(&self) -> &str { self.0.as_deref().unwrap_or("") }
    #[inline] pub const fn is_empty(&self) -> bool { self.0.is_none() }

    /// Heap bytes owned by this shared string, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        let Some(arc) = &self.0 else { return 0 };
        if seen.insert(Arc::as_ptr(arc).cast::<()>().addr()) {
            ARC_INNER_HEADER_BYTES.saturating_add(arc.len())
        } else {
            0
        }
    }
}

impl_str_traits!(OptSharedStr);
impl_str_deref!(OptSharedStr);
impl_str_ord_hash!(OptSharedStr);

impl PartialEq for OptSharedStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || *a == *b,
            _ => false,
        }
    }
}

impl From<&str> for OptSharedStr { #[inline] fn from(s: &str) -> Self { Self::new(s) } }
impl From<String> for OptSharedStr { #[inline] fn from(s: String) -> Self { if s.is_empty() { Self::EMPTY } else { Self(Some(Arc::from(s))) } } }
impl From<&String> for OptSharedStr { #[inline] fn from(s: &String) -> Self { Self::new(s.as_str()) } }
impl From<Box<str>> for OptSharedStr { #[inline] fn from(s: Box<str>) -> Self { if s.is_empty() { Self::EMPTY } else { Self(Some(Arc::from(s))) } } }
impl From<Arc<str>> for OptSharedStr { #[inline] fn from(s: Arc<str>) -> Self { if s.is_empty() { Self::EMPTY } else { Self(Some(s)) } } }
impl From<OptSharedStr> for String { #[inline] fn from(s: OptSharedStr) -> Self { s.as_str().to_owned() } }

/// Thin (`8 B`) optional interned UTF-8 string backed by `Option<InternedStr>`.
///
/// Empty strings store `None` (zero heap allocation, no interner lock).
#[derive(Clone, Debug, Default, Eq)]
#[repr(transparent)]
pub struct OptInternedStr(Option<InternedStr>);

impl OptInternedStr {
    pub const EMPTY: Self = Self(None);

    #[inline] pub(super) fn from_interned(v: InternedStr) -> Self { Self(Some(v)) }
    #[inline] pub fn as_str(&self) -> &str { self.0.as_ref().map_or("", InternedStr::as_str) }
    #[inline] pub const fn is_empty(&self) -> bool { self.0.is_none() }

    /// Heap bytes owned by this interned string, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        self.0.as_ref().map_or(0, |s| s.heap_bytes(seen))
    }
}

impl_str_traits!(OptInternedStr);
impl_str_deref!(OptInternedStr);
impl_str_ord_hash!(OptInternedStr);

impl PartialEq for OptInternedStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }
}

/// Thin (`8 B`) optional interned directory path backed by `DIR_INTERNER` via [`OptInternedStr`].
///
/// Empty directories store `None` (zero heap allocation). Derefs to `&str` (`""` when `None`)
/// and provides an inherent [`Self::clone`] returning an owned `String` for read-only callers;
/// use [`Self::share`] (called by `SessionInfo::clone`) for O(1) `Arc` refcount sharing.
#[derive(Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct InternedDir(OptInternedStr);

impl InternedDir {
    pub const EMPTY: Self = Self(OptInternedStr::EMPTY);

    #[inline] pub(super) fn from_interned(v: InternedStr) -> Self { Self(OptInternedStr::from_interned(v)) }
    #[inline] pub fn share(&self) -> Self { Self(self.0.clone()) }
    /// Returns an owned `String` copy of the directory path; use [`Self::share`] for O(1) sharing.
    #[allow(clippy::should_implement_trait)]
    #[inline] pub fn clone(&self) -> String { self.as_str().to_owned() }
    #[inline] pub fn as_str(&self) -> &str { self.0.as_str() }
    #[inline] pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    /// Heap bytes owned by this interned directory, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        self.0.heap_bytes(seen)
    }
}

impl_str_traits!(InternedDir);
impl_str_deref!(InternedDir);
impl_str_ord_hash!(InternedDir);

impl AsRef<OsStr> for InternedDir { #[inline] fn as_ref(&self) -> &OsStr { OsStr::new(self.as_str()) } }
impl AsRef<Path> for InternedDir { #[inline] fn as_ref(&self) -> &Path { Path::new(self.as_str()) } }

impl From<&str> for InternedDir { #[inline] fn from(s: &str) -> Self { intern_directory(s) } }
impl From<String> for InternedDir { #[inline] fn from(s: String) -> Self { intern_directory(&s) } }
impl From<&String> for InternedDir { #[inline] fn from(s: &String) -> Self { intern_directory(s) } }
impl From<InternedDir> for String { #[inline] fn from(d: InternedDir) -> Self { d.as_str().to_owned() } }

/// Thin (`8 B`) interned tool name backed by `TOOL_NAME_INTERNER` via `OptInternedStr`.
///
/// Empty tool names store `None` (zero heap allocation, no interner lock).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct InternedToolName(OptInternedStr);

impl InternedToolName {
    pub const EMPTY: Self = Self(OptInternedStr::EMPTY);

    #[inline] pub(super) fn from_interned(v: InternedStr) -> Self { Self(OptInternedStr::from_interned(v)) }
    #[inline] pub fn as_str(&self) -> &str { self.0.as_str() }
    #[inline] pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    /// Heap bytes owned by this interned tool name, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize { self.0.heap_bytes(seen) }
}

impl_str_traits!(InternedToolName);
impl_str_deref!(InternedToolName);

impl From<&str> for InternedToolName { #[inline] fn from(s: &str) -> Self { intern_tool_name(s) } }
impl From<String> for InternedToolName { #[inline] fn from(s: String) -> Self { intern_tool_name(&s) } }
impl From<&String> for InternedToolName { #[inline] fn from(s: &String) -> Self { intern_tool_name(s) } }

/// Thin (`8 B`) optional interned parent session ID backed by `PARENT_INTERNER` (`Option<InternedStr>`).
///
/// Half the inline width of `Option<Box<str>>` (`8 B` vs `16 B` on 64-bit targets) via `Arc`'s
/// `NonNull` niche, deduplicating repeated parent IDs across subagent children with O(1)
/// zero-allocation clones.
#[derive(Clone, Debug, Default, Eq)]
#[repr(transparent)]
pub struct OptParentId(Option<InternedStr>);

impl OptParentId {
    pub const NONE: Self = Self(None);

    #[inline] pub(super) fn from_interned(v: InternedStr) -> Self { Self(Some(v)) }
    #[inline] pub const fn is_some(&self) -> bool { self.0.is_some() }
    #[inline] pub const fn is_none(&self) -> bool { self.0.is_none() }
    #[inline] pub fn as_deref(&self) -> Option<&str> { self.0.as_deref() }
    #[inline] pub fn into_option(self) -> Option<InternedStr> { self.0 }

    #[inline]
    pub fn and_then<U>(self, f: impl FnOnce(InternedStr) -> Option<U>) -> Option<U> {
        self.0.and_then(f)
    }

    /// Heap bytes owned by this interned parent ID, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        self.0.as_ref().map_or(0, |s| s.heap_bytes(seen))
    }
}

impl Deref for OptParentId {
    type Target = Option<InternedStr>;

    #[inline]
    fn deref(&self) -> &Option<InternedStr> {
        &self.0
    }
}

impl PartialEq for OptParentId {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }
}

impl PartialOrd for OptParentId {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OptParentId {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_deref().cmp(&other.as_deref())
    }
}

impl Hash for OptParentId {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_deref().hash(state);
    }
}

impl From<&str> for OptParentId { #[inline] fn from(s: &str) -> Self { intern_parent(s) } }
impl From<Option<&str>> for OptParentId { #[inline] fn from(s: Option<&str>) -> Self { intern_parent_opt(s) } }
impl From<Option<Box<str>>> for OptParentId { #[inline] fn from(s: Option<Box<str>>) -> Self { intern_parent_opt(s.as_deref()) } }
impl From<Option<String>> for OptParentId { #[inline] fn from(s: Option<String>) -> Self { intern_parent_opt(s.as_deref()) } }

const _: () = {
    assert!(size_of::<SharedStr>() == 32);
    assert!(size_of::<Option<SharedStr>>() == 32);
};

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<OptSharedStr>() == 16);
    assert!(size_of::<OptInternedStr>() == 8);
    assert!(size_of::<OptParentId>() == 8);
    assert!(size_of::<InternedDir>() == 8);
    assert!(size_of::<InternedToolName>() == 8);
};
