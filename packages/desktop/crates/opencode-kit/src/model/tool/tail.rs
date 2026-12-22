//! Compact inline `(content_output, meta_output, wire_error)` storage for [`super::ToolPayload`].

use super::ColdStr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PayloadTailFull {
    pub(crate) content_output: Option<ColdStr>,
    pub(crate) meta_output: Option<ColdStr>,
    pub(crate) wire_error: Option<Box<str>>,
}

/// Compact inline storage for `(content_output, meta_output, wire_error)` (`32 B` on 64-bit).
/// Single-field common cases stay inline without extra heap allocation; multi-field combinations
/// spill canonically into [`PayloadTailFull`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PayloadTail {
    Empty,
    Content(ColdStr),
    Meta(ColdStr),
    Error(Box<str>),
    Full(Box<PayloadTailFull>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PayloadTail>() <= 32);

impl PayloadTail {
    pub(crate) fn pack(
        content_output: Option<ColdStr>,
        meta_output: Option<ColdStr>,
        wire_error: Option<Box<str>>,
    ) -> Self {
        match (content_output, meta_output, wire_error) {
            (None, None, None) => Self::Empty,
            (Some(c), None, None) => Self::Content(c),
            (None, Some(m), None) => Self::Meta(m),
            (None, None, Some(e)) => Self::Error(e),
            (content_output, meta_output, wire_error) => Self::Full(Box::new(PayloadTailFull {
                content_output,
                meta_output,
                wire_error,
            })),
        }
    }

    #[inline]
    pub(crate) fn content_output(&self) -> Option<&ColdStr> {
        match self {
            Self::Content(c) => Some(c),
            Self::Full(f) => f.content_output.as_ref(),
            Self::Empty | Self::Meta(_) | Self::Error(_) => None,
        }
    }

    #[inline]
    pub(crate) fn meta_output(&self) -> Option<&ColdStr> {
        match self {
            Self::Meta(m) => Some(m),
            Self::Full(f) => f.meta_output.as_ref(),
            Self::Empty | Self::Content(_) | Self::Error(_) => None,
        }
    }

    #[inline]
    pub(crate) fn wire_error(&self) -> Option<&str> {
        match self {
            Self::Error(e) => Some(e),
            Self::Full(f) => f.wire_error.as_deref(),
            Self::Empty | Self::Content(_) | Self::Meta(_) => None,
        }
    }

    pub(super) fn has_compressible(&self) -> bool {
        match self {
            Self::Content(c) | Self::Meta(c) => c.can_compress(),
            Self::Full(f) => {
                f.content_output.as_ref().is_some_and(ColdStr::can_compress)
                    || f.meta_output.as_ref().is_some_and(ColdStr::can_compress)
            }
            Self::Empty | Self::Error(_) => false,
        }
    }

    pub(super) fn compress_in_place(&mut self) -> bool {
        match self {
            Self::Content(c) | Self::Meta(c) => c.compress_in_place(),
            Self::Full(f) => {
                let a = f.content_output.as_mut().is_some_and(ColdStr::compress_in_place);
                let b = f.meta_output.as_mut().is_some_and(ColdStr::compress_in_place);
                a || b
            }
            Self::Empty | Self::Error(_) => false,
        }
    }

    #[inline]
    pub(super) fn boxed_overhead(&self) -> usize {
        match self {
            Self::Full(_) => std::mem::size_of::<PayloadTailFull>(),
            Self::Empty | Self::Content(_) | Self::Meta(_) | Self::Error(_) => 0,
        }
    }
}
