//! Compact `CopySummary` line for the published per-window [`FastPathsReport`] (`fastPaths` in
//! `rune.perf.v1` exports, `PerfWindow::fast_paths` in Rust snapshots).
//!
//! Mirrors the exporter's omission rules: no observed sample omits the whole line, and a window
//! without a GPU renderer report omits the `upload` segment rather than printing zero counters.
//! Rates with a zero denominator are omitted, never printed as `0%`.

use std::fmt::{self, Write as _};

use rune_perf_monitor::FastPathsReport;
use rune_perf_monitor::ui::format_1;

/// Appends ` (<pct>%)` for a finite `0..=1` rate; writes nothing for a zero denominator.
fn write_rate(out: &mut String, rate: Option<f64>) -> fmt::Result {
    match rate.filter(|r| r.is_finite()) {
        Some(r) => write!(out, " ({}%)", format_1(Some((r * 100.0).clamp(0.0, 100.0)))),
        None => Ok(()),
    }
}

fn write_interval(out: &mut String, samples: u64, resets: u64) -> fmt::Result {
    write!(out, " frames {samples}")?;
    if resets > 0 {
        write!(out, " resets {resets}")?;
    }
    Ok(())
}

fn write_summary(out: &mut String, fp: &FastPathsReport) -> fmt::Result {
    let r = &fp.remount;
    write!(
        out,
        "\nfastPaths: remount bounded {} blocked {} classified {}",
        r.bounded,
        r.blocked(),
        r.classified(),
    )?;
    write_rate(out, r.bounded_rate())?;
    write_interval(out, r.observed_samples, r.interval_resets)?;
    if let Some(u) = &fp.upload {
        write!(
            out,
            " | upload hits {} fallbacks {} patched {} noCandidate {} writes {}",
            u.prefix_hits, u.prefix_fallbacks, u.patched_calls, u.no_candidate_calls, u.write_calls,
        )?;
        write_rate(out, u.candidate_hit_rate())?;
        write_interval(out, u.observed_samples, u.interval_resets)?;
    }
    Ok(())
}

/// Appends the compact `fastPaths:` line when this window published an observed report.
pub(super) fn append_summary(out: &mut String, fp: Option<&FastPathsReport>) {
    let Some(fp) = fp else {
        return;
    };
    if write_summary(out, fp).is_err() {
        // Writing to `String` is infallible; ignore unreachable fmt error.
    }
}
