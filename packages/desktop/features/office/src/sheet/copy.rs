//! A copy of cells as they show: the `opencode-office-engine` sidecar formats TSV and HTML off the UI thread.

/// The most cells one copy reads (`copyLimit`); a larger selection would hold the workbook's
/// thread for seconds.
pub const LIMIT: u64 = 200_000;
