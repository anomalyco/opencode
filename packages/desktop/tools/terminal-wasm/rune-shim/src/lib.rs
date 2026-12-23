//! Minimal zero-import shim exposing only `HashMap` (`FxHashMap`) and a host-fed monotonic
//! `time::Instant` so `crates/terminal/src/{core,render_extract,marks}.rs` compile into the
//! standalone `terminal.wasm` guest without depending on `rune-core` or any host clock import.

#![forbid(unsafe_code)]

pub type HashMap<K, V> = rustc_hash::FxHashMap<K, V>;

pub mod time {
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        static NOW_MS: Cell<f64> = const { Cell::new(0.0) };
    }

    /// Advances the guest's monotonic clock from the host's `rune_core::time::Instant`.
    pub fn set_now_ms(ms: f64) {
        if ms.is_finite() && ms >= 0.0 {
            NOW_MS.with(|cell| {
                let cur = cell.get();
                if ms > cur {
                    cell.set(ms);
                }
            });
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
    pub struct Instant(f64);

    impl Instant {
        pub fn now() -> Self {
            Self(NOW_MS.with(Cell::get))
        }

        pub fn saturating_duration_since(self, earlier: Self) -> Duration {
            let delta = self.0 - earlier.0;
            if !delta.is_finite() || delta <= 0.0 {
                Duration::ZERO
            } else {
                let ms = delta.min(u64::MAX as f64) as u64;
                Duration::from_millis(ms)
            }
        }
    }
}