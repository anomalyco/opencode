//! Sound in and out: the player and the microphone with echo removal.

pub mod device;
pub mod ear;
pub mod player;

/// What the recogniser hears.
pub const HEAR_RATE: u32 = 16_000;
/// What the synthesiser says.
pub const SAY_RATE: u32 = 24_000;
/// 10 ms at `HEAR_RATE`, the unit the echo canceller works in.
pub const FRAME: usize = 160;

/// Loudness of a frame as the level meter shows it, 0 to 1.
pub fn level(samples: &[f32]) -> f32 {
    let power = samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len().max(1) as f32;
    // From -60 dB to -10 dB.
    ((10.0 * power.max(1e-9).log10() + 60.0) / 50.0).clamp(0.0, 1.0)
}
