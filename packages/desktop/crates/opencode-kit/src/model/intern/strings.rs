//! Compact string wrappers for hot model structs (`SessionInfo`):
//! - [`SharedStr`] (`16 B`): `Arc<str>` with ergonomic `&str`/`String` equality so session IDs are
//!   shared zero-copy across `SessionInfo`, `Catalog`, `recent_page::Page`, and `CachedSessionSweep`.
//! - [`OptInternedStr`] (`8 B`): `Option<InternedStr>` storing `""` as `None` (zero heap).
//! - [`InternedDir`] (`8 B`): `Option<Arc<String>>` storing `""` as `None` (zero heap) and
//!   dereferencing to `&String` so read-only callers can use `.as_str()`, `.is_empty()`, and
//!   `.clone() -> String`, while [`InternedDir::share`] (used by `SessionInfo::clone`) shares the
//!   underlying `Arc` in O(1).

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

use super::{InternedStr, intern_directory, intern_tool_name};

static EMPTY_STRING: String = String::new();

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

/// Shared immutable UTF-8 string (`16 B` `Arc<str>`) with full `&str`/`String` comparison impls.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct SharedStr(Arc<str>);

impl SharedStr {
    #[inline] pub fn new(s: &str) -> Self { Self(Arc::from(s)) }
    #[inline] pub fn as_str(&self) -> &str { &self.0 }
    #[inline] pub fn as_arc(&self) -> &Arc<str> { &self.0 }
    #[inline] pub fn clone_arc(&self) -> Arc<str> { Arc::clone(&self.0) }

    /// Heap bytes owned by this shared string, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        if !self.0.is_empty() && seen.insert(Arc::as_ptr(&self.0).cast::<()>() as usize) {
            self.0.len()
        } else {
            0
        }
    }
}

impl_str_traits!(SharedStr);
impl_str_deref!(SharedStr);

impl PartialEq<Arc<str>> for SharedStr {
    #[inline] fn eq(&self, other: &Arc<str>) -> bool { Arc::ptr_eq(&self.0, other) || *self.0 == **other }
}
impl PartialEq<SharedStr> for Arc<str> {
    #[inline] fn eq(&self, other: &SharedStr) -> bool { Arc::ptr_eq(self, &other.0) || **self == *other.0 }
}

impl From<&str> for SharedStr { #[inline] fn from(s: &str) -> Self { Self(Arc::from(s)) } }
impl From<String> for SharedStr { #[inline] fn from(s: String) -> Self { Self(Arc::from(s)) } }
impl From<&String> for SharedStr { #[inline] fn from(s: &String) -> Self { Self(Arc::from(s.as_str())) } }
impl From<Box<str>> for SharedStr { #[inline] fn from(s: Box<str>) -> Self { Self(Arc::from(s)) } }
impl From<Arc<str>> for SharedStr { #[inline] fn from(s: Arc<str>) -> Self { Self(s) } }
impl From<SharedStr> for Arc<str> { #[inline] fn from(s: SharedStr) -> Self { s.0 } }
impl From<&SharedStr> for Arc<str> { #[inline] fn from(s: &SharedStr) -> Self { Arc::clone(&s.0) } }
impl From<SharedStr> for String { #[inline] fn from(s: SharedStr) -> Self { s.0.as_ref().to_owned() } }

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

/// Thin (`8 B`) optional interned directory path backed by `Option<Arc<String>>`.
///
/// Empty directories store `None` (zero heap allocation). Derefs to `&String` (`""` when `None`)
/// so callers reading `.as_str()`, `.is_empty()`, or `.clone() -> String` stay compatible; use
/// [`Self::share`] (called by `SessionInfo::clone`) for O(1) `Arc` refcount sharing.
#[derive(Debug, Default, Eq)]
#[repr(transparent)]
pub struct InternedDir(Option<Arc<String>>);

impl InternedDir {
    pub const EMPTY: Self = Self(None);

    #[inline] pub(super) fn from_arc(v: Arc<String>) -> Self { Self(Some(v)) }
    #[inline] pub fn share(&self) -> Self { Self(self.0.clone()) }
    #[inline] pub fn as_str(&self) -> &str { self.0.as_deref().map_or("", String::as_str) }
    #[inline] pub const fn is_empty(&self) -> bool { self.0.is_none() }

    /// Heap bytes owned by this interned directory, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        let Some(arc) = &self.0 else { return 0 };
        if seen.insert(Arc::as_ptr(arc) as usize) {
            size_of::<String>().saturating_add(arc.capacity())
        } else {
            0
        }
    }
}

impl_str_traits!(InternedDir);
impl_str_ord_hash!(InternedDir);

impl Deref for InternedDir {
    type Target = String;
    #[inline] fn deref(&self) -> &String { self.0.as_deref().unwrap_or(&EMPTY_STRING) }
}
impl AsRef<OsStr> for InternedDir { #[inline] fn as_ref(&self) -> &OsStr { OsStr::new(self.as_str()) } }
impl AsRef<Path> for InternedDir { #[inline] fn as_ref(&self) -> &Path { Path::new(self.as_str()) } }

impl PartialEq for InternedDir {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || *a == *b,
            _ => false,
        }
    }
}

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

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SharedStr>() == 16);
    assert!(size_of::<OptInternedStr>() == 8);
    assert!(size_of::<InternedDir>() == 8);
    assert!(size_of::<InternedToolName>() == 8);
};
