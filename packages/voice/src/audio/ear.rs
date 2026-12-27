//! From raw microphone sound to clean 16 kHz frames: the loudspeaker's own voice, noise and rumble
//! are taken out, so the user can talk over the voice without headphones.

use std::collections::VecDeque;

use sherpa_onnx::LinearResampler;
use sonora::config::{EchoCanceller, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};

use super::{FRAME, HEAR_RATE};

/// How much of the voice the canceller must hear before it knows the room. Until then the
/// microphone is shut while the voice speaks, or the call would answer its own greeting.
const LEARN: usize = HEAR_RATE as usize * 3 / 2;
/// The last word is still in the room this long.
const TAIL: usize = HEAR_RATE as usize * 3 / 10;

pub struct Ear {
    processor: AudioProcessing,
    mic: Rate,
    speaker: Rate,
    learned: usize,
    /// How much longer the microphone stays shut.
    shut: usize,
}

struct Rate {
    resampler: Option<LinearResampler>,
    waiting: VecDeque<f32>,
}

impl Rate {
    fn new(rate: u32) -> Self {
        Self {
            resampler: (rate != HEAR_RATE).then(|| LinearResampler::create(rate as i32, HEAR_RATE as i32)).flatten(),
            waiting: VecDeque::new(),
        }
    }

    fn add(&mut self, samples: &[f32]) {
        match &self.resampler {
            Some(resampler) => self.waiting.extend(resampler.resample(samples, false)),
            None => self.waiting.extend(samples),
        }
    }

    fn frame(&mut self) -> Option<[f32; FRAME]> {
        if self.waiting.len() < FRAME {
            return None;
        }
        let mut frame = [0.0; FRAME];
        for (slot, sample) in frame.iter_mut().zip(self.waiting.drain(..FRAME)) {
            *slot = sample;
        }
        Some(frame)
    }
}

impl Ear {
    pub fn new(mic_rate: u32, speaker_rate: u32) -> Self {
        let config = Config {
            echo_canceller: Some(EchoCanceller::default()),
            noise_suppression: Some(NoiseSuppression::default()),
            high_pass_filter: Some(HighPassFilter::default()),
            ..Default::default()
        };
        let stream = StreamConfig::new(HEAR_RATE, 1);
        let processor = AudioProcessing::builder().config(config).capture_config(stream).render_config(stream).build();
        Self { processor, mic: Rate::new(mic_rate), speaker: Rate::new(speaker_rate), learned: 0, shut: 0 }
    }

    /// What the loudspeaker is playing. Must come before the microphone sound that contains it.
    pub fn speaker(&mut self, samples: &[f32]) {
        self.speaker.add(samples);
        while let Some(frame) = self.speaker.frame() {
            if self.learned < LEARN && frame.iter().any(|sample| sample.abs() > 0.001) {
                self.learned += FRAME;
                self.shut = TAIL;
            }
            let mut unused = [0.0; FRAME];
            let _ = self.processor.process_render_f32(&[&frame], &mut [&mut unused]);
        }
    }

    pub fn mic(&mut self, samples: &[f32], mut clean: impl FnMut(&[f32])) {
        self.mic.add(samples);
        while let Some(frame) = self.mic.frame() {
            let mut out = [0.0; FRAME];
            if self.processor.process_capture_f32(&[&frame], &mut [&mut out]).is_err() {
                out = frame;
            }
            if self.shut > 0 {
                self.shut -= FRAME;
                out = [0.0; FRAME];
            }
            clean(&out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise in bursts, loud enough to be a voice.
    fn voice(seconds: usize) -> Vec<f32> {
        let mut seed = 7u32;
        let mut smooth = 0.0;
        (0..seconds * HEAR_RATE as usize)
            .map(|at| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                smooth = smooth * 0.8 + ((seed >> 16) as f32 / 32_768.0 - 1.0) * 0.2;
                if at / 3_200 % 3 == 2 { 0.0 } else { smooth }
            })
            .collect()
    }

    #[test]
    fn the_own_voice_is_taken_out_of_the_microphone() {
        let mut ear = Ear::new(HEAR_RATE, HEAR_RATE);
        let said = voice(6);
        let delay = FRAME * 5;
        let (mut before, mut after) = (0.0, 0.0);
        for (at, frame) in said.as_chunks::<FRAME>().0.iter().enumerate() {
            let start = at * FRAME;
            let echo: Vec<f32> =
                (start..start + FRAME).map(|i| if i < delay { 0.0 } else { said[i - delay] * 0.4 }).collect();
            ear.speaker(frame);
            ear.mic(&echo, |clean| {
                before += echo.iter().map(|s| s * s).sum::<f32>();
                after += clean.iter().map(|s| s * s).sum::<f32>();
            });
        }
        assert!(after < before / 100.0, "{after} of {before} is left");
    }
}
